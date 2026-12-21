// @vitest-environment jsdom

import { describe, expect, it } from 'vitest';
import { installKeyboardInset, keyboardInset, keyboardShrankPage, keyboardVisible } from './keyboardInset';

describe('keyboardInset', () => {
  it('measures what the keyboard covers below the visual viewport', () => {
    expect(keyboardInset(852, { height: 516, offsetTop: 0, scale: 1 })).toBe(336);
    expect(keyboardInset(852, { height: 516, offsetTop: 100, scale: 1 })).toBe(236);
  });

  it('ignores toolbars, rounding and pinch zoom', () => {
    expect(keyboardInset(852, { height: 852, offsetTop: 0, scale: 1 })).toBe(0);
    expect(keyboardInset(852, { height: 800, offsetTop: 0, scale: 1 })).toBe(0);
    expect(keyboardInset(852, { height: 400, offsetTop: 0, scale: 2 })).toBe(0);
  });

  it('tells a page that shrank for the keyboard from a browser toolbar', () => {
    expect(keyboardShrankPage(852, { height: 516, offsetTop: 0, scale: 1 })).toBe(true);
    expect(keyboardShrankPage(852, { height: 796, offsetTop: 0, scale: 1 })).toBe(false);
    expect(keyboardShrankPage(852, { height: 400, offsetTop: 0, scale: 2 })).toBe(false);
  });
});

describe('installKeyboardInset', () => {
  function fakeWindow({ coarse = true } = {}) {
    const viewport = Object.assign(new EventTarget(), { height: 852, offsetTop: 0, scale: 1 });
    const root = document.createElement('html');
    const doc = Object.assign(new EventTarget(), { documentElement: root, activeElement: null as Element | null });
    const win = Object.assign(new EventTarget(), {
      visualViewport: viewport,
      innerHeight: 852,
      innerWidth: 393,
      scrollY: 0,
      scrollTo: () => {},
      matchMedia: (query: string) => ({ matches: coarse && query === '(pointer: coarse)' }),
      document: doc,
    }) as unknown as Window & { innerHeight: number; innerWidth: number };
    /** Android with interactive-widget=resizes-content: the whole page shrinks. */
    const resize = (height: number, width = win.innerWidth) => {
      win.innerHeight = height;
      win.innerWidth = width;
      viewport.height = height;
      win.dispatchEvent(new Event('resize'));
    };
    const focus = (element: Element | null) => {
      doc.activeElement = element;
      doc.dispatchEvent(new Event(element ? 'focusin' : 'focusout'));
    };
    return { win, viewport, root, resize, focus };
  }

  const textField = () => document.createElement('textarea');

  it('turns the keyboard into the bottom safe area and back', () => {
    const { win, viewport, root } = fakeWindow();
    const dispose = installKeyboardInset(win);
    expect(root.style.getPropertyValue('--satchel-safe-area-bottom')).toBe('');

    viewport.height = 516;
    viewport.dispatchEvent(new Event('resize'));
    expect(root.style.getPropertyValue('--satchel-safe-area-bottom')).toBe('336px');
    expect(keyboardVisible.value).toBe(true);

    viewport.height = 852;
    viewport.dispatchEvent(new Event('resize'));
    expect(root.style.getPropertyValue('--satchel-safe-area-bottom')).toBe('');
    expect(keyboardVisible.value).toBe(false);
    dispose();
  });

  it('sees the keyboard on a page that shrank for it while a field has the focus', () => {
    const { win, resize, focus } = fakeWindow();
    const dispose = installKeyboardInset(win);
    focus(textField());
    resize(516);
    expect(keyboardVisible.value).toBe(true);
    // Back gesture: the keyboard goes, the focus stays.
    resize(852);
    expect(keyboardVisible.value).toBe(false);
    resize(516);
    expect(keyboardVisible.value).toBe(true);
    dispose();
  });

  it('takes a shorter page without a focused field, a rotation or a mouse for no keyboard', () => {
    const touch = fakeWindow();
    let dispose = installKeyboardInset(touch.win);
    touch.resize(516);
    expect(keyboardVisible.value).toBe(false);
    touch.resize(852);
    touch.focus(textField());
    // Landscape: shorter, but wider too.
    touch.resize(393, 852);
    expect(keyboardVisible.value).toBe(false);
    dispose();

    const mouse = fakeWindow({ coarse: false });
    dispose = installKeyboardInset(mouse.win);
    mouse.focus(textField());
    mouse.resize(516);
    expect(keyboardVisible.value).toBe(false);
    dispose();
  });
});
