// @vitest-environment jsdom
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import ArchivePreview from './ArchivePreview.vue';

const harness = vi.hoisted(() => ({ list: vi.fn(), read: vi.fn() }));
vi.mock('@/composables/useAttachmentActions', () => ({ useAttachmentActions: () => ({
  listArchive: harness.list, readArchiveEntry: harness.read,
}) }));

const entry = (index: number, name: string, extra: Record<string, unknown> = {}) => ({
  index, name, size: 10, is_dir: false, encrypted: false, executable: false, double_extension: false, ...extra,
});

let wrapper: VueWrapper | null = null;
beforeEach(() => {
  setActivePinia(createPinia());
  vi.clearAllMocks();
  harness.list.mockResolvedValue({
    entries: [entry(0, 'docs/', { is_dir: true }), entry(1, 'docs/a.txt'), entry(2, 'run.exe', { executable: true }), entry(3, 'big.txt', { size: 99 })],
    total_entries: 6,
    preview_limit_bytes: 50,
  });
});
afterEach(() => { wrapper?.unmount(); wrapper = null; });

const rows = () => wrapper!.findAll('li button');

it('lists files, not folders, and opens only what it can show', async () => {
  wrapper = mount(ArchivePreview, { props: { attachmentId: 'zip' } });
  await flushPromises();
  expect(rows().map((row) => row.text())).toEqual([
    expect.stringContaining('docs/a.txt'), expect.stringContaining('run.exe'), expect.stringContaining('big.txt'),
  ]);
  expect(rows().map((row) => row.attributes('disabled') !== undefined)).toEqual([false, true, true]);
  expect(wrapper.text()).toContain('2 more entries');
});

it('shows the opened file and ignores an answer that arrives after going back', async () => {
  let release!: (bytes: Uint8Array) => void;
  harness.read.mockReturnValueOnce(new Promise((done) => { release = done; }))
    .mockResolvedValueOnce(new TextEncoder().encode('hello'));
  wrapper = mount(ArchivePreview, { props: { attachmentId: 'zip' } });
  await flushPromises();
  await rows()[0]!.trigger('click');
  await wrapper.find('.archive__bar button').trigger('click');
  release(new TextEncoder().encode('late'));
  await flushPromises();
  expect(wrapper.find('pre').exists()).toBe(false);
  await rows()[0]!.trigger('click');
  await flushPromises();
  expect(wrapper.find('pre').text()).toBe('hello');
  expect(harness.read).toHaveBeenLastCalledWith('zip', 1);
});
