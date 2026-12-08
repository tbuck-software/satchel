import { listen } from '@tauri-apps/api/event';
import { backendTakePendingShare, type BackendSharedContent } from '@/services/backend';
import { t } from '@/i18n/runtime';
import { formatBytes } from '@/utils/formatBytes';
import { MAX_ATTACHMENT_BYTES, MAX_TOTAL_ATTACHMENT_BYTES } from '@/utils/attachmentLimits';
import type { ComposerRequest } from '@/stores/composer';

/*
 * Android's Share sheet. The native side stages the shared files; the backend
 * hands them over as ordinary composer attachments. Loaded only once the shell
 * reports Android, so it stays out of the startup bundle.
 */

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
    attachments,
    // Nothing else holds this content; the composer must not drop it silently.
    unsavedBody: body.length > 0 || attachments.length > 0,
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
  open(request: ComposerRequest): Promise<unknown>;
  /** Runs `task` once the stores are loaded: a cold start must not open the composer on an empty app. */
  afterStartup(task: () => Promise<void>): void;
  warn(message: string): void;
  /** Takes the listener down again; called once the bootstrap is disposed. */
  adoptDisposer(dispose: () => void): void;
}

/**
 * Open a composer for every share waiting in the backend, now and whenever the
 * Activity receives another. Cold start and warm start meet here: whichever
 * happens first, the drain after the listener is registered finds it.
 */
export async function installShareTarget(deps: ShareTargetDependencies): Promise<void> {
  const openComposer = (request: ComposerRequest) => new Promise<void>((resolve) => {
    deps.afterStartup(async () => {
      try {
        await deps.open(request);
      } finally {
        resolve();
      }
    });
  });
  let draining: Promise<void> | null = null;
  let again = false;

  async function drain(): Promise<void> {
    for (;;) {
      const shared = await backendTakePendingShare();
      if (!shared) return;
      for (const file of shared.rejected) deps.warn(rejectedShareMessage(file));
      const request = shareToComposerRequest(shared);
      const hasContent = Boolean(request.body) || (request.attachments?.length ?? 0) > 0 || Boolean(request.subject)
        || (request.to?.length ?? 0) > 0;
      if (hasContent || shared.rejected.length === 0) await openComposer(request);
    }
  }

  function schedule(): Promise<void> {
    // An event that lands mid-drain is covered by one more pass.
    if (draining) {
      again = true;
      return draining;
    }
    draining = (async () => {
      do {
        again = false;
        await drain();
      } while (again);
    })().finally(() => {
      draining = null;
    });
    return draining;
  }

  const unlisten = await listen('mobile:share-ready', () => {
    void schedule().catch((error) => console.warn('shared content could not be opened', error));
  });
  deps.adoptDisposer(unlisten);
  await schedule();
}
