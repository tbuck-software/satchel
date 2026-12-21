/**
 * Keeps the on-screen keyboard out of the layout.
 *
 * iOS lays the keyboard over the page: the layout viewport keeps its height,
 * only `visualViewport` shrinks, and everything docked to the bottom — Send,
 * Save, a sheet's buttons — ends up underneath it. Android does the same when
 * the WebView runs edge to edge and `interactive-widget` is not honoured.
 *
 * The keyboard is system UI at the bottom edge, which is exactly what
 * `--satchel-safe-area-bottom` already describes. While it is up, this writes
 * its height into that property on `<html>`; the shell, the composer, sheets
 * and dialogs already pad themselves by it, so they shrink to the visible area
 * without knowing about keyboards. When it goes down the property is removed
 * and `env(safe-area-inset-bottom)` from base.css applies again.
 */

import { readonly, ref } from 'vue';

/** Anything smaller is a browser toolbar or rounding, not a keyboard. */
const MIN_KEYBOARD_PX = 80;
/**
 * A page that shrank by more than this while a field holds the focus did so
 * for the keyboard. Larger than the overlay threshold: Chrome's address bar
 * alone takes ~56px when it slides back in.
 */
const MIN_RESIZED_KEYBOARD_PX = 120;

const PROPERTY = '--satchel-safe-area-bottom';
/** The keyboard alone, for what should stay behind it rather than ride on it. */
const KEYBOARD_PROPERTY = '--satchel-keyboard-inset';

const keyboardUp = ref(false);

/**
 * Whether the on-screen keyboard is up, for chrome that should step aside
 * while it is (the phone's tab bar). Only ever hide things that cannot hold
 * focus this way: hiding a focused field blurs it.
 */
export const keyboardVisible = readonly(keyboardUp);

export interface KeyboardViewport {
  height: number;
  offsetTop: number;
  scale: number;
}

/** Height the keyboard covers at the bottom of the layout viewport, or 0. */
export function keyboardInset(layoutHeight: number, viewport: KeyboardViewport): number {
  // Pinch zoom shrinks the visual viewport too; that is not a keyboard.
  if (viewport.scale > 1.01) return 0;
  const covered = Math.round(layoutHeight - viewport.offsetTop - viewport.height);
  return covered >= MIN_KEYBOARD_PX ? covered : 0;
}

/**
 * Whether a page that resized for the keyboard has it up: the visible height
 * fell well short of the tallest seen at this width.
 */
export function keyboardShrankPage(fullHeight: number, viewport: KeyboardViewport): boolean {
  if (viewport.scale > 1.01) return false;
  return fullHeight - viewport.height > MIN_RESIZED_KEYBOARD_PX;
}

/** Fields that raise the on-screen keyboard when they hold the focus. */
function raisesKeyboard(element: Element | null): boolean {
  if (!element) return false;
  if ((element as HTMLElement).isContentEditable) return true;
  if (element.tagName === 'TEXTAREA') return !(element as HTMLTextAreaElement).readOnly;
  if (element.tagName !== 'INPUT') return false;
  const input = element as HTMLInputElement;
  return !input.readOnly && !NON_TEXT_INPUTS.has(input.type);
}

const NON_TEXT_INPUTS = new Set([
  'button', 'checkbox', 'color', 'file', 'hidden', 'image', 'radio', 'range', 'reset', 'submit',
]);

export function installKeyboardInset(win: Window = window): () => void {
  const viewport = win.visualViewport;
  if (!viewport) return () => {};
  const doc = win.document;
  const root = doc.documentElement;
  // Only a finger raises an on-screen keyboard. A desktop window made shorter
  // by hand is not one.
  const touch = win.matchMedia?.('(pointer: coarse)');
  /** Tallest visible height per page width; the width survives the keyboard. */
  const fullHeights = new Map<number, number>();
  let applied = 0;

  const update = () => {
    const inset = keyboardInset(win.innerHeight, viewport);
    const fullHeight = Math.max(fullHeights.get(win.innerWidth) ?? 0, win.innerHeight, viewport.height);
    fullHeights.set(win.innerWidth, fullHeight);
    keyboardUp.value = inset > 0 || (
      touch?.matches === true
      && raisesKeyboard(doc.activeElement)
      && keyboardShrankPage(fullHeight, viewport)
    );
    if (inset === applied) return;
    applied = inset;
    if (inset) {
      root.style.setProperty(PROPERTY, `${inset}px`);
      root.style.setProperty(KEYBOARD_PROPERTY, `${inset}px`);
    } else {
      root.style.removeProperty(PROPERTY);
      root.style.removeProperty(KEYBOARD_PROPERTY);
    }
    // iOS scrolls the whole page to bring a focused field into view. The
    // shell has already shrunk around the field, so that scroll only pushes
    // the header off the top.
    if (win.scrollY) win.scrollTo(0, 0);
  };

  viewport.addEventListener('resize', update);
  viewport.addEventListener('scroll', update);
  win.addEventListener('resize', update);
  // Leaving a field closes the keyboard, but a page held short by something
  // else (split screen) must not read as a keyboard once nothing is focused.
  doc.addEventListener('focusin', update);
  doc.addEventListener('focusout', update);
  update();
  return () => {
    viewport.removeEventListener('resize', update);
    viewport.removeEventListener('scroll', update);
    win.removeEventListener('resize', update);
    doc.removeEventListener('focusin', update);
    doc.removeEventListener('focusout', update);
    root.style.removeProperty(PROPERTY);
    root.style.removeProperty(KEYBOARD_PROPERTY);
    keyboardUp.value = false;
  };
}
