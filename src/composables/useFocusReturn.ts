import {
  defineAsyncComponent, defineComponent, h, inject, onBeforeUnmount, onBeforeUpdate, onMounted, provide,
  type AsyncComponentLoader, type Component, type InjectionKey, type VNode,
} from 'vue';
import {
  captureOpener, closeSurface, registerSurface, releaseSurface, returnFocus, type Opener, type Surface,
} from '@/utils/focusReturn';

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

/**
 * `defineAsyncComponent` for a surface. Each request takes its own opener and hands it over when
 * the chunk lands; closing or superseding the request before then drops it.
 * `request` names the attribute that asks. Without it on the tag, being mounted is the request.
 */
export function defineAsyncSurface<T extends Component>(loader: AsyncComponentLoader<T>, request = 'open'): T {
  const Inner: Component = defineAsyncComponent(loader);
  return defineComponent({
    inheritAttrs: false,
    setup(_, { attrs, slots }) {
      let asked: unknown;
      let opener: Opener | null = null;
      let arrived = false;
      function take() {
        const next = request in attrs ? attrs[request] : true;
        if (next === asked) return;
        asked = next;
        // Once the surface is there it captures for itself.
        opener = next && !arrived ? captureOpener() : null;
      }
      take();
      onBeforeUpdate(take);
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
