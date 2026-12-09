import { defineAsyncComponent, onBeforeUnmount, type AsyncComponentLoader, type Component } from 'vue';
import { captureOpener, holdOpener, registerSurface, returnFocus, type Opener } from '@/utils/focusReturn';

/** Focus return for a surface that is not a focus trap's: a menu, sheet, popover or panel. */
export function useFocusReturn(root: () => Element | null | undefined) {
  let release: (() => void) | null = null;
  let opener: Opener = [];

  /** Drop the opener without returning to it: the user went elsewhere. */
  function forfeit() {
    release?.();
    release = null;
    opener = [];
  }

  /** Call as the surface opens. `from` names a trigger the click cannot. */
  function remember(from?: HTMLElement | null) {
    const next = captureOpener(from);
    // A re-anchor with nothing to name keeps what it had.
    if (release && !next.length) return;
    forfeit();
    opener = next;
    release = registerSurface(root, next);
  }

  /** Call as it closes; unmounting does so by itself. */
  function restore() {
    if (release) returnFocus(opener, root());
    forfeit();
  }

  onBeforeUnmount(restore);

  return { remember, restore, forfeit };
}

/** `defineAsyncComponent` for a surface: a first load must not lose who asked. */
export function defineAsyncSurface<T extends Component>(loader: AsyncComponentLoader<T>): T {
  return defineAsyncComponent<T>(() => {
    const reopen = holdOpener();
    return loader().then((loaded) => {
      reopen();
      return loaded;
    });
  });
}
