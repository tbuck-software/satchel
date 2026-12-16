import { effectScope, onBeforeUnmount, onMounted, onScopeDispose } from 'vue';
import { getActivePinia } from 'pinia';
import { useRouter } from 'vue-router';
import { useAccountsStore } from '@/stores/accounts';
import { useConnectionStore } from '@/stores/connection';
import { useMailboxesStore } from '@/stores/mailboxes';
import { useSettingsStore } from '@/stores/settings';
import { useShellSignalsStore } from '@/stores/shellSignals';
import { useThreadsStore } from '@/stores/threads';
import { useUiStore } from '@/stores/ui';
import {
  backendCommandsAvailable,
  backendFinishPermissionStep,
  backendListOpenOauthFlows,
  backendListTopics,
  backendPendingPermissionStep,
  backendSupportsNativeCommands,
} from '@/services/backend';
import { useOverlayBackButton } from '@/composables/useOverlayBackButton';
import { installKeyboard } from '@/composables/useKeyboard';

/** What an event registration hands back so it can be taken down again. */
export type Disposer = () => void | Promise<void>;

/**
 * Install the root application's lifetime orchestration.
 *
 * Keeps first-paint stores (`accounts`, `mailboxes`, `threads`), keyboard
 * shortcut arbitration, and the mobile overlay Back hook synchronous on tick 0,
 * while auxiliary stores, background sync, and native Tauri listeners load
 * concurrently via `./appRuntime` and `./nativeRuntime`.
 */
export function useAppBootstrap(): void {
  useOverlayBackButton();

  const router = useRouter();
  const pinia = getActivePinia();
  const accountsStore = useAccountsStore(pinia);
  const mailboxesStore = useMailboxesStore(pinia);
  const threadsStore = useThreadsStore(pinia);
  const connectionStore = useConnectionStore(pinia);
  const settingsStore = useSettingsStore(pinia);
  const ui = useUiStore(pinia);
  const signals = useShellSignalsStore(pinia);

  const scope = effectScope(true);
  const disposers: Disposer[] = [];
  let disposed = false;

  // Install keyboard arbitration synchronously before interactive views mount
  // so `g` sequences, `Ctrl+F`, and composer transitions never race or replay.
  const keyboard = installKeyboard({ router, pinia });

  function registerDisposer(dispose: Disposer) {
    if (disposed) void dispose();
    else disposers.push(dispose);
  }

  let topicsStoreOwned = false;
  let startupTopicsSeeded = false;
  function claimTopicsOwnership() {
    topicsStoreOwned = true;
  }

  async function loadCoreStores() {
    const epochBefore = signals.getTopicsWriteEpoch();
    const loadTopicsOnce = !topicsStoreOwned && epochBefore === 0 && backendCommandsAvailable()
      ? backendListTopics()
        .then((rows) => {
          if (!topicsStoreOwned && !disposed && signals.getTopicsWriteEpoch() === epochBefore) {
            signals.topicItems = rows;
            startupTopicsSeeded = true;
          }
        })
        .catch(() => {})
      : Promise.resolve();

    await Promise.all([
      accountsStore.load(),
      mailboxesStore.load(),
      threadsStore.load(),
      loadTopicsOnce,
    ]);
    if (accountsStore.accounts.some((account) => account.kind === 'rss')) {
      const { useFeedsStore } = await import('@/stores/feeds');
      await useFeedsStore(pinia).load();
    }
  }

  const appRuntimeModule = import('./appRuntime');
  // Start loading the native event listener chunk immediately on native shells
  // in parallel with `appRuntime`, never queued behind it.
  const nativeRuntimeModule = backendSupportsNativeCommands()
    ? import('./nativeRuntime')
    : null;

  onMounted(() => {
    keyboard.mount();
    registerDisposer(() => keyboard.dispose());
    registerDisposer(() => connectionStore.stop());

    // Asked before the wizard can consume it, on every start, and reconciled in
    // the startup chunk so existing-account boots never let OnboardingFlow mount
    // and steal or tear down focus while `appRuntime` is still loading.
    const wizardRecovery = (async () => {
      const firstRun = !settingsStore.onboardingComplete;
      const [step, flows] = await Promise.all([
        backendPendingPermissionStep(),
        // A first sign-in still open has its placeholder account but no optional step yet.
        firstRun ? backendListOpenOauthFlows() : Promise.resolve([]),
      ]);
      return { step, signingIn: flows.some((flow) => !flow.permission_step) };
    })().catch(() => null);

    // Start connection state alongside core stores so failure badges and
    // SyncButton attention routing are accurate on the very first paint.
    const connectionStart = connectionStore.start().catch(() => undefined);

    const coreStoresLoad = loadCoreStores().catch((error) => {
      console.error('core stores failed to load', error);
      connectionStore.reportBackendError('threads', error);
    });

    const startupSettled = Promise.all([coreStoresLoad, wizardRecovery, connectionStart]).then(([, recovery]) => {
      if (disposed || !recovery) return;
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
    });

    const nativeBoot = nativeRuntimeModule
      ? nativeRuntimeModule
        .then(({ startNativeRuntime }) => {
          if (disposed) return null;
          return startNativeRuntime({
            router,
            pinia,
            scope,
            coreStoresLoad: startupSettled,
            isDisposed: () => disposed,
            registerDisposer,
          });
        })
        .catch((error) => {
          console.warn('native runtime failed to start', error);
          return null;
        })
      : Promise.resolve(null);

    void appRuntimeModule
      .then(({ startAppRuntime }) => {
        if (disposed) return;
        return startAppRuntime({
          router,
          pinia,
          scope,
          coreStoresLoad: startupSettled,
          loadCoreStores,
          nativeBoot,
          isDisposed: () => disposed,
          registerDisposer,
          claimTopicsOwnership,
          wasStartupTopicsSeeded: () => startupTopicsSeeded && signals.getTopicsWriteEpoch() === 0,
        });
      })
      .catch((error) => {
        console.warn('app runtime failed to start', error);
      });
  });

  onBeforeUnmount(() => {
    disposed = true;
    scope.stop();
    while (disposers.length > 0) {
      try {
        void disposers.pop()?.();
      } catch (err) {
        console.warn('event listener could not be removed', err);
      }
    }
  });
}

/**
 * Install the lifetime orchestration of a standalone composer window.
 *
 * A popout exists to write one message; its native lifecycle handlers load
 * asynchronously so the main entry bundle stays lean.
 */
export function useComposeWindowBootstrap(): void {
  const pinia = getActivePinia();
  const scope = effectScope(true);
  const disposers: Disposer[] = [];
  let disposed = false;

  void import('./composeRuntime')
    .then(({ startComposeWindowRuntime }) => {
      if (disposed) return;
      startComposeWindowRuntime({
        pinia,
        scope,
        isDisposed: () => disposed,
        registerDisposer: (dispose) => {
          if (disposed) void dispose();
          else disposers.push(dispose);
        },
      });
    })
    .catch((error) => {
      console.warn('compose runtime failed to start', error);
    });

  onScopeDispose(() => {
    disposed = true;
    scope.stop();
    while (disposers.length > 0) {
      try {
        void disposers.pop()?.();
      } catch (err) {
        console.warn('compose disposer failed', err);
      }
    }
  });
}
