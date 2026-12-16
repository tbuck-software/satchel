import { watch, type EffectScope } from 'vue';
import type { Pinia } from 'pinia';
import type { Router } from 'vue-router';
import {
  backendCommandsAvailable,
  backendFinishPermissionStep,
  backendListOpenOauthFlows,
  backendPendingPermissionStep,
  backendSupportsNativeCommands,
} from '@/services/backend';
import { useAccountsStore } from '@/stores/accounts';
import { useAccountQuotaStore } from '@/stores/accountQuota';
import { useAliasesStore } from '@/stores/aliases';
import { useConnectionStore } from '@/stores/connection';
import { useContactsStore } from '@/stores/contacts';
import { useDraftsStore } from '@/stores/drafts';
import { useInvitesStore } from '@/stores/invites';
import { useOutboxStore } from '@/stores/outbox';
import { useSettingsStore } from '@/stores/settings';
import { useShellSignalsStore } from '@/stores/shellSignals';
import { useSignaturesStore } from '@/stores/signatures';
import { useSmartFoldersStore } from '@/stores/smartFolders';
import { useTemplatesStore } from '@/stores/templates';
import { useTopicsStore } from '@/stores/topics';
import { useUiStore } from '@/stores/ui';
import { installKeyboard } from '@/composables/useKeyboard';
import { runImapSyncOnce } from '@/composables/useMailSync';
import { preloadThreadActionsRuntime } from '@/composables/useThreadActions';
import { scheduleIdleWork } from '@/utils/idleWork';
import { loadOmniSearch } from '@/components/navigation/loadOmniSearch';
import { loadPublicSuffixTable } from '@/utils/linkDomain';
import type { Disposer } from './index';

export interface AppRuntimeContext {
  router: Router;
  pinia?: Pinia;
  scope: EffectScope;
  coreStoresLoad: Promise<void>;
  loadCoreStores: () => Promise<void>;
  isDisposed: () => boolean;
  registerDisposer: (dispose: Disposer) => void;
  attachKeyboard: (handler: (event: KeyboardEvent) => void) => void;
}

/**
 * Post-first-paint application runtime.
 *
 * Intentionally carries zero non-startup i18n keys so cold start requests no
 * extra message chunk beyond `IDLE_PREFETCH`. Native-only listeners, sync loops
 * and `.ics` drop handlers load from `./nativeRuntime` and `./icsDrop`.
 */
export async function startAppRuntime(ctx: AppRuntimeContext): Promise<void> {
  const { router, pinia, scope, coreStoresLoad, loadCoreStores, isDisposed, registerDisposer, attachKeyboard } = ctx;

  const keyboard = installKeyboard({ router, pinia });
  keyboard.mount();
  registerDisposer(() => keyboard.dispose());
  attachKeyboard(keyboard.handleKeyDown);

  const accountsStore = useAccountsStore(pinia);
  const accountQuotaStore = useAccountQuotaStore(pinia);
  const aliasesStore = useAliasesStore(pinia);
  const signaturesStore = useSignaturesStore(pinia);
  const templatesStore = useTemplatesStore(pinia);
  const smartFoldersStore = useSmartFoldersStore(pinia);
  const topicsStore = useTopicsStore(pinia);
  const draftsStore = useDraftsStore(pinia);
  const invitesStore = useInvitesStore(pinia);
  const outboxStore = useOutboxStore(pinia);
  const connectionStore = useConnectionStore(pinia);
  const contactsStore = useContactsStore(pinia);
  const settingsStore = useSettingsStore(pinia);
  const signals = useShellSignalsStore(pinia);
  const ui = useUiStore(pinia);

  // Topics show directly in the Inbox folder section; start loading them
  // alongside the first thread page rather than behind wizard recovery.
  const topicsLoad = topicsStore.load();
  // Warm the lazy thread-actions runtime right after first paint so the first
  // click or programmatic action enters synchronously without a chunk race.
  void preloadThreadActionsRuntime();

  // Lazy-install failure toasts only when the outbox actually carries a failed
  // item, so a healthy cold start never loads failure-toast code or copy.
  let queueFailureInstalled = false;
  scope.run(() => {
    watch(
      () => signals.outboxItems.some((item) => ['failed', 'delivery_unknown', 'delivered'].includes(item.status)),
      (hasFailed) => {
        if (!hasFailed || queueFailureInstalled) return;
        queueFailureInstalled = true;
        void import('@/composables/useQueueFailureToasts').then(({ useQueueFailureToasts }) => {
          if (!isDisposed()) scope.run(() => useQueueFailureToasts(router));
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
        // Auxiliary lists report into the same banner; its retry must reach them.
        await Promise.all([
          loadCoreStores(),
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

  // Start native Tauri orchestration concurrently on native shells so cold-start
  // notification clicks and event buffering never wait behind store loads.
  const nativeBoot = backendSupportsNativeCommands()
    ? import('./nativeRuntime')
      .then(({ startNativeRuntime }) => {
        if (isDisposed()) return null;
        return startNativeRuntime({
          router,
          pinia,
          scope,
          coreStoresLoad,
          isDisposed,
          registerDisposer,
        });
      })
      .catch((error) => {
        console.warn('native runtime failed to start', error);
        return null;
      })
    : Promise.resolve(null);

  // Labs: the flags and the experiments' code load behind an import, so a
  // switched-off experiment costs startup nothing (`@/labs/runtime`).
  void import('@/labs/runtime').then(({ startLabs }) => {
    if (!isDisposed()) registerDisposer(startLabs());
  }).catch((error) => console.warn('labs failed to start', error));

  // Asked before the wizard can consume it, on every start. `null`: the lookup failed,
  // which says nothing about whether something is waiting.
  const wizardRecovery = (async () => {
    const firstRun = !settingsStore.onboardingComplete;
    const [step, flows] = await Promise.all([
      backendPendingPermissionStep(),
      // A first sign-in still open has its placeholder account but no optional step yet.
      firstRun ? backendListOpenOauthFlows() : Promise.resolve([]),
    ]);
    return { step, signingIn: flows.some((flow) => !flow.permission_step) };
  })().catch(() => null);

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

  const recovery = await wizardRecovery;
  if (isDisposed()) return;
  if (recovery) {
    const stepAccount = recovery.step
      && accountsStore.accounts.some((account) => account.id === recovery.step?.account_id);
    // Its account is gone: nothing to show, and the record must not wait forever.
    if (recovery.step && !stepAccount) {
      void backendFinishPermissionStep(recovery.step.account_id, recovery.step.state).catch(() => undefined);
    }
    if (!settingsStore.onboardingComplete) {
      if (accountsStore.accounts.length > 0 && !stepAccount && !recovery.signingIn) {
        settingsStore.completeOnboarding();
      }
    } else if (stepAccount && !ui.accountSetupOpen) {
      // The wizard finds its consent again and shows that step.
      ui.openAccountSetup();
    }
  }

  registerDisposer(() => {
    outboxStore.stop();
    connectionStore.stop();
  });

  // Initialise auxiliary stores in parallel; failures are non-fatal.
  await Promise.allSettled([
    accountQuotaStore.load(),
    aliasesStore.load(),
    signaturesStore.load(),
    templatesStore.load(),
    smartFoldersStore.load(),
    topicsLoad,
    contactsStore.load(),
    draftsStore.load(),
    invitesStore.load(),
    outboxStore.start(),
    connectionStore.start(),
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
