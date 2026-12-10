import { listen } from '@tauri-apps/api/event';
import { watch } from 'vue';
import { backendAckPendingShare, backendTakePendingShare, type BackendSharedContent } from '@/services/backend';
import { t } from '@/i18n/runtime';
import { formatBytes } from '@/utils/formatBytes';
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
  composer: Pick<ReturnType<typeof useComposerStore>, 'openWithOutcome' | 'whenStored' | 'isOpen'>;
  /** Runs `task` once the stores are loaded: a cold start must not open the composer on an empty app. */
  afterStartup(task: () => Promise<void>): void;
  warn(message: string): void;
  /** Takes the listener down again; called once the bootstrap is disposed. */
  adoptDisposer(dispose: () => void): void;
}

/**
 * Open a composer for every share waiting in the backend: now, when the shell
 * reports another, and when the app is resumed or focused (the iOS extension
 * cannot report anything). Cold start and warm start meet here: whichever
 * happens first, the drain after the listener finds it.
 *
 * The native queue is the only copy. A share is peeked, opened, stored by the
 * composer, and only then acknowledged: a composer that never mounts leaves it
 * queued for the next launch. A draft that cannot be saved or a question nobody
 * answered leaves it at the head until another share arrives or the composer
 * closes; resume and focus ask again only when the queue holds something new.
 * Nothing waits in the WebView.
 */
export async function installShareTarget(deps: ShareTargetDependencies): Promise<void> {
  /** Tokens already opened in this process; a failed ack must not open them twice. */
  const opened = new Set<string>();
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

  /** Whether the head share is placed (opened or declined) and can be acknowledged. */
  async function place(shared: BackendSharedContent): Promise<boolean> {
    if (opened.has(shared.token)) return true;
    announce(shared);
    const request = shareToComposerRequest(shared);
    // The test the composer guards by: whatever it would protect is opened before the ack.
    if (holdsOnlyCopy(request)) {
      const outcome = await openComposer(request);
      if (outcome === 'unsaved' || outcome === 'interrupted') return false;
      if (outcome === 'opened') await deps.composer.whenStored(request);
    }
    opened.add(shared.token);
    return true;
  }

  /** The head the composer last refused, and what was queued then. */
  let held: { token: string; queued: Set<string> } | null = null;
  const unchanged = (shared: BackendSharedContent) =>
    held?.token === shared.token && shared.queued.every((token) => held?.queued.has(token));

  async function drain(retryHeld: boolean): Promise<void> {
    for (;;) {
      const shared = await backendTakePendingShare();
      if (!shared || (!retryHeld && unchanged(shared))) return;
      if (!(await place(shared))) {
        held = { token: shared.token, queued: new Set(shared.queued) };
        return;
      }
      held = null;
      try {
        await backendAckPendingShare(shared.token);
      } catch (error) {
        // The next trigger peeks the same share and retries only the ack.
        console.warn('shared content could not be acknowledged', error);
        return;
      }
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

  const run = (retryHeld: boolean) =>
    void schedule(retryHeld).catch((error) => console.warn('shared content could not be opened', error));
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
