// @vitest-environment jsdom

import { flushPromises, mount } from '@vue/test-utils';
import { createPinia } from 'pinia';
import { afterEach, expect, it, vi } from 'vitest';
import { defineComponent, h, ref } from 'vue';
import ToastStack from './ToastStack.vue';
import { useToast } from '@/composables/useToast';
import { useToastClearance } from '@/composables/useToastClearance';

const chunk = vi.hoisted(() => {
  let arrive = () => {};
  const arrived = new Promise<void>((resolve) => { arrive = resolve; });
  return { arrive, arrived };
});
vi.mock('@/composables/toastPlacement', async (importOriginal) => {
  await chunk.arrived;
  return importOriginal();
});

function box(left: number, top: number, width: number, height: number): DOMRect {
  const value = { left, top, width, height, x: left, y: top, right: left + width, bottom: top + height };
  return { ...value, toJSON: () => value } as DOMRect;
}

const Card = defineComponent({
  setup() {
    const el = ref<HTMLElement | null>(null);
    useToastClearance(el);
    return () => h('article', { ref: el, class: 'card' });
  },
});

afterEach(() => {
  useToast().clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it('stays off a card when several measurements waited for the placement chunk', async () => {
  vi.stubGlobal('matchMedia', vi.fn(() => ({
    matches: false,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  })));
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
    queueMicrotask(() => callback(0));
    return 1;
  });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
    if (this.classList.contains('card')) return box(300, 640, 600, 60);
    // Where the stack is drawn, which trails the lift by a render.
    const lift = Number.parseFloat(this.style.getPropertyValue('--toast-clearance')) || 0;
    if (this.classList.contains('stack')) return box(500, 610 - lift, 376, 66);
    return box(0, 0, 0, 0);
  });
  const wrapper = mount(defineComponent({ render: () => [h(Card), h(ToastStack)] }), {
    global: { plugins: [createPinia()] },
    attachTo: document.body,
  });

  useToast().error('Senden fehlgeschlagen');
  await flushPromises();
  window.dispatchEvent(new Event('resize'));
  await flushPromises();
  chunk.arrive();

  const stack = wrapper.get('.stack').element as HTMLElement;
  await vi.dynamicImportSettled();
  await flushPromises();
  // Stack bottom 676, card top 640: 36px plus the 8px gap.
  expect(stack.style.getPropertyValue('--toast-clearance')).toBe('44px');
  wrapper.unmount();
});
