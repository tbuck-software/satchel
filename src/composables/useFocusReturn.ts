import {
  defineAsyncComponent, defineComponent, h, inject, onBeforeUnmount, onBeforeUpdate, onMounted, provide,
  type AsyncComponentLoader, type Component, type InjectionKey, type VNode,
} from 'vue';
import {
  captureOpener, closeSurface, registerSurface, releaseSurface, returnFocus, type Opener, type Surface,
} from '@/utils/focusReturn';
import { useUiStore } from '@/stores/ui';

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

export interface AsyncSurfaceOptions {
  /** The attribute that asks for the surface. Without it on the tag, being mounted is the request. */
  request?: string;
  /**
   * Withdraws the request while the chunk is still loading; `false` refuses. Defaults to the
   * surface's own `close`, `dismiss` or `cancel` listener, so state held elsewhere needs this.
   */
  dismiss?: () => unknown;
}

/**
 * `defineAsyncComponent` for a surface. Each request takes its own opener and hands it over when
 * the chunk lands; closing or superseding the request before then drops it. Until the chunk is
 * there, this holds the surface's place on the back stack, so Escape and Back cancel the open.
 */
export function defineAsyncSurface<T extends Component>(
  loader: AsyncComponentLoader<T>,
  { request = 'open', dismiss }: AsyncSurfaceOptions = {},
): T {
  let loaded = false;
  const waiting = new Set<() => void>();
  // The entries go before the surface renders and takes its own.
  const Inner: Component = defineAsyncComponent(() => loader().then((component) => {
    loaded = true;
    for (const release of waiting) release();
    return component;
  }));
  return defineComponent({
    inheritAttrs: false,
    setup(_, { attrs, slots }) {
      let asked: unknown;
      let opener: Opener | null = null;
      let arrived = false;
      let release: (() => void) | null = null;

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
        const unregister = ui.registerOverlay({ isOpen: () => true, dismiss: cancel });
        window.addEventListener('keydown', onKeydown);
        release = () => {
          unregister();
          window.removeEventListener('keydown', onKeydown);
          waiting.delete(release!);
          release = null;
        };
        waiting.add(release);
      }

      function take() {
        const next = request in attrs ? attrs[request] : true;
        if (next === asked) return;
        asked = next;
        // Once the surface is there it captures for itself.
        opener = next && !arrived ? captureOpener() : null;
        if (next && !arrived) hold();
        else release?.();
      }
      take();
      onBeforeUpdate(take);
      onBeforeUnmount(() => release?.());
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
      return () => h(Inner, { ...attrs, onVnodeMounted }, slots);
    },
  }) as unknown as T;
}
