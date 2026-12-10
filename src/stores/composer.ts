import { computed, ref } from 'vue';
import { defineStore } from 'pinia';
import { t } from '@/i18n/runtime';
import { backendCommandsAvailable, backendFocusDraftEditor } from '@/services/backend';
import { nativeSourcePersistence } from '@/persistence/nativeSources';
import { setMailtoOpener } from '@/utils/mailtoOpener';
import type { BackendOutgoingAttachment } from '@/types/composer';

export type ComposerMode = 'new' | 'reply' | 'reply-all' | 'forward' | 'resend';

export interface ComposerRequest {
  mode: ComposerMode;
  threadId?: string | null;
  draftId?: string | null;
  to?: string[];
  cc?: string[];
  bcc?: string[];
  subject?: string;
  body?: string;
  bodyHtml?: string | null;
  /** Files that arrive with the request, such as a share from another app. */
  attachments?: BackendOutgoingAttachment[];
  /**
   * Content from the platform (native share, notification reply) that may exist
   * nowhere else until a draft is saved.
   * Every close path asks `holdsOnlyCopy`, even while the form reports it untouched.
   */
  unsavedContent?: boolean;
  /**
   * The native item behind the request (share token, notification response id).
   * It is acknowledged only after `whenStored`; delivered again, it changes nothing.
   */
  sourceId?: string;
  /** Reply to this message of the thread, not to the latest external sender. */
  replyToMessageId?: string | null;
}

/** Whether dropping `request` would lose content that nothing else holds. */
export function holdsOnlyCopy(request: ComposerRequest | null): boolean {
  if (!request?.unsavedContent) return false;
  const { to, cc, bcc, subject, body, attachments } = request;
  return [to, cc, bcc, attachments].some((list) => Boolean(list?.length))
    || Boolean(subject?.trim() || body?.trim());
}

/** The message key of the heading a composer opened in `mode` carries. */
export function composerModeTitleKey(mode: ComposerMode) {
  if (mode === 'forward') return 'common.forward';
  if (mode === 'resend') return 'compose.title.resend';
  if (mode === 'reply' || mode === 'reply-all') return 'common.reply';
  return 'compose.title.new';
}

/**
 * The host's answer before an open composer is replaced: `replaced` once it is
 * closed (saved, or pristine), `kept` when it stays by choice, `unsaved` when
 * it had to stay because its draft could not be saved, `interrupted` when
 * nobody answered: another question took the dialog, or no host came up to
 * ask. Only `replaced` lets the new request in.
 */
export type ComposerReplaceOutcome = 'replaced' | 'kept' | 'unsaved' | 'interrupted';

export type ComposerReplaceGuard = (next: ComposerRequest) => Promise<ComposerReplaceOutcome>;

/**
 * What became of an open request. `focused` found its draft in another window.
 * `kept` is the user's refusal. Neither `unsaved` (accepted, but the open draft
 * could not be saved to make room) nor `interrupted` (nobody answered) is.
 */
export type ComposerOpenOutcome = 'opened' | 'focused' | 'kept' | 'unsaved' | 'interrupted';

/**
 * How long a request waits for the host's guard before a body that exists
 * nowhere else. App.vue loads the host as a chunk once the first request is
 * open; this only runs out when that chunk never arrives.
 */
export const REPLACE_GUARD_WAIT_MS = 10_000;

export const useComposerStore = defineStore('composer', () => {
  const request = ref<ComposerRequest | null>(null);
  const instance = ref(0);
  /**
   * Derived from the mode until the composer reports its subject. Translating
   * on read keeps the derived title following a language change instead of
   * freezing the one it opened in.
   */
  const titleOverride = ref('');
  const title = computed(() => titleOverride.value || t(composerModeTitleKey(request.value?.mode ?? 'new')));

  const isOpen = computed(() => request.value !== null);

  let replaceGuard: ComposerReplaceGuard | null = null;
  /** Counts requests that found no host; App.vue passes it on, so a failed load is tried again. */
  const hostAsked = ref(0);
  /** Requests waiting for a host to register its guard, or for the composer to close. */
  const hostWaiters = new Set<() => void>();
  /** Settles once every request so far is decided; `null` while idle. */
  let openTail: Promise<void> | null = null;
  /** Sources whose content no longer lives only in this window's memory, until native drops them. */
  const storedSources = new Set(nativeSourcePersistence.read());
  /** Dropped by native in this run; a later save or close must not bring them back. */
  const retiredSources = new Set<string>();
  /** The one pending wait of each source, however many callers share it. */
  const pendingSources = new Map<string, { promise: Promise<void>; resolve: () => void }>();

  /** Storage may refuse, so a failed ACK, which needs the receipts, writes them again. */
  function keepReceipts() {
    if (!nativeSourcePersistence.write([...storedSources])) console.warn('native receipts could not be saved');
  }

  function settleSource(sourceId: string) {
    pendingSources.get(sourceId)?.resolve();
    pendingSources.delete(sourceId);
  }

  /** A copy or draft holds the source's content, or the user is done with it. */
  function markStored(sourceId: string | undefined) {
    if (!sourceId || retiredSources.has(sourceId)) return;
    storedSources.add(sourceId);
    // Written before anyone can ACK, so a lost ACK survives a restart.
    keepReceipts();
    settleSource(sourceId);
  }

  function isStored(sourceId: string): boolean {
    return storedSources.has(sourceId);
  }

  /** Native confirmed the removal: the id will not be delivered again. */
  function retireSource(sourceId: string) {
    retiredSources.add(sourceId);
    storedSources.delete(sourceId);
    keepReceipts();
    settleSource(sourceId);
  }

  /**
   * Settles once the native item behind `next` may be acknowledged. `'opened'` is
   * memory only: a failed host chunk or a quit would still lose the content.
   */
  function whenStored(next: ComposerRequest): Promise<void> {
    const { sourceId } = next;
    if (!sourceId || !holdsOnlyCopy(next) || isStored(sourceId) || retiredSources.has(sourceId)) return Promise.resolve();
    let pending = pendingSources.get(sourceId);
    if (!pending) {
      let resolve!: () => void;
      const promise = new Promise<void>((done) => { resolve = done; });
      pendingSources.set(sourceId, pending = { promise, resolve });
    }
    return pending.promise;
  }

  function setReplaceGuard(guard: ComposerReplaceGuard): () => void {
    replaceGuard = guard;
    wakeHostWaiters();
    return () => {
      if (replaceGuard === guard) replaceGuard = null;
    };
  }

  function wakeHostWaiters() {
    for (const wake of hostWaiters) wake();
  }

  /** Settles once a guard registers or the composer closes, at the latest after REPLACE_GUARD_WAIT_MS. */
  function waitForHost(): Promise<void> {
    return new Promise((resolve) => {
      const wake = () => {
        clearTimeout(timer);
        hostWaiters.delete(wake);
        resolve();
      };
      const timer = setTimeout(wake, REPLACE_GUARD_WAIT_MS);
      hostWaiters.add(wake);
    });
  }

  /**
   * Opens a composer for `next`. The app behind the composer stays clickable,
   * so a reply or a mailto link can arrive while one is open: it goes through
   * the host's close path instead of replacing the window under the user.
   * Resolves `false` when nothing opened.
   */
  async function open(next: ComposerRequest = { mode: 'new' }): Promise<boolean> {
    return (await openWithOutcome(next)) === 'opened';
  }

  /**
   * `open`, for a caller that has to tell a refusal from a failure: content
   * that exists nowhere else, such as a notification reply, may only be let go
   * when the user kept the open draft. Not when saving it failed, and not when
   * nobody answered.
   */
  function openWithOutcome(next: ComposerRequest = { mode: 'new' }): Promise<ComposerOpenOutcome> {
    const normalized: ComposerRequest = {
      mode: next.mode,
      threadId: next.threadId ?? null,
      draftId: next.draftId ?? null,
      to: [...(next.to ?? [])],
      cc: [...(next.cc ?? [])],
      bcc: [...(next.bcc ?? [])],
      subject: next.subject ?? '',
      body: next.body ?? '',
      bodyHtml: next.bodyHtml ?? null,
      ...(next.attachments?.length ? { attachments: [...next.attachments] } : {}),
      ...(next.unsavedContent ? { unsavedContent: true } : {}),
      ...(next.sourceId ? { sourceId: next.sourceId } : {}),
      ...(next.replyToMessageId ? { replyToMessageId: next.replyToMessageId } : {}),
    };
    // One request at a time, in arrival order. A second one waits for the
    // answer to the first instead of taking its question away, then meets the
    // composer that answer left open. An idle store starts at once.
    const turn = openTail ? openTail.then(() => openNow(normalized)) : openNow(normalized);
    const tail = turn.then(() => {}, () => {});
    openTail = tail;
    void tail.then(() => {
      if (openTail === tail) openTail = null;
    });
    return turn;
  }

  /** Asks a host that failed to load to try again. */
  function retryHost() {
    if (request.value && !replaceGuard) hostAsked.value += 1;
  }

  async function openNow(normalized: ComposerRequest): Promise<ComposerOpenOutcome> {
    // The same native item again: no second composer and no "replace?" for it.
    const { sourceId } = normalized;
    if (sourceId && request.value?.sourceId === sourceId) {
      // A host chunk that failed to load is tried again.
      retryHost();
      return 'opened';
    }
    if (sourceId && isStored(sourceId)) return 'opened';
    // One window per draft: a draft open in a popout is brought forward there.
    if (normalized.draftId && backendCommandsAvailable()) {
      try {
        if (await backendFocusDraftEditor(normalized.draftId)) return 'focused';
      } catch (error) {
        console.warn('draft editor lookup failed', error);
      }
    }
    // The host mounts, and registers its guard, only after the first request
    // opened. Text that exists nowhere else waits for it instead of being
    // replaced unasked; if no host comes, it stays and nobody answered.
    if (holdsOnlyCopy(request.value) && !replaceGuard) {
      hostAsked.value += 1;
      await waitForHost();
      if (holdsOnlyCopy(request.value) && !replaceGuard) return 'interrupted';
    }
    if (request.value && replaceGuard) {
      const replaced = await replaceGuard(normalized);
      if (replaced !== 'replaced') return replaced;
    }
    request.value = normalized;
    titleOverride.value = '';
    instance.value += 1;
    return 'opened';
  }

  /**
   * Every way back into a draft opens it as a new message, because only the
   * loaded draft knows what it answers. Once it has loaded, a reply draft
   * says so in the heading instead of posing as a new message.
   */
  function adoptDraftMode(mode: ComposerMode) {
    if (request.value?.draftId && request.value.mode === 'new') request.value.mode = mode;
  }

  function openNew() {
    return open({ mode: 'new' });
  }

  function openEmail(
    to: string[],
    options: { subject?: string; body?: string } = {},
  ) {
    return open({ mode: 'new', to, ...options });
  }

  function openDraft(draftId: string) {
    return open({ mode: 'new', draftId });
  }

  function openReply(threadId: string, replyAll = false) {
    return open({ mode: replyAll ? 'reply-all' : 'reply', threadId });
  }

  function openForward(threadId: string) {
    return open({ mode: 'forward', threadId });
  }

  function openResend(threadId: string) {
    return open({ mode: 'resend', threadId });
  }

  function setTitle(value: string) {
    const next = value.trim();
    if (next) titleOverride.value = next;
  }

  function close() {
    // A composer holding only copies closes only after a save, send or discard.
    markStored(request.value?.sourceId);
    request.value = null;
    wakeHostWaiters();
  }

  /** Close while the host is still loading; refused where that would lose content. */
  function cancelPending(): boolean {
    if (holdsOnlyCopy(request.value)) return false;
    close();
    return true;
  }

  setMailtoOpener(openEmail);

  return {
    request,
    instance,
    hostAsked,
    title,
    isOpen,
    open,
    openWithOutcome,
    markStored,
    whenStored,
    isStored,
    retireSource,
    keepReceipts,
    retryHost,
    openNew,
    openEmail,
    openDraft,
    openReply,
    openForward,
    openResend,
    setTitle,
    adoptDraftMode,
    close,
    cancelPending,
    setReplaceGuard,
  };
});
