import { listen } from '@tauri-apps/api/event';
import { watch } from 'vue';
import { backendAckPendingShare, backendTakePendingShare, type BackendSharedContent } from '@/services/backend';
import { t } from '@/i18n/runtime';
import { formatBytes } from '@/utils/formatBytes';
import { nativeReceipts } from '@/mobile/nativeReceipts';
import { MAX_ATTACHMENT_BYTES, MAX_TOTAL_ATTACHMENT_BYTES } from '@/utils/attachmentLimits';
import { holdsOnlyCopy, type ComposerOpenOutcome, type ComposerRequest, type useComposerStore } from '@/stores/composer';

/*
 * The mobile Share sheet. The native side stages the shared files; the backend
 * hands them over as ordinary composer attachments. Loaded only once the shell
 * reports Android or iOS, so it stays out of the startup bundle.
 */

function escapeHtml(value: string): string {
  return value.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
}

/** A lone http(s) URL as a real link; anything else stays plain text. */
function linkHtml(body: string): string | null {
  if (!body || /\s/.test(body)) return null;
  let url: URL;
  try {
    url = new URL(body);
  } catch {
    return null;
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return null;
  return `<p><a href="${escapeHtml(url.href)}">${escapeHtml(body)}</a></p>`;
}

/** The draft a share opens: text and links become the body, files attachments. */
export function shareToComposerRequest(shared: BackendSharedContent): ComposerRequest {
  const body = (shared.text ?? '').replace(/\r\n?/g, '\n').trim();
  const attachments = shared.attachments ?? [];
  return {
    mode: 'new',
    to: shared.to,
    cc: shared.cc,
    bcc: shared.bcc,
    subject: shared.subject ?? '',
    body,
    bodyHtml: linkHtml(body),
    attachments,
    // Acknowledged natively once stored, so then nothing else holds it.
    unsavedContent: true,
    sourceId: shared.token,
  };
}

export function rejectedShareMessage(file: BackendSharedContent['rejected'][number]): string {
  if (file.reason === 'tooLarge') {
    return t('mail.attachment.tooLarge', { name: file.name, limit: formatBytes(MAX_ATTACHMENT_BYTES) });
  }
  if (file.reason === 'totalExceeded') {
    return t('mail.attachment.totalExceeded', {
      name: file.name,
      limit: formatBytes(MAX_TOTAL_ATTACHMENT_BYTES),
      used: formatBytes(file.usedBytes),
    });
  }
  return t('mail.attachment.readFailed', { name: file.name });
}

export interface ShareTargetDependencies {
  composer: Pick<
    ReturnType<typeof useComposerStore>,
    'openWithOutcome' | 'trackSources' | 'retryHost' | 'isOpen'
  >;
  /** Runs `task` once the stores are loaded: a cold start must not open the composer on an empty app. */
  afterStartup(task: () => Promise<void>): void;
  warn(message: string): void;
  /** Takes the listener down again; called once the bootstrap is disposed. */
  adoptDisposer(dispose: () => void): void;
}

/** One wait-then-ACK per share and composer store, however many bootstraps look. */
const handOffs = new WeakMap<object, Map<string, Promise<boolean>>>();

/**
 * Open a composer for every share waiting in the backend: now, when the shell
 * reports another, and when the app is resumed or focused (the iOS extension
 * cannot report anything). Cold start and warm start meet here: whichever
 * happens first, the drain after the listener finds it.
 *
 * The native queue is the only copy. A share is peeked, opened, stored by the
 * composer, and only then acknowledged: a composer that never mounts leaves it
 * queued for the next launch. Shares behind one that waits to be stored are
 * served meanwhile. A draft that cannot be saved or a question nobody answered
 * leaves it at the head until another share arrives or the composer closes;
 * resume and focus ask again only when the queue holds something new.
 */
export async function installShareTarget(deps: ShareTargetDependencies): Promise<void> {
  const receipts = nativeReceipts(deps.composer);
  const openComposer = (request: ComposerRequest) => new Promise<ComposerOpenOutcome>((resolve) => {
    deps.afterStartup(async () => {
      let outcome: ComposerOpenOutcome = 'interrupted';
      try {
        outcome = await deps.composer.openWithOutcome(request);
      } finally {
        resolve(outcome);
      }
    });
  });

  function announce(shared: BackendSharedContent) {
    for (const file of shared.rejected) deps.warn(rejectedShareMessage(file));
    if (shared.omittedFiles > 0) deps.warn(t('mail.attachment.shareOmitted', { count: shared.omittedFiles }));
    if (shared.droppedShares > 0) deps.warn(t('mail.attachment.shareDropped', { count: shared.droppedShares }));
  }

  /**
   * Places the head share. Answers the request its ACK has to wait for, `null`
   * when there is none, or `false` when the share has to stay.
   */
  async function place(shared: BackendSharedContent): Promise<ComposerRequest | null | false> {
    // Stored or declined before a lost ACK, even in an earlier launch: only the ACK is owed.
    if (receipts.isStored(shared.token)) return null;
    announce(shared);
    const request = shareToComposerRequest(shared);
    // The test the composer guards by: whatever it would protect is opened before the ack.
    if (holdsOnlyCopy(request)) {
      const outcome = await openComposer(request);
      if (outcome === 'unsaved' || outcome === 'interrupted') return false;
      if (outcome === 'opened') return request;
    }
    receipts.markStored(shared.token);
    return null;
  }

  /** Whether native confirmed the removal; the id is forgotten with it. */
  async function ack(token: string): Promise<boolean> {
    try {
      await backendAckPendingShare(token);
    } catch (error) {
      // The next trigger peeks the same share and retries only the ack.
      console.warn('shared content could not be acknowledged', error);
      receipts.keep();
      return false;
    }
    receipts.retire(token);
    return true;
  }

  const pending = handOffs.get(deps.composer) ?? new Map<string, Promise<boolean>>();
  handOffs.set(deps.composer, pending);
  /** ACKs once the composer holds `request`, and only once however often it is asked. */
  function handOff(token: string, request: ComposerRequest | null): Promise<boolean> {
    let operation = pending.get(token);
    if (!operation) {
      const stored = request ? receipts.whenStored(request) : Promise.resolve();
      operation = stored.then(() => ack(token)).finally(() => pending.delete(token));
      pending.set(token, operation);
    }
    return operation;
  }

  let disposed = false;
  deps.adoptDisposer(() => {
    disposed = true;
  });

  /** The head the composer last refused, and what was queued then. */
  let held: { token: string; queued: Set<string> } | null = null;
  const unchanged = (shared: BackendSharedContent) =>
    held?.token === shared.token && shared.queued.every((token) => held?.queued.has(token));

  async function drain(retryHeld: boolean): Promise<void> {
    for (;;) {
      const shared = await backendTakePendingShare([...pending.keys()]);
      if (disposed || !shared || (!retryHeld && unchanged(shared))) return;
      const awaited = await place(shared);
      if (awaited === false) {
        held = { token: shared.token, queued: new Set(shared.queued) };
        return;
      }
      held = null;
      const acked = handOff(shared.token, awaited);
      // Storage may take forever, so it holds up nothing. A refused ACK ends the pass.
      if (awaited) void acked;
      else if (!(await acked)) return;
    }
  }

  let draining: Promise<void> | null = null;
  let again = false;
  let retry = false;
  function schedule(retryHeld: boolean): Promise<void> {
    retry ||= retryHeld;
    // A trigger that lands mid-drain is covered by one more pass.
    if (draining) {
      again = true;
      return draining;
    }
    draining = (async () => {
      do {
        again = false;
        const retryHeld = retry;
        retry = false;
        await drain(retryHeld);
      } while (again);
    })().finally(() => {
      draining = null;
    });
    return draining;
  }

  const run = (retryHeld: boolean) => {
    // A share waiting to be stored may be waiting for a host that failed to load.
    if (pending.size) deps.composer.retryHost();
    void schedule(retryHeld).catch((error) => console.warn('shared content could not be opened', error));
  };
  const look = () => run(false);
  const visible = () => {
    if (document.visibilityState === 'visible') look();
  };
  deps.adoptDisposer(await listen('mobile:share-ready', () => run(true)));
  deps.adoptDisposer(await listen('mobile:resumed', look));
  window.addEventListener('focus', look);
  deps.adoptDisposer(() => window.removeEventListener('focus', look));
  document.addEventListener('visibilitychange', visible);
  deps.adoptDisposer(() => document.removeEventListener('visibilitychange', visible));
  deps.adoptDisposer(watch(() => deps.composer.isOpen, (open) => {
    if (!open) run(true);
  }));
  await schedule(true);
}
