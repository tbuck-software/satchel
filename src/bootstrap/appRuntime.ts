import { watch, type EffectScope } from 'vue';
import type { Pinia } from 'pinia';
import type { Router } from 'vue-router';
import { backendCommandsAvailable } from '@/services/backend';
import { useAccountQuotaStore } from '@/stores/accountQuota';
import { useAliasesStore } from '@/stores/aliases';
import { useConnectionStore } from '@/stores/connection';
import { useContactsStore } from '@/stores/contacts';
import { useDraftsStore } from '@/stores/drafts';
import { useInvitesStore } from '@/stores/invites';
import { useOutboxStore } from '@/stores/outbox';
import { useSignaturesStore } from '@/stores/signatures';
import { useSmartFoldersStore } from '@/stores/smartFolders';
import { useTemplatesStore } from '@/stores/templates';
import { useThreadsStore } from '@/stores/threads';
import { useTopicsStore } from '@/stores/topics';
import { useUiStore } from '@/stores/ui';
import { runImapSyncOnce } from '@/composables/useMailSync';
import { preloadThreadActionsRuntime } from '@/composables/useThreadActions';
import { scheduleIdleWork } from '@/utils/idleWork';
import { loadOmniSearch } from '@/components/navigation/loadOmniSearch';
import { loadPublicSuffixTable } from '@/utils/linkDomain';
import type { Disposer } from './index';

type NativeRuntimeHandle = Awaited<ReturnType<typeof import('./nativeRuntime')['startNativeRuntime']>>;

export interface AppRuntimeContext {
  router: Router;
  pinia?: Pinia;
  scope: EffectScope;
  coreStoresLoad: Promise<void>;
  loadCoreStores: () => Promise<void>;
  nativeBoot: Promise<NativeRuntimeHandle | null>;
  isDisposed: () => boolean;
  registerDisposer: (dispose: Disposer) => void;
  claimTopicsOwnership: () => void;
  wasStartupTopicsSeeded: () => boolean;
}

/**
 * Post-first-paint application runtime.
 *
 * Intentionally carries zero non-startup i18n keys so cold start requests no
 * extra message chunk beyond `IDLE_PREFETCH`. Native-only listeners, sync loops
 * and `.ics` drop handlers load from `./nativeRuntime` and `./icsDrop`.
 */
export async function startAppRuntime(ctx: AppRuntimeContext): Promise<void> {
  const {
    router,
    pinia,
    scope,
    coreStoresLoad,
    loadCoreStores,
    nativeBoot,
    isDisposed,
    registerDisposer,
    claimTopicsOwnership,
    wasStartupTopicsSeeded,
  } = ctx;

  const accountQuotaStore = useAccountQuotaStore(pinia);
  const aliasesStore = useAliasesStore(pinia);
  const signaturesStore = useSignaturesStore(pinia);
  const templatesStore = useTemplatesStore(pinia);
  const smartFoldersStore = useSmartFoldersStore(pinia);
  const threadsStore = useThreadsStore(pinia);
  const topicsStore = useTopicsStore(pinia);
  const draftsStore = useDraftsStore(pinia);
  const invitesStore = useInvitesStore(pinia);
  const outboxStore = useOutboxStore(pinia);
  const connectionStore = useConnectionStore(pinia);
  const contactsStore = useContactsStore(pinia);
  const ui = useUiStore(pinia);

  // Warm the lazy thread-actions runtime right after first paint so the first
  // click or programmatic action enters synchronously without a chunk race.
  void preloadThreadActionsRuntime().catch(() => {});

  // Observe queue transitions from startup so mobile standing failures stay
  // suppressed, while the very first new failure after a healthy startup still
  // produces a toast once the lazy presentation composable loads.
  let queueFailureInstalled = false;
  let mobileStandingSeeded = false;
  let mobileStandingIds = new Set<string>();
  scope.run(() => {
    watch(
      () => [
        outboxStore.loadedOnce,
        outboxStore.items
          .filter((item) => ['failed', 'delivery_unknown', 'delivered'].includes(item.status))
          .map((item) => `${item.id}:${item.status}`),
      ] as const,
      ([loadedOnce, failureIds]) => {
        if (queueFailureInstalled) return;
        if (ui.isMobile) {
          if (!mobileStandingSeeded) {
            mobileStandingIds = new Set(failureIds);
            if (loadedOnce) mobileStandingSeeded = true;
            return;
          }
          // Prune resolved IDs so an item that clears and later fails again is
          // treated as a fresh failure rather than suppressed as a standing one.
          const current = new Set(failureIds);
          for (const id of mobileStandingIds) {
            if (!current.has(id)) mobileStandingIds.delete(id);
          }
        }
        if (failureIds.length === 0) return;
        if (ui.isMobile && !failureIds.some((id) => !mobileStandingIds.has(id))) return;
        queueFailureInstalled = true;
        const seed = {
          initialSeenIds: new Set(mobileStandingIds),
          standingSeeded: mobileStandingSeeded,
        };
        void import('@/composables/useQueueFailureToasts')
          .then(({ useQueueFailureToasts }) => {
            if (!isDisposed()) scope.run(() => useQueueFailureToasts(router, seed));
          })
          .catch(() => {
            queueFailureInstalled = false;
          });
      },
      { immediate: true },
    );
  });

  // Native shell hook: set when `./nativeRuntime` boots so Retry can re-arm iOS notifications.
  let retryNotifications: (() => Promise<void>) | null = null;

  async function retrySync() {
    try {
      const summary = await runImapSyncOnce(true);
      connectionStore.applySyncSummary(summary);
      connectionStore.reportSyncFailures(summary.failures);
    } catch (err) {
      connectionStore.reportBackendError('sync', err);
    }
  }

  scope.run(() => {
    watch(() => connectionStore.retryToken, async () => {
      if (!backendCommandsAvailable() || connectionStore.retrying) return;
      connectionStore.retrying = true;
      try {
        // Auxiliary lists and the open conversation report into the same banner;
        // Retry must reach all of them.
        const retryMessages = connectionStore.backendErrorFor('messages') && threadsStore.activeThreadId
          ? import('@/stores/messages').then(({ useMessagesStore }) =>
            useMessagesStore(pinia).loadByThread(threadsStore.activeThreadId))
          : undefined;
        await Promise.all([
          loadCoreStores(),
          retryMessages,
          accountQuotaStore.load(),
          outboxStore.load(),
          connectionStore.backendErrorFor('drafts') ? draftsStore.load() : undefined,
          connectionStore.backendErrorFor('templates') ? templatesStore.load() : undefined,
          connectionStore.backendErrorFor('smartFolders') ? smartFoldersStore.load() : undefined,
          // A failed mail sync is retried by syncing: reloading the lists alone
          // left the banner standing until the next automatic run, minutes away.
          connectionStore.backendErrorFor('sync') ? retrySync() : undefined,
          connectionStore.backendErrorFor('notifications') && retryNotifications
            ? retryNotifications()
            : undefined,
          connectionStore.refresh(),
        ]);
      } finally {
        connectionStore.retrying = false;
      }
    });
  });

  // Labs: the flags and the experiments' code load behind an import, so a
  // switched-off experiment costs startup nothing (`@/labs/runtime`).
  void import('@/labs/runtime').then(({ startLabs }) => {
    if (!isDisposed()) registerDisposer(startLabs());
  }).catch((error) => console.warn('labs failed to start', error));

  const nativeHandle = await nativeBoot;
  if (isDisposed()) return;
  if (nativeHandle) retryNotifications = nativeHandle.retryNotifications;

  await coreStoresLoad;
  if (nativeHandle) await nativeHandle.flushStartupEvents();
  if (isDisposed()) return;

  const cancelInteractionPrefetch = scheduleIdleWork(() => {
    // The reader and command palette are the two most common first actions.
    // Warm their code only after the Inbox is usable, so the initial download
    // stays lean while the first click no longer waits on a chunk round trip.
    // The reader's link assessment wants the public-suffix table as well.
    void Promise.allSettled([
      import('@/components/mail/ThreadView.vue'),
      loadOmniSearch(),
      loadPublicSuffixTable(),
    ]);
    // Once per start, not only when a composer happens to open.
    void import('@/composables/sweepRecoveryFiles').then((m) => m.sweepRecoveryFiles());
  });
  registerDisposer(cancelInteractionPrefetch);

  registerDisposer(() => {
    outboxStore.stop();
  });

  // Claim ownership of topic list publication before auxiliary store loads so
  // the startup seed can never overwrite a newer mutation or delete. Avoid a
  // duplicate `list_topics` round trip when startup already populated it cleanly.
  claimTopicsOwnership();

  // Initialise auxiliary stores in parallel; failures are non-fatal.
  await Promise.allSettled([
    accountQuotaStore.load(),
    aliasesStore.load(),
    signaturesStore.load(),
    templatesStore.load(),
    smartFoldersStore.load(),
    wasStartupTopicsSeeded() ? Promise.resolve() : topicsStore.load(),
    contactsStore.load(),
    draftsStore.load(),
    invitesStore.load(),
    outboxStore.start(),
  ]);
  if (isDisposed()) return;
  void contactsStore.refreshLocalAvatars();

  if (nativeHandle) {
    await nativeHandle.startBackgroundWork();
  }
  if (isDisposed()) return;

  // Global .ics drop handler — drag any .ics file into the app to import it as a RSVP card.
  if (typeof window !== 'undefined') {
    const icsDragOverHandler = (event: DragEvent) => {
      if (!event.dataTransfer) return;
      const items = Array.from(event.dataTransfer.items ?? []);
      if (items.some((it) => it.type === 'text/calendar')) {
        event.preventDefault();
      }
    };
    const icsDropHandler = async (event: DragEvent) => {
      const files = Array.from(event.dataTransfer?.files ?? []);
      const ics = files.filter(
        (f) => f.type === 'text/calendar' || f.name.toLowerCase().endsWith('.ics'),
      );
      if (ics.length === 0) return;
      event.preventDefault();
      const { handleDroppedIcsFiles } = await import('./icsDrop');
      await handleDroppedIcsFiles(ics, router, pinia);
    };
    window.addEventListener('dragover', icsDragOverHandler);
    window.addEventListener('drop', icsDropHandler);
    registerDisposer(() => {
      window.removeEventListener('dragover', icsDragOverHandler);
      window.removeEventListener('drop', icsDropHandler);
    });
    // After the .ics handlers: it answers only the file drags they left.
    void import('@/utils/fileDropGuard').then(({ installFileDropGuard }) => {
      if (!isDisposed()) registerDisposer(installFileDropGuard());
    });
  }
}
