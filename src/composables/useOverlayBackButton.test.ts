// @vitest-environment jsdom
import { defineComponent, h, nextTick, ref } from 'vue';
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useUiStore } from '@/stores/ui';
import { useOverlayBackButton } from './useOverlayBackButton';

const wait = () => new Promise((resolve) => setTimeout(resolve, 5));
let wrapper: ReturnType<typeof mount> | null = null;

/** A history that behaves like the browser's: entries, a cursor and popstate. */
function fakeHistory() {
  const entries: unknown[] = [null];
  let at = 0;
  function go(delta: number) {
    if (!(at + delta in entries)) return;
    at += delta;
    window.dispatchEvent(new PopStateEvent('popstate', { state: entries[at] }));
  }
  const history = {
    get state() { return entries[at]; },
    get length() { return entries.length; },
    pushState(state: unknown) { entries.splice(at + 1, entries.length, state); at += 1; },
    replaceState(state: unknown) { entries[at] = state; },
    back() { go(-1); },
    forward() { go(1); },
  };
  vi.spyOn(window, 'history', 'get').mockReturnValue(history as unknown as History);
  return { history, position: () => at };
}

async function setup() {
  const pinia = createPinia();
  setActivePinia(pinia);
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [{ path: '/', component: {} }, { path: '/thread', component: {} }],
  });
  wrapper = mount(defineComponent({
    setup() { useOverlayBackButton(); return () => h('div'); },
  }), { global: { plugins: [pinia, router] } });
  await router.push('/');
  await wait();
  const ui = useUiStore();
  const surface = () => {
    const open = ref(false);
    ui.registerOverlay({ isOpen: () => open.value, dismiss: () => { open.value = false; } });
    return open;
  };
  /** A route change the way the web history records one: a new entry that owns nothing. */
  const navigate = async (path: string) => {
    const position = ((window.history.state as { position?: number } | null)?.position ?? 0) + 1;
    window.history.pushState({ route: path, position }, '');
    await router.push(path);
    await wait();
  };
  return { ui, surface, navigate };
}

describe('useOverlayBackButton', () => {
  let fake: ReturnType<typeof fakeHistory>;
  beforeEach(() => { fake = fakeHistory(); });
  afterEach(() => { wrapper?.unmount(); wrapper = null; vi.restoreAllMocks(); });

  it('closes a sheet opened after a navigation that buried an earlier, closed one', async () => {
    const { surface, navigate } = await setup();
    const first = surface();
    const second = surface();

    first.value = true;
    await nextTick();
    first.value = false;
    await nextTick();
    await navigate('/thread');
    const reader = fake.position();

    second.value = true;
    await nextTick();
    window.history.back();

    expect(second.value).toBe(false);
    // Only the sheet's own entry was spent; the conversation stays on screen.
    expect(fake.position()).toBe(reader);
  });

  it('passes the press on when the entry it leaves was already closed by hand', async () => {
    const { surface, navigate } = await setup();
    await navigate('/thread');
    const sheet = surface();
    sheet.value = true;
    await nextTick();
    sheet.value = false;
    await nextTick();

    window.history.back();

    expect(fake.position()).toBe(0);
  });

  it('does not bounce a Forward that lands on a shallower entry', async () => {
    const { surface, navigate } = await setup();
    const sheet = surface();
    sheet.value = true;
    await nextTick();
    sheet.value = false;
    await nextTick();
    await navigate('/thread');
    const reader = fake.position();

    window.history.back();
    window.history.forward();

    expect(fake.position()).toBe(reader);
  });

  it('keeps a surface that stays open on the back stack', async () => {
    const { ui } = await setup();
    let steps = 2;
    const open = ref(true);
    ui.registerOverlay({
      isOpen: () => open.value,
      dismiss: () => { steps -= 1; if (steps === 0) open.value = false; },
    });
    await nextTick();

    window.history.back();
    await wait();
    expect(open.value).toBe(true);
    expect(fake.position()).toBe(1);

    window.history.back();
    expect(open.value).toBe(false);
  });

  it('puts a surface that outlives a navigation back on top of the new entry', async () => {
    const { surface, navigate } = await setup();
    const composer = surface();
    composer.value = true;
    await nextTick();

    await navigate('/thread');
    const route = fake.position() - 1;
    window.history.back();

    expect(composer.value).toBe(false);
    expect(fake.position()).toBe(route);
  });
});
