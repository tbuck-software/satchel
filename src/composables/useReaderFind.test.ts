// @vitest-environment jsdom
import { defineComponent, h, nextTick, ref } from 'vue';
import { mount } from '@vue/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { useReaderFind, type FindSource } from './useReaderFind';

let wrapper: ReturnType<typeof mount> | null = null;
afterEach(() => { wrapper?.unmount(); wrapper = null; document.body.innerHTML = ''; });

function mountFind(source?: FindSource, bodies: Record<string, string> = {}) {
  const root = ref<HTMLElement | null>(null);
  let api!: ReturnType<typeof useReaderFind>;
  const shown = ref<Record<string, string>>(bodies);
  const Host = defineComponent({
    setup() {
      api = useReaderFind(root, source);
      return () => h('div', { ref: root }, Object.entries(shown.value).map(([id, text]) =>
        h('article', { 'data-thread-message-id': id }, [h('div', { 'data-reader-body': '' }, text)])));
    },
  });
  wrapper = mount(Host, { attachTo: document.body });
  return { api, shown };
}

const settle = () => vi.waitFor(() => nextTick());

describe('useReaderFind', () => {
  it('counts matches in folded messages that are not on the page', async () => {
    const source: FindSource = {
      messages: async () => [
        { id: 'old', text: 'invoice and invoice' },
        { id: 'new', text: 'the invoice' },
      ],
      reveal: vi.fn(async () => {}),
    };
    const { api } = mountFind(source, { new: 'the invoice' });
    api.query.value = 'invoice';
    api.open();
    await vi.waitFor(() => expect(api.count.value).toBe(3));
  });

  it('unfolds the message holding the match it steps to, once', async () => {
    const shown = { current: undefined as unknown as ReturnType<typeof mountFind>['shown'] };
    const reveal = vi.fn(async (id: string) => {
      shown.current.value = { ...shown.current.value, [id]: 'old invoice text' };
      await nextTick();
    });
    const source: FindSource = {
      messages: async () => [{ id: 'old', text: 'old invoice text' }, { id: 'new', text: 'the invoice' }],
      reveal,
    };
    const mounted = mountFind(source, { new: 'the invoice' });
    shown.current = mounted.shown;
    mounted.api.query.value = 'invoice';
    mounted.api.open();
    await vi.waitFor(() => expect(mounted.api.count.value).toBe(2));
    // The first match is in the folded message: opening the search reveals it.
    await vi.waitFor(() => expect(reveal).toHaveBeenCalledWith('old'));
    await settle();
    mounted.api.next();
    await settle();
    expect(reveal).toHaveBeenCalledTimes(1);
    mounted.api.close();
  });

  it('works on what is on the page when no source is given', async () => {
    const { api } = mountFind(undefined, { a: 'one one', b: 'one' });
    api.query.value = 'one';
    api.open();
    await vi.waitFor(() => expect(api.count.value).toBe(3));
    api.next();
    expect(api.index.value).toBe(1);
    api.close();
    expect(api.count.value).toBe(0);
  });
});
