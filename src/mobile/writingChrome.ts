/**
 * The touch format bar and the chrome it displaces.
 *
 * On a touch device the editor's format bar rides on the on-screen keyboard,
 * and only while the keyboard is up: shown on focus alone, it sat at the
 * bottom of the screen under Send whenever the keyboard was down. While it is
 * there, whatever else is docked to the bottom edge — tab bar, the composer's
 * send row, a thread's actions, floating buttons — steps aside, so the bar is
 * the one thing between the text and the keys. `html.is-writing` says so;
 * base.css hides `[data-bottom-bar]` and `[data-fab]` under it.
 *
 * Several editors can be mounted at once (the reply and its quoted history),
 * so each one registers while its bar is shown and the class stays as long
 * as any is.
 */

import { computed, onBeforeUnmount, watch, type Ref } from 'vue';
import { keyboardVisible } from '@/mobile/keyboardInset';

const WRITING_CLASS = 'is-writing';

const writers = new Set<symbol>();

function sync(doc: Document) {
  doc.documentElement.classList.toggle(WRITING_CLASS, writers.size > 0);
}

/** Whether the primary pointer is a finger, the device an on-screen keyboard comes with. */
export function hasCoarsePointer(win: Window | undefined = typeof window === 'undefined' ? undefined : window): boolean {
  return win?.matchMedia?.('(pointer: coarse)').matches === true;
}

/**
 * Whether this editor's format bar is up: a finger, the editor focused, the
 * keyboard up. The keyboard closing with the focus kept (Android's back
 * gesture) takes the bar down; the next tap that raises it brings it back.
 */
export function useTouchFormatBar(focused: Ref<boolean>, disabled: () => boolean) {
  const touch = hasCoarsePointer();
  const owner = Symbol('format-bar');
  const shown = computed(() => touch && focused.value && keyboardVisible.value && !disabled());

  watch(shown, (on) => {
    if (on) writers.add(owner);
    else writers.delete(owner);
    sync(document);
  }, { immediate: true });

  onBeforeUnmount(() => {
    if (!writers.delete(owner)) return;
    sync(document);
  });

  return { touch, shown };
}
