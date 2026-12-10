// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { defineComponent, h, nextTick, ref } from 'vue';
import { createMemoryHistory, createRouter } from 'vue-router';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { useUiStore } from '@/stores/ui';
import { useToast } from '@/composables/useToast';
import { announcedErrors } from '@/utils/announcedErrors';
import {
  captureOpener, carryOpener, goToDestination, holdOpener, installFocusReturn, settleFocus,
} from '@/utils/focusReturn';
import { defineAsyncSurface, useFocusReturn } from './useFocusReturn';
import { useFocusTrap } from './useFocusTrap';

const Overlay = defineComponent({
  props: {
    open: { type: Boolean, default: undefined },
    moveFocusIn: { type: Boolean, default: true },
    withAutofocus: { type: Boolean, default: false },
  },
  setup(props) {
    const panel = ref<HTMLElement | null>(null);
    const trap = useFocusTrap(panel, {
      isOpen: props.open === undefined ? undefined : () => props.open === true,
      moveFocusIn: () => props.moveFocusIn,
    });
    return () =>
      props.open === false
        ? null
        : h('div', { ref: panel, tabindex: -1, onKeydown: onKey }, [
            h('button', { class: 'first' }, 'first'),
            h('input', { class: 'middle', ...(props.withAutofocus ? { autofocus: true } : {}) }),
            h('button', { class: 'last' }, 'last'),
          ]);

    function onKey(event: KeyboardEvent) {
      if (event.key === 'Tab') trap.onTab(event);
    }
  },
});

/** Focus moves in a tick after the overlay renders. */
async function settled() {
  await nextTick();
  await nextTick();
}

function opener() {
  const button = document.createElement('button');
  document.body.append(button);
  button.focus();
  return button;
}

function tab(wrapper: ReturnType<typeof mount>, shiftKey = false) {
  return wrapper.find('div').trigger('keydown', { key: 'Tab', shiftKey });
}

describe('useFocusTrap', () => {
  it.each([
    '<button style="display:none">hidden</button>',
    '<div hidden><button>hidden</button></div>',
    '<button style="visibility:hidden">hidden</button>',
    '<fieldset disabled><button>disabled</button></fieldset>',
    '<div inert><button>inert</button></div>',
    '<input type="hidden">',
    '<button tabindex="-2">programmatic</button>',
  ])('skips unavailable controls in both directions: %s', async (markup) => {
    const wrapper = mount(Overlay, { attachTo: document.body });
    await settled();
    wrapper.find('.first').element.insertAdjacentHTML('afterend', markup);
    await tab(wrapper);
    expect(document.activeElement).toBe(wrapper.find('.middle').element);
    await tab(wrapper, true);
    expect(document.activeElement).toBe(wrapper.find('.first').element);
    wrapper.unmount();
  });

  it('ignores autofocus on a hidden field when opening', async () => {
    const open = ref(false);
    const component = defineComponent({
      setup() {
        const panel = ref<HTMLElement | null>(null);
        useFocusTrap(panel, { isOpen: () => open.value });
        return () => h('div', { ref: panel, tabindex: -1 }, [
          h('input', { autofocus: true, type: 'hidden' }),
          h('button', { class: 'visible' }, 'visible'),
        ]);
      },
    });
    const wrapper = mount(component, { attachTo: document.body });
    open.value = true;
    await settled();
    expect(document.activeElement).toBe(wrapper.find('.visible').element);
    wrapper.unmount();
  });

  it('moves focus to the first focusable element when the overlay appears', async () => {
    const wrapper = mount(Overlay, { attachTo: document.body });
    await settled();

    expect(document.activeElement).toBe(wrapper.find('.first').element);
    wrapper.unmount();
  });

  it('prefers a field that asked for focus over the first one', async () => {
    const wrapper = mount(Overlay, { attachTo: document.body, props: { withAutofocus: true } });
    await settled();

    expect(document.activeElement).toBe(wrapper.find('.middle').element);
    wrapper.unmount();
  });

  /** Tab past the last element lands on the first, not on the page behind. */
  it('cycles forwards and backwards inside the overlay', async () => {
    const wrapper = mount(Overlay, { attachTo: document.body });
    await settled();
    const first = wrapper.find('.first').element;
    const last = wrapper.find('.last').element as HTMLElement;

    last.focus();
    await tab(wrapper);
    expect(document.activeElement).toBe(first);

    await tab(wrapper, true);
    expect(document.activeElement).toBe(last);
    wrapper.unmount();
  });

  it('gives the focus back to whatever opened it', async () => {
    const trigger = opener();
    const wrapper = mount(Overlay, { attachTo: document.body });
    await settled();
    expect(document.activeElement).not.toBe(trigger);

    wrapper.unmount();
    expect(document.activeElement).toBe(trigger);
    trigger.remove();
  });

  it('gives it back when the overlay closes without unmounting', async () => {
    const trigger = opener();
    const wrapper = mount(Overlay, { attachTo: document.body, props: { open: true } });
    await settled();
    expect(document.activeElement).toBe(wrapper.find('.first').element);

    await wrapper.setProps({ open: false });
    expect(document.activeElement).toBe(trigger);
    trigger.remove();
    wrapper.unmount();
  });

  /**
   * A sheet a finger opened must not pull the on-screen keyboard up with it —
   * but it still owes the focus back.
   */
  it('can skip moving focus in and still hand it back', async () => {
    const trigger = opener();
    const wrapper = mount(Overlay, { attachTo: document.body, props: { moveFocusIn: false } });
    await settled();
    expect(document.activeElement).toBe(trigger);

    wrapper.unmount();
    expect(document.activeElement).toBe(trigger);
    trigger.remove();
  });

  /**
   * The recipient field answers Tab by turning the typed address into a chip.
   * A trap that moved focus on anyway would take the field away mid-entry.
   */
  it('leaves a Tab a field inside already answered alone', async () => {
    const wrapper = mount(Overlay, { attachTo: document.body });
    await settled();
    const last = wrapper.find('.last').element as HTMLElement;
    last.focus();
    last.addEventListener('keydown', (event) => event.preventDefault(), { once: true });

    last.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
    expect(document.activeElement).toBe(last);
    wrapper.unmount();
  });

  it('brings focus back to the near end when it escaped the overlay', async () => {
    const outside = opener();
    const wrapper = mount(Overlay, { attachTo: document.body });
    await settled();

    outside.focus();
    await tab(wrapper);
    expect(document.activeElement).toBe(wrapper.find('.first').element);

    wrapper.unmount();
    outside.remove();
  });
});

/** WebKit on macOS: a click on a button reaches the page but moves no focus onto it. */
describe('useFocusTrap return focus after a click', () => {
  let uninstall: () => void;
  const mounted: Array<ReturnType<typeof mount>> = [];
  beforeEach(() => {
    uninstall = installFocusReturn();
  });
  afterEach(() => {
    while (mounted.length) mounted.pop()!.unmount();
    uninstall();
    document.body.innerHTML = '';
  });

  function page(markup: string) {
    (document.activeElement as HTMLElement | null)?.blur();
    document.body.innerHTML = markup;
    return (selector: string) => document.querySelector<HTMLElement>(selector)!;
  }
  /** What a keyboard activation or the end of a press dispatches. */
  const activate = (element: Element) => element.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  /** The press moves focus to the focusable ancestor, or takes it away: never onto the button. */
  function click(element: Element) {
    element.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    const rest = element.closest<HTMLElement>('[tabindex]');
    if (rest) rest.focus();
    else (document.activeElement as HTMLElement | null)?.blur();
    activate(element);
  }
  const keydown = (element: Element, key: string, init: KeyboardEventInit = {}) =>
    element.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, ...init }));
  /** The next task: what a timer, or a chunk off the disk, runs in. */
  const later = () => new Promise((resolve) => setTimeout(resolve));

  function open(component: Parameters<typeof mount>[0] = Overlay, options: Parameters<typeof mount>[1] = {}) {
    const host = document.body.appendChild(document.createElement('div'));
    const wrapper = mount(component, { ...options, attachTo: host });
    mounted.push(wrapper);
    return wrapper;
  }
  function close(wrapper: ReturnType<typeof mount>) {
    mounted.splice(mounted.indexOf(wrapper), 1);
    wrapper.unmount();
  }
  async function openAndClose(before: () => void = () => {}) {
    const wrapper = open();
    await settled();
    before();
    close(wrapper);
  }

  /** A menu as the shared ones behave: registered while up, with its items inside. */
  const Menu = defineComponent({
    setup() {
      const root = ref<HTMLElement | null>(null);
      useFocusReturn(() => root.value).remember();
      return () => h('div', { ref: root, role: 'menu' }, [h('button', { class: 'item' }, 'item')]);
    },
  });

  it('returns to the clicked trigger, also through its glyph', async () => {
    const $ = page('<button id="trigger"><svg></svg></button>');
    click($('svg'));
    expect(document.activeElement).toBe(document.body);
    await openAndClose();
    expect(document.activeElement).toBe($('#trigger'));
  });

  it('prefers the trigger over the focusable container the click focused', async () => {
    const $ = page('<div tabindex="-1" id="panel"><button id="trigger">open</button></div>');
    click($('#trigger'));
    $('#panel').focus();
    await openAndClose();
    expect(document.activeElement).toBe($('#trigger'));
  });

  it('keeps the focused element when a keyboard opened it after a click elsewhere', async () => {
    const $ = page('<button id="clicked">a</button><button id="focused">b</button>');
    click($('#clicked'));
    $('#focused').focus();
    keydown($('#focused'), 'Enter');
    activate($('#focused'));
    await openAndClose();
    expect(document.activeElement).toBe($('#focused'));
  });

  it('does not give a shortcut the button clicked before it', async () => {
    const $ = page('<button id="toolbar">archive</button>');
    click($('#toolbar'));
    keydown(document.body, 'k', { metaKey: true });
    await openAndClose();
    expect(document.activeElement).toBe(document.body);
  });

  it('does not give a dialog a timer opens the button clicked earlier', async () => {
    const $ = page('<button id="toolbar">archive</button>');
    click($('#toolbar'));
    await later();
    await openAndClose();
    expect(document.activeElement).toBe(document.body);
  });

  /** Escape blurs a field; returning there would swallow the single-key shortcuts. */
  it('does not return to a text field that was blurred', async () => {
    const $ = page('<input id="search">');
    click($('#search'));
    $('#search').focus();
    await later();
    keydown($('#search'), 'Escape');
    $('#search').blur();
    await openAndClose();
    expect(document.activeElement).toBe(document.body);
  });

  it('carries the trigger across an await', async () => {
    const $ = page('<button id="trigger">unlock</button>');
    click($('#trigger'));
    const resume = holdOpener();
    await later();
    resume();
    await openAndClose();
    expect(document.activeElement).toBe($('#trigger'));
  });

  it('drops a carried trigger nothing opened with', async () => {
    const $ = page('<button id="trigger">unlock</button>');
    $('#trigger').focus();
    const opener = [new WeakRef($('#trigger'))];
    $('#trigger').blur();
    carryOpener(opener);
    await later();
    await openAndClose();
    expect(document.activeElement).toBe(document.body);
  });

  it('returns to the trigger when focus never left the ancestor the click focused', async () => {
    const $ = page('<div tabindex="-1" id="cell"><button id="chip">open</button></div>');
    click($('#chip'));
    const host = document.body.appendChild(document.createElement('div'));
    const wrapper = mount(Overlay, { attachTo: host, props: { moveFocusIn: false } });
    mounted.push(wrapper);
    await settled();
    expect(document.activeElement).toBe($('#cell'));
    close(wrapper);
    expect(document.activeElement).toBe($('#chip'));
  });

  it('leaves a later click alone when there was nothing to hold', async () => {
    const $ = page('<button id="trigger">open</button>');
    const reopen = holdOpener();
    click($('#trigger'));
    reopen();
    await openAndClose();
    expect(document.activeElement).toBe($('#trigger'));
  });

  it('holds its opener weakly and lets go of it on close', () => {
    const $ = page('<button id="trigger">open</button><div id="root"><button id="inside">in</button></div>');
    let held!: ReturnType<typeof useFocusReturn>;
    open(defineComponent({
      setup() {
        held = useFocusReturn(() => document.getElementById('root'));
        return () => null;
      },
    }));
    const named = () => captureOpener($('#inside')).map((ref) => ref.deref());

    click($('#trigger'));
    held.remember();
    expect(captureOpener($('#inside')).every((ref) => ref instanceof WeakRef)).toBe(true);
    expect(named()).toContain($('#trigger'));
    held.restore();
    // The restore focused the trigger, and what has focus is always part of an opener.
    (document.activeElement as HTMLElement).blur();
    expect(named()).not.toContain($('#trigger'));
  });

  it('takes the trigger when a lazy surface is asked for, not when its chunk arrives', async () => {
    const $ = page('<button id="trigger">open</button>');
    let arrive!: () => void;
    const Lazy = defineAsyncSurface(() => new Promise<typeof Overlay>((resolve) => {
      arrive = () => resolve(Overlay);
    }));
    click($('#trigger'));
    const wrapper = open(defineComponent({ render: () => h(Lazy) }));
    await later();
    arrive();
    await flushPromises();
    await settled();
    expect(document.activeElement?.textContent).toBe('first');
    close(wrapper);
    expect(document.activeElement).toBe($('#trigger'));
  });

  /** Vue shares one pending loader between instances; the opener must not be shared with it. */
  it('drops the opener of a lazy surface closed before its chunk arrived', async () => {
    const $ = page('<button id="sidebar">sidebar</button><button id="row">row</button>');
    let arrive!: () => void;
    const Lazy = defineAsyncSurface(() => new Promise<typeof Overlay>((resolve) => {
      arrive = () => resolve(Overlay);
    }));
    const shown = ref(false);
    open(defineComponent({ setup: () => () => (shown.value ? h(Lazy) : null) }));

    click($('#sidebar'));
    shown.value = true;
    await later();
    shown.value = false;
    await later();
    $('#row').focus();
    keydown($('#row'), 'k', { metaKey: true });
    shown.value = true;
    await later();
    arrive();
    await flushPromises();
    await settled();
    shown.value = false;
    await settled();
    expect(document.activeElement).toBe($('#row'));
  });

  it('takes a new opener each time a mounted lazy surface is asked to open', async () => {
    const $ = page('<button id="first">a</button><button id="second">b</button>');
    let arrive!: () => void;
    const Lazy = defineAsyncSurface(() => new Promise<typeof Overlay>((resolve) => {
      arrive = () => resolve(Overlay);
    }));
    const shown = ref(false);
    open(defineComponent({ setup: () => () => h(Lazy, { open: shown.value }) }));

    click($('#first'));
    shown.value = true;
    await later();
    shown.value = false;
    await later();
    click($('#second'));
    shown.value = true;
    await later();
    arrive();
    await flushPromises();
    await settled();
    shown.value = false;
    await settled();
    expect(document.activeElement).toBe($('#second'));
  });

  describe('a close request while the chunk loads', () => {
    beforeEach(() => setActivePinia(createPinia()));

    function lazy(options?: Parameters<typeof defineAsyncSurface>[1]) {
      let arrive!: () => void;
      const Lazy = defineAsyncSurface(() => new Promise<typeof Overlay>((resolve) => {
        arrive = () => resolve(Overlay);
      }), options);
      return { Lazy, arrive: async () => { arrive(); await flushPromises(); await settled(); } };
    }

    it('cancels on Escape and leaves focus with the opener', async () => {
      const $ = page('<button id="trigger">open</button>');
      const { Lazy, arrive } = lazy();
      const shown = ref(false);
      const wrapper = open(defineComponent({
        setup: () => () => (shown.value ? h(Lazy, { onClose: () => { shown.value = false; } }) : null),
      }));
      click($('#trigger'));
      shown.value = true;
      await later();
      expect(useUiStore().modalOpen).toBe(true);
      keydown(document.body, 'Escape');
      await settled();
      await arrive();
      expect(shown.value).toBe(false);
      expect(wrapper.find('.first').exists()).toBe(false);
      expect(document.activeElement).toBe($('#trigger'));
      expect(useUiStore().modalOpen).toBe(false);
    });

    // `@close="open = false"` evaluates to `false`, which is not a refusal.
    it('returns focus past a template listener that evaluates to false', async () => {
      const $ = page('<button id="trigger">open</button>');
      const { Lazy, arrive } = lazy();
      const shown = ref(false);
      const wrapper = open(defineComponent({
        components: { Lazy },
        setup: () => ({ shown }),
        template: '<Lazy v-if="shown" @close="shown = false" />',
      }));
      click($('#trigger'));
      shown.value = true;
      await later();
      (document.activeElement as HTMLElement).blur();
      keydown(document.body, 'Escape');
      await settled();
      expect(shown.value).toBe(false);
      expect(document.activeElement).toBe($('#trigger'));
      expect(useUiStore().modalOpen).toBe(false);
      await arrive();
      expect(wrapper.find('.first').exists()).toBe(false);
    });

    it('cancels each request of a surface that stays mounted, by Back too', async () => {
      page('');
      const { Lazy, arrive } = lazy();
      const shown = ref(false);
      const wrapper = open(defineComponent({
        setup: () => () => h(Lazy, { open: shown.value, onDismiss: () => { shown.value = false; } }),
      }));
      for (let attempt = 0; attempt < 2; attempt += 1) {
        shown.value = true;
        await settled();
        expect(useUiStore().dismissTopmostOverlay()).toBe(true);
        await settled();
        expect(shown.value).toBe(false);
        expect(useUiStore().modalOpen).toBe(false);
      }
      await arrive();
      expect(wrapper.find('.first').exists()).toBe(false);
    });

    it('adds no second level for a surface the store already counts, and still cancels it', async () => {
      const $ = page('<button id="trigger">open</button>');
      const ui = useUiStore();
      const { Lazy } = lazy({ dismiss: () => ui.closeOmni(), counted: false });
      open(defineComponent({ setup: () => () => (ui.omniOpen ? h(Lazy) : null) }));
      click($('#trigger'));
      ui.omniOpen = true;
      await later();
      expect(ui.overlayDepth).toBe(1);
      keydown(document.body, 'Escape');
      await settled();
      expect(ui.omniOpen).toBe(false);
      expect(ui.overlayDepth).toBe(0);
      expect(document.activeElement).toBe($('#trigger'));
    });

    it('withdraws a pending menu on a press elsewhere or a navigation, leaving focus there', async () => {
      const $ = page('<button id="trigger">open</button><button id="other">other</button>');
      const router = createRouter({
        history: createMemoryHistory(),
        routes: ['inbox', 'outbox'].map((name) => ({ path: `/${name}`, name, component: Overlay })),
      });
      await router.push('/inbox');
      const { Lazy, arrive } = lazy({ transient: true });
      const shown = ref(false);
      const wrapper = open(defineComponent({
        setup: () => () => (shown.value ? h(Lazy, { onClose: () => { shown.value = false; } }) : null),
      }), { global: { plugins: [router] } });
      const moves = [
        () => { $('#other').dispatchEvent(new Event('pointerdown', { bubbles: true })); $('#other').focus(); },
        async () => { $('#other').focus(); await router.push('/outbox'); },
      ];
      for (const move of moves) {
        click($('#trigger'));
        shown.value = true;
        await later();
        await move();
        await settled();
        expect(shown.value).toBe(false);
        expect(useUiStore().modalOpen).toBe(false);
        expect(document.activeElement).toBe($('#other'));
      }
      await arrive();
      expect(wrapper.find('.first').exists()).toBe(false);
    });

    // A request that must survive, like a composer holding the only copy of its text.
    it('gives up its place when the chunk fails, and loads on retry with the request kept', async () => {
      const $ = page('<button id="trigger">open</button>');
      vi.spyOn(console, 'warn').mockImplementation(() => {});
      vi.spyOn(console, 'error').mockImplementation(() => {});
      let fails = 2;
      const error = new Error('chunk');
      const Lazy = defineAsyncSurface(() => (fails-- > 0
        ? Promise.reject(error)
        : Promise.resolve(Overlay)), { dismiss: () => false });
      const shown = ref(false);
      const wrapper = open(defineComponent({ setup: () => () => (shown.value ? h(Lazy) : null) }));
      const toast = useToast();
      toast.clear();

      click($('#trigger'));
      shown.value = true;
      for (let round = 0; round < 2; round += 1) {
        await vi.dynamicImportSettled();
        await settled();
        expect(useUiStore().modalOpen).toBe(false);
        expect(useUiStore().dismissTopmostOverlay()).toBe(false);
        expect(toast.state.toasts.map((entry) => entry.action?.label)).toEqual(['Try again']);
        await toast.runActions([toast.state.toasts[0]!.id], [toast.state.toasts[0]!.action!]);
      }
      await flushPromises();
      await settled();
      // The global reporter must not add a second notice.
      expect(announcedErrors.has(error)).toBe(true);
      expect(shown.value).toBe(true);
      expect(wrapper.find('.first').exists()).toBe(true);
      expect(toast.state.toasts).toEqual([]);
      vi.restoreAllMocks();
    });

    it('drops the retry offer with the request, and a new request loads again', async () => {
      page('');
      vi.spyOn(console, 'warn').mockImplementation(() => {});
      vi.spyOn(console, 'error').mockImplementation(() => {});
      let fails = 1;
      const Lazy = defineAsyncSurface(() => (fails-- > 0
        ? Promise.reject(new Error('chunk'))
        : Promise.resolve(Overlay)), { request: 'data-request' });
      const request = ref(1);
      const wrapper = open(defineComponent({
        setup: () => () => h(Lazy, { 'data-request': request.value, onClose: () => {} }),
      }));
      const toast = useToast();
      toast.clear();
      await vi.dynamicImportSettled();
      expect(toast.state.toasts).toHaveLength(1);

      request.value = 2;
      await flushPromises();
      await settled();
      expect(toast.state.toasts).toEqual([]);
      expect(wrapper.find('.first').exists()).toBe(true);
      vi.restoreAllMocks();
    });

    it('keeps a request that refuses, and gives up its place once the surface is there', async () => {
      page('');
      let asked = 0;
      const { Lazy, arrive } = lazy({ dismiss: () => { asked += 1; return false; } });
      const wrapper = open(defineComponent({ render: () => h(Lazy) }));
      keydown(document.body, 'Escape');
      keydown(document.body, 'Escape');
      expect(asked).toBe(2);
      await arrive();
      expect(wrapper.find('.first').exists()).toBe(true);
      expect(useUiStore().modalOpen).toBe(false);
    });
  });

  it('skips a surface that is closed but still in the page', async () => {
    const $ = page('<button id="more">more</button><div id="parent"><button id="sub">sub</button></div><div id="child"></div>');
    const surface = (id: string) => {
      let held!: ReturnType<typeof useFocusReturn>;
      open(defineComponent({
        setup() {
          held = useFocusReturn(() => document.getElementById(id));
          return () => null;
        },
      }));
      return held;
    };
    const parent = surface('parent');
    const child = surface('child');
    click($('#more'));
    parent.remember();
    click($('#sub'));
    child.remember();
    (document.activeElement as HTMLElement | null)?.blur();

    parent.restore();
    child.restore();
    expect(document.activeElement).toBe($('#more'));
  });

  it('keeps the ancestor the user moved to after focus had entered', async () => {
    const $ = page('<div tabindex="-1" id="cell"><button id="chip">open</button></div>');
    click($('#chip'));
    const host = document.body.appendChild(document.createElement('div'));
    const wrapper = mount(Overlay, { attachTo: host });
    mounted.push(wrapper);
    await settled();
    expect(document.activeElement?.textContent).toBe('first');
    $('#cell').focus();
    close(wrapper);
    expect(document.activeElement).toBe($('#cell'));
  });

  it('hands focus to the page when a choice navigates, not back to the opener', async () => {
    const $ = page('<button id="trigger">open</button><main></main>');
    click($('#trigger'));
    const wrapper = open();
    await settled();
    goToDestination();
    close(wrapper);
    expect(document.activeElement).toBe($('main'));
    $('#trigger').focus();
    expect($('main').hasAttribute('tabindex')).toBe(false);
  });

  it.each([
    ['takes over from <body>', '', true],
    ['takes over from its leaving sheet', 'sheet-fade-leave-active', true],
    ['leaves a sheet entered since', 'sheet-fade-enter-active', false],
  ])('%s when a sheet misses its hand-back', async (_, state, takes) => {
    const $ = page(`<button id="chip">chip</button><div class="sheet-root ${state}"><button id="in">in</button></div>`);
    if (state) $('#in').focus();
    settleFocus(() => $('#chip'));
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    expect(document.activeElement).toBe($(takes ? '#chip' : '#in'));
  });

  it.each([
    ['clicked', (item: Element) => click(item)],
    ['chosen with Enter', (item: Element) => { keydown(item, 'Enter'); activate(item); }],
  ])('returns to the menu button when the %s item is gone', async (_, act) => {
    const $ = page('<button id="more">more</button>');
    click($('#more'));
    const menu = open(Menu);
    await later();
    act($('.item'));
    const dialog = open();
    close(menu);
    await settled();
    close(dialog);
    expect(document.activeElement).toBe($('#more'));
  });

  it('keeps focus in the parent dialog and never hands a closed child the next one', async () => {
    const $ = page('<button id="open">settings</button>');
    const showEdit = ref(true);
    const Parent = defineComponent({
      setup() {
        const panel = ref<HTMLElement | null>(null);
        useFocusTrap(panel, { restingFocus: 'container' });
        return () => h('div', { ref: panel, role: 'dialog', tabindex: -1, id: 'parent' }, [
          h('button', { id: 'add' }, 'add'),
          showEdit.value ? h('button', { id: 'edit' }, 'edit') : null,
        ]);
      },
    });
    const Child = defineComponent({
      setup() {
        const panel = ref<HTMLElement | null>(null);
        useFocusTrap(panel, { restingFocus: 'container' });
        return () => h('div', { ref: panel, role: 'dialog', tabindex: -1 }, [h('button', { id: 'ok' }, 'ok')]);
      },
    });
    click($('#open'));
    const parent = open(Parent);
    await later();

    click($('#add'));
    const first = open(Child);
    await later();
    click($('#ok'));
    close(first);
    await later();

    click($('#edit'));
    const sibling = open(Child);
    showEdit.value = false;
    await settled();
    close(sibling);
    expect(document.activeElement).toBe($('#parent'));

    close(parent);
    expect(document.activeElement).toBe($('#open'));
  });

  it('returns to the summary of a disclosure that closed behind the trigger', async () => {
    const $ = page('<details open><summary>more</summary><button id="trigger">signature</button></details>');
    click($('#trigger'));
    $('details').removeAttribute('open');
    await openAndClose();
    expect(document.activeElement).toBe($('summary'));
  });

  it('leaves focus alone when the trigger is gone and had no owner', async () => {
    const $ = page('<button id="trigger">open</button>');
    click($('#trigger'));
    await openAndClose(() => $('#trigger').remove());
    expect(document.activeElement).toBe(document.body);
  });

  it('does not take focus from something that claimed it on the way out', async () => {
    const $ = page('<button id="trigger">open</button><textarea></textarea>');
    click($('#trigger'));
    await openAndClose(() => $('textarea').focus());
    expect(document.activeElement).toBe($('textarea'));
  });
});
