// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { defineComponent, h, nextTick, ref, shallowRef } from 'vue';
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { i18n } from '@/i18n';
import { installFocusReturn } from '@/utils/focusReturn';
import CalendarPopover from '@/components/calendar/CalendarPopover.vue';
import BottomSheet from './BottomSheet.vue';
import ContextMenu from './ContextMenu.vue';

/** Menus, sheets and popovers hand focus back the way the dialogs do. */
describe('focus return of the other surfaces', () => {
  let uninstall: () => void;
  let wrapper: VueWrapper | null = null;
  let pinia: ReturnType<typeof createPinia>;

  beforeEach(() => {
    pinia = createPinia();
    setActivePinia(pinia);
    uninstall = installFocusReturn();
    vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
    document.body.innerHTML = '<button id="trigger">open</button><button id="row">row</button><textarea></textarea>';
    (document.activeElement as HTMLElement | null)?.blur();
  });
  afterEach(() => {
    wrapper?.unmount();
    wrapper = null;
    uninstall();
    document.body.innerHTML = '';
    vi.unstubAllGlobals();
  });

  const $ = (selector: string) => document.querySelector<HTMLElement>(selector)!;
  const later = () => new Promise((resolve) => setTimeout(resolve));
  function click(element: Element) {
    element.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    element.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  }
  async function settled() {
    await flushPromises();
    await nextTick();
    await later();
  }
  const global = () => ({ plugins: [pinia, i18n] });

  const anchor = { left: 0, right: 0, top: 0, bottom: 0 };
  const open = shallowRef(false);
  const mountedWhileOpen = ref(false);
  const returnTo = shallowRef<HTMLElement | null>(null);

  const surfaces = [
    ['context menu', () => h(ContextMenu, {
      open: open.value, anchor, label: 'menu', returnTo: returnTo.value && new WeakRef(returnTo.value), onClose: () => { open.value = false; },
    }, () => h('button', { role: 'menuitem', id: 'inside' }, 'item'))],
    ['bottom sheet', () => h(BottomSheet, {
      open: open.value, label: 'sheet', onDismiss: () => { open.value = false; },
    }, () => h('button', { id: 'inside' }, 'item'))],
    ['calendar popover', () => h(CalendarPopover, {
      anchor: open.value ? anchor : null, onClose: () => { open.value = false; },
    }, () => h('button', { id: 'inside' }, 'item'))],
  ] as const;

  /** Mounted closed and then opened, or mounted open and removed to close, as the callers do both. */
  function host(surface: () => ReturnType<typeof h>) {
    open.value = false;
    mountedWhileOpen.value = false;
    returnTo.value = null;
    return mount(defineComponent({
      setup: () => () => (mountedWhileOpen.value && !open.value ? null : surface()),
    }), { attachTo: document.body, global: global() });
  }

  describe.each(surfaces)('%s', (_, surface) => {
    it.each([
      ['closing', false],
      ['unmounting', true],
    ])('returns to the clicked trigger on %s', async (_, unmounts) => {
      wrapper = host(surface);
      mountedWhileOpen.value = unmounts;
      click($('#trigger'));
      open.value = true;
      await settled();
      $('#inside').focus();
      open.value = false;
      await settled();
      expect(document.activeElement).toBe($('#trigger'));
    });

    it('keeps focus where the chosen action moved it', async () => {
      wrapper = host(surface);
      click($('#trigger'));
      open.value = true;
      await settled();
      $('textarea').focus();
      open.value = false;
      await settled();
      expect(document.activeElement).toBe($('textarea'));
    });
  });

  it('returns a right-click menu to the row it names', async () => {
    wrapper = host(surfaces[0][1]);
    returnTo.value = $('#row');
    open.value = true;
    await settled();
    expect(document.activeElement).toBe($('#inside'));
    $('#inside').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    await settled();
    expect(document.activeElement).toBe($('#row'));
  });

  it.each([
    ['the menu backdrop', surfaces[0][1], '.context-menu-backdrop'],
    ['outside the popover', surfaces[2][1], 'textarea'],
  ])('does not pull focus back after a press on %s', async (_, surface, outside) => {
    wrapper = host(surface);
    click($('#trigger'));
    open.value = true;
    await settled();
    $('#inside').focus();
    $(outside).dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    (document.activeElement as HTMLElement).blur();
    await settled();
    expect(open.value).toBe(false);
    expect(document.activeElement).toBe(document.body);
  });
});
