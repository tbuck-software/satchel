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
    const holder: { shown: ReturnType<typeof mountFind>['shown'] | null } = { shown: null };
    const source: FindSource = {
      messages: async () => [
        { id: 'old', text: 'invoice and invoice' },
        { id: 'new', text: 'the invoice' },
      ],
      // Unfolding it puts the text on the page, as the real reader does.
      reveal: async (id) => {
        holder.shown!.value = { ...holder.shown!.value, [id]: 'invoice and invoice' };
        await nextTick();
      },
    };
    const mounted = mountFind(source, { new: 'the invoice' });
    holder.shown = mounted.shown;
    mounted.api.query.value = 'invoice';
    mounted.api.open();
    await vi.waitFor(() => expect(mounted.api.count.value).toBe(3));
    mounted.api.close();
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

  it('drops matches that only the source held once the message is open', async () => {
    // The source counts two, the page shows one: the other sits under a hidden rule.
    const shown: { current: ReturnType<typeof mountFind>['shown'] | null } = { current: null };
    const source: FindSource = {
      messages: async () => [{ id: 'm', text: 'invoice invoice' }],
      reveal: async (id) => {
        shown.current!.value = { ...shown.current!.value, [id]: 'invoice' };
        await nextTick();
      },
    };
    const mounted = mountFind(source, {});
    shown.current = mounted.shown;
    mounted.api.query.value = 'invoice';
    mounted.api.open();
    await vi.waitFor(() => expect(mounted.api.count.value).toBe(1));
    mounted.api.close();
  });

  it('loads the messages once at a time and reads again afterwards when asked meanwhile', async () => {
    let calls = 0;
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const source: FindSource = {
      messages: async () => { calls++; if (calls === 1) await gate; return [{ id: 'a', text: 'one' }]; },
      reveal: async () => {},
    };
    const { api } = mountFind(source, { a: 'one' });
    api.query.value = 'one';
    api.open();
    api.refreshSource();
    api.refreshSource();
    expect(calls).toBe(1);
    release();
    await vi.waitFor(() => expect(calls).toBe(2));
    await vi.waitFor(() => expect(api.count.value).toBe(1));
    api.close();
  });

  it('stops once at an attachment whose name or text matches, and names it', async () => {
    const read = vi.fn(async () => 'the invoice, again the invoice');
    const source: FindSource = {
      messages: async () => [{
        id: 'm',
        text: 'see invoice',
        attachments: [
          { id: 'f1', name: 'invoice.pdf' },
          { id: 'f2', name: 'notes.txt', read },
          { id: 'f3', name: 'photo.png' },
        ],
      }],
      reveal: async () => {},
    };
    const { api } = mountFind(source, { m: 'see invoice' });
    api.query.value = 'invoice';
    api.open();
    await vi.waitFor(() => expect(api.count.value).toBe(3));
    expect(api.attachmentName.value).toBeNull();
    api.next();
    expect(api.attachmentName.value).toBe('invoice.pdf');
    api.next();
    expect(api.attachmentName.value).toBe('notes.txt');
    api.next();
    expect(api.attachmentName.value).toBeNull();
    // Another query reuses the text read for this session.
    api.query.value = 'again';
    await vi.waitFor(() => expect(api.count.value).toBe(1));
    expect(read).toHaveBeenCalledTimes(1);
    api.close();
    expect(api.attachmentName.value).toBeNull();
  });

  it('keeps searching the name when a file cannot be read', async () => {
    const source: FindSource = {
      messages: async () => [{
        id: 'm',
        text: '',
        attachments: [{ id: 'f', name: 'log.txt', read: async () => { throw new Error('offline'); } }],
      }],
      reveal: async () => {},
    };
    const { api } = mountFind(source, { m: '' });
    api.query.value = 'log';
    api.open();
    await vi.waitFor(() => expect(api.count.value).toBe(1));
    expect(api.attachmentName.value).toBe('log.txt');
    api.close();
  });

  it('reads files once the query rests, and once per conversation', async () => {
    const read = vi.fn(async () => 'needle in a file');
    const source: FindSource = {
      messages: async () => [{ id: 'm', text: '', attachments: [{ id: 'f', name: 'log.txt', read }] }],
      reveal: async () => {},
    };
    const { api } = mountFind(source, { m: '' });
    api.open();
    vi.useFakeTimers();
    try {
      for (const typed of ['n', 'ne', 'nee']) {
        api.query.value = typed;
        await vi.advanceTimersByTimeAsync(200);
      }
      expect(read).not.toHaveBeenCalled();
      await vi.advanceTimersByTimeAsync(600);
      expect(api.count.value).toBe(1);

      api.close();
      api.open();
      api.query.value = 'needle';
      await vi.advanceTimersByTimeAsync(600);
      expect(api.count.value).toBe(1);
      expect(read).toHaveBeenCalledTimes(1);

      api.close();
      api.forgetFiles();
      api.open();
      await vi.advanceTimersByTimeAsync(600);
      expect(read).toHaveBeenCalledTimes(2);
      api.close();
    } finally {
      vi.useRealTimers();
    }
  });

  it('downloads large files only on request and finds a match far into one', async () => {
    // Without the user's say-so the backend withholds both.
    const far = vi.fn(async (download: boolean) => (download ? `${'x'.repeat(1_500_000)} needle` : null));
    const gone = vi.fn(async (download: boolean) => {
      if (download) throw new Error('offline');
      return null;
    });
    const source: FindSource = {
      messages: async () => [{
        id: 'm',
        text: '',
        attachments: [{ id: 'far', name: 'big.log', read: far }, { id: 'gone', name: 'other.log', read: gone }],
      }],
      reveal: async () => {},
    };
    const { api } = mountFind(source, { m: '' });
    api.open();
    api.query.value = 'needle';
    await vi.waitFor(() => expect(api.largerWaiting.value).toBe(2));
    api.query.value = 'needl';
    await new Promise((resolve) => setTimeout(resolve, 600));
    expect(far.mock.calls).toEqual([[false]]);
    expect(api.count.value).toBe(0);

    api.searchLarger();
    await vi.waitFor(() => expect(api.count.value).toBe(1));
    expect(api.attachmentName.value).toBe('big.log');
    // The one that failed is offered again.
    await vi.waitFor(() => expect(api.largerPending.value).toBe(0));
    expect(api.largerWaiting.value).toBe(1);
    api.close();
  });

  it('reads a file again when its message moves to another server generation', async () => {
    let generation = 7;
    const source: FindSource = {
      messages: async () => {
        const mine = generation;
        return [{
          id: 'm',
          text: '',
          attachments: [{
            id: 'f', name: 'log.txt', generation: mine,
            read: async () => (mine === 7 ? 'old needle' : 'replaced'),
          }],
        }];
      },
      reveal: async () => {},
    };
    const { api } = mountFind(source, { m: '' });
    api.open();
    api.query.value = 'needle';
    await vi.waitFor(() => expect(api.count.value).toBe(1));

    // Same message and part id, new UIDVALIDITY.
    generation = 8;
    api.refreshSource();
    await vi.waitFor(() => expect(api.count.value).toBe(0));
    api.close();
  });
});
