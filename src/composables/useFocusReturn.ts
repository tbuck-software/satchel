import {
  defineAsyncComponent, defineComponent, getCurrentInstance, h, inject, onBeforeUnmount, onBeforeUpdate, onMounted, provide, ref,
  type AsyncComponentLoader, type Component, type InjectionKey, type VNode,
} from 'vue';
import {
  captureOpener, closeSurface, registerSurface, releaseSurface, returnFocus, type Opener, type Surface,
} from '@/utils/focusReturn';
import { useUiStore } from '@/stores/ui';
import { announcedErrors } from '@/utils/announcedErrors';

const REQUESTED: InjectionKey<() => Opener | null> = Symbol('opener');

/** Focus return for a surface that is not a focus trap's: a menu, sheet, popover or panel. */
export function useFocusReturn(root: () => Element | null | undefined) {
  let requested = inject(REQUESTED, null)?.() ?? null;
  let surface: Surface | null = null;

  /** Drop the opener without returning to it: the user went elsewhere. */
  function forfeit() {
    if (surface) releaseSurface(surface);
    surface = null;
  }

  /** Call as the surface opens. `from` names a trigger the click cannot. */
  function remember(from?: HTMLElement | null) {
    const next = from ? captureOpener(from) : requested ?? captureOpener();
    requested = null;
    // A re-anchor with nothing to name keeps what it had.
    if (surface && !next.length) return;
    forfeit();
    surface = registerSurface(root, next);
  }

  /** Call as it closes; unmounting does so by itself. */
  function restore() {
    if (surface) returnFocus(surface);
    forfeit();
    closeSurface(root);
  }

  onMounted(() => { requested = null; });
  onBeforeUnmount(restore);

  return { remember, restore, forfeit };
}

// Declared here: the catalogue splitter reads even a type import as loading the module.
/** Surfaces whose open state the UI store holds, where it would count without a dialog to close. */
export type StoreSurface = 'omni' | 'shortcuts' | 'settings' | 'accountSetup' | 'mailboxSwitcher';

/** One instance that was asked for when its chunk failed. */
export interface FailedSurface {
  /** Still asked for, and nothing has loaded or retried it since. */
  waiting: () => boolean;
  retry: () => void;
  /** Hands over the way to take the notice down with the request. */
  noticed: (clear: () => void) => void;
}

export interface AsyncSurfaceOptions {
  /** The attribute that asks for the surface. Without it on the tag, being mounted is the request. */
  request?: string;
  /**
   * Withdraws the request while the chunk is still loading; `false` refuses. Defaults to the
   * surface's own `close`, `dismiss` or `cancel` listener, so state held elsewhere needs this.
   */
  dismiss?: () => unknown;
  /** The UI store state to take back after a failed load, so nothing counts as open unseen. */
  store?: StoreSurface;
  /** `false` where the UI store already counts the surface on the back stack. */
  counted?: boolean;
  /** A menu: a press or a navigation while it loads withdraws it, and focus stays where it went. */
  transient?: boolean;
}

/**
 * `defineAsyncComponent` for a surface. Each request takes its own opener and hands it over when
 * the chunk lands; closing or superseding the request before then drops it. Until the chunk is
 * there, this holds the surface's place on the back stack, so Escape and Back cancel the open.
 * A chunk that fails gives the place up and offers a retry; the request stays unless it is
 * `store` state, which is taken back.
 */
export function defineAsyncSurface<T extends Component>(
  loader: AsyncComponentLoader<T>,
  { request = 'open', dismiss, store, counted = true, transient = false }: AsyncSurfaceOptions = {},
): T {
  let loaded = false;
  const waiting = new Set<() => void>();
  /** Each answers with itself if it was asked for. */
  const failing = new Set<() => FailedSurface | undefined>();
  /** Notices that outlive the instance that asked, whose request was taken back. */
  const orphans = new Set<() => void>();
  const Inner: Component = defineAsyncComponent({
    loader: () => loader().then((component) => {
      loaded = true;
      // The entries go before the surface renders and takes its own.
      for (const release of waiting) release();
      for (const clear of orphans) clear();
      orphans.clear();
      return component;
    }, async (error: unknown) => {
      const asked = [...failing].flatMap((fail) => fail() ?? []);
      if (asked.length) {
        try {
          (await import('./surfaceFailure')).reportSurfaceFailure(asked, store, orphans);
          announcedErrors.add(error as object);
        } catch {
          dismiss?.();
        }
      }
      throw error;
    }),
    // With one, Vue reports a rejected chunk instead of throwing.
    errorComponent: { render: () => null },
  });
  return defineComponent({
    inheritAttrs: false,
    setup(_, { attrs, slots }) {
      let asked: unknown;
      let opener: Opener | null = null;
      let arrived = false;
      let release: (() => void) | null = null;
      // Vue only runs the loader again for a new instance.
      const attempt = ref(0);
      let failed = false;
      let clearNotice: (() => void) | undefined;
      // Absent in windows without a router.
      const router = getCurrentInstance()?.appContext.config.globalProperties.$router;

      function dismissNotice() {
        clearNotice?.();
        clearNotice = undefined;
      }

      function retry() {
        dismissNotice();
        failed = false;
        attempt.value += 1;
        if (asked) hold();
      }

      function fail() {
        release?.();
        failed = true;
        if (!asked) return undefined;
        return {
          waiting: () => failed && Boolean(asked),
          retry,
          noticed: (clear: () => void) => { clearNotice = clear; },
        };
      }
      failing.add(fail);

      function hold() {
        const listener = (attrs.onClose ?? attrs.onDismiss ?? attrs.onCancel) as (() => unknown) | undefined;
        // Only `dismiss` can refuse: `@close="open = false"` returns `false` too.
        const close = dismiss ?? (listener && (() => { listener(); }));
        if (loaded || release || !close) return;
        const ui = useUiStore();
        const cancel = () => {
          if (close() === false) return;
          release?.();
          // The surface never took focus, so this only repairs what the click left behind.
          if (opener) returnFocus({ root: () => null, opener, entered: false });
          opener = null;
        };
        // Windows without the app's keyboard handling still have to hear Escape.
        const onKeydown = (event: KeyboardEvent) => {
          if (event.key !== 'Escape' || event.defaultPrevented) return;
          event.preventDefault();
          ui.dismissTopmostOverlay();
        };
        const unregister = ui.registerOverlay({ isOpen: () => true, dismiss: cancel, counted });
        window.addEventListener('keydown', onKeydown);
        const withdraw = () => {
          close();
          release?.();
          opener = null;
        };
        let unhook: (() => void) | undefined;
        if (transient) {
          window.addEventListener('pointerdown', withdraw, true);
          unhook = router?.afterEach(withdraw);
        }
        release = () => {
          unregister();
          window.removeEventListener('keydown', onKeydown);
          window.removeEventListener('pointerdown', withdraw, true);
          unhook?.();
          waiting.delete(release!);
          release = null;
        };
        waiting.add(release);
      }

      function take() {
        const next = request in attrs ? attrs[request] : true;
        if (next === asked) return;
        asked = next;
        if (!next) dismissNotice();
        else if (failed) retry();
        // Once the surface is there it captures for itself.
        opener = next && !arrived ? captureOpener() : null;
        if (next && !arrived) hold();
        else release?.();
      }
      take();
      onBeforeUpdate(take);
      onBeforeUnmount(() => {
        failing.delete(fail);
        release?.();
        dismissNotice();
      });
      provide(REQUESTED, () => {
        const taken = opener;
        opener = null;
        return taken;
      });
      // Vue copies vnode hooks onto the loaded component, which is the one that counts.
      const onVnodeMounted = (vnode: VNode) => {
        if (vnode.type === Inner) return;
        arrived = true;
        opener = null;
      };
      return () => h(Inner, { ...attrs, key: attempt.value, onVnodeMounted }, slots);
    },
  }) as unknown as T;
}
