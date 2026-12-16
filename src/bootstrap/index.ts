import { effectScope, onBeforeUnmount, onMounted, onScopeDispose } from 'vue';
import { getActivePinia } from 'pinia';
import { useRouter } from 'vue-router';
import { useAccountsStore } from '@/stores/accounts';
import { useConnectionStore } from '@/stores/connection';
import { useMailboxesStore } from '@/stores/mailboxes';
import { useShellSignalsStore } from '@/stores/shellSignals';
import { useThreadsStore } from '@/stores/threads';
import { backendCommandsAvailable, backendListTopics } from '@/services/backend';
import { useOverlayBackButton } from '@/composables/useOverlayBackButton';

/** What an event registration hands back so it can be taken down again. */
export type Disposer = () => void | Promise<void>;

/**
 * Install the root application's lifetime orchestration.
 *
 * Only the three first-paint stores (`accounts`, `mailboxes`, `threads`) and
 * the mobile overlay Back hook stay in the initial bundle. Keyboard shortcuts,
 * auxiliary stores, background sync, and native Tauri listeners load right
 * after mount via `./appRuntime` (and `./nativeRuntime` on native shells).
 */
export function useAppBootstrap(): void {
  useOverlayBackButton();

  const router = useRouter();
  const pinia = getActivePinia();
  const accountsStore = useAccountsStore(pinia);
  const mailboxesStore = useMailboxesStore(pinia);
  const threadsStore = useThreadsStore(pinia);
  const connectionStore = useConnectionStore(pinia);
  const signals = useShellSignalsStore(pinia);

  const scope = effectScope(true);
  const disposers: Disposer[] = [];
  let disposed = false;

  // Buffer any keydown that arrives in the brief window before `./appRuntime`
  // mounts the keyboard controller, so early keystrokes are never lost.
  const earlyKeys: KeyboardEvent[] = [];
  let keyboardHandler: ((event: KeyboardEvent) => void) | null = null;
  const earlyKeyListener = (event: KeyboardEvent) => {
    if (keyboardHandler || event.defaultPrevented) return;
    earlyKeys.push(event);
  };
  if (typeof window !== 'undefined') {
    window.addEventListener('keydown', earlyKeyListener);
  }

  function registerDisposer(dispose: Disposer) {
    if (disposed) void dispose();
    else disposers.push(dispose);
  }

  function attachKeyboard(handler: (event: KeyboardEvent) => void) {
    keyboardHandler = handler;
    if (typeof window !== 'undefined') {
      window.removeEventListener('keydown', earlyKeyListener);
    }
    while (earlyKeys.length > 0 && !disposed) {
      const event = earlyKeys.shift()!;
      handler(event);
    }
  }

  async function loadCoreStores() {
    await Promise.all([
      accountsStore.load(),
      mailboxesStore.load(),
      threadsStore.load(),
      backendCommandsAvailable()
        ? backendListTopics()
          .then((rows) => { if (signals.topicItems.length === 0) signals.topicItems = rows; })
          .catch(() => {})
        : Promise.resolve(),
    ]);
    if (accountsStore.accounts.some((account) => account.kind === 'rss')) {
      const { useFeedsStore } = await import('@/stores/feeds');
      await useFeedsStore(pinia).load();
    }
  }

  const appRuntimeModule = import('./appRuntime');

  onMounted(() => {
    const coreStoresLoad = loadCoreStores().catch((error) => {
      console.error('core stores failed to load', error);
      connectionStore.reportBackendError('threads', error);
    });
    void appRuntimeModule
      .then(({ startAppRuntime }) => {
        if (disposed) return;
        return startAppRuntime({
          router,
          pinia,
          scope,
          coreStoresLoad,
          loadCoreStores,
          isDisposed: () => disposed,
          registerDisposer,
          attachKeyboard,
        });
      })
      .catch((error) => {
        console.warn('app runtime failed to start', error);
      });
  });

  onBeforeUnmount(() => {
    disposed = true;
    if (typeof window !== 'undefined') {
      window.removeEventListener('keydown', earlyKeyListener);
    }
    earlyKeys.length = 0;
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
