// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { computed, ref } from 'vue';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useUiStore } from '@/stores/ui';
import { useReminderPickerStore } from '@/stores/reminderPicker';

const harness = vi.hoisted(() => ({ snoozeAt: vi.fn() }));

vi.mock('vue-router', () => ({ useRouter: () => ({ push: vi.fn() }) }));
vi.mock('@/stores/threads', () => ({ useThreadsStore: () => ({ find: () => undefined, activeThreadId: null }) }));
vi.mock('@/stores/accounts', () => ({ useAccountsStore: () => ({ accounts: [] }) }));
vi.mock('@/stores/contacts', () => ({ useContactsStore: () => ({ contacts: [] }) }));
vi.mock('@/stores/listSearch', () => ({ useListSearchStore: () => ({ open: vi.fn() }) }));
vi.mock('@/composables/useThreadActions', () => ({ useThreadActions: () => ({ snoozeAt: harness.snoozeAt }) }));
vi.mock('@/composables/useCommands', () => ({ useCommands: () => ({ commands: computed(() => []) }) }));
vi.mock('@/composables/useSearch', () => ({
  useSearch: () => ({
    query: ref(''),
    results: ref([]),
    loading: ref(false),
    showLoading: ref(false),
    errorText: ref(''),
    warnings: ref([]),
    hasQuery: ref(false),
  }),
}));

import OmniSearch from './OmniSearch.vue';

async function open(start: string, setup: (ui: ReturnType<typeof useUiStore>) => void) {
  vi.setSystemTime(new Date(start));
  const wrapper = mount(OmniSearch, { attachTo: document.body });
  setup(useUiStore());
  await flushPromises();
  return wrapper;
}

const input = () => document.body.querySelector<HTMLInputElement>('input[type="search"]')!;

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  localStorage.clear();
  setActivePinia(createPinia());
  harness.snoozeAt.mockReset();
});

afterEach(() => {
  vi.useRealTimers();
  document.body.innerHTML = '';
});

describe('the palette reminder step', () => {
  it('submits the highlighted preset on Enter', async () => {
    const wrapper = await open('2026-12-07T10:00:00', (ui) => ui.openReminder(['t1']));

    input().dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    await flushPromises();

    expect(harness.snoozeAt).toHaveBeenCalledTimes(1);
    expect(harness.snoozeAt.mock.calls[0]![0]).toEqual(['t1']);
    expect(useUiStore().omniOpen).toBe(false);
    wrapper.unmount();
  });

  it('refuses a preset that lapsed while the palette was open and stays open', async () => {
    const onChoose = vi.fn();
    // The configured presets, not the built-in ones: only the one that lapses.
    useReminderPickerStore().setPresets([{ label: 'This afternoon', when: 'today 14:00' }]);
    const wrapper = await open('2026-12-07T13:59:00', (ui) => ui.openReminder([], { title: 'Follow up', onChoose }));
    expect(document.body.textContent).toContain('This afternoon');

    vi.setSystemTime(new Date('2026-12-07T14:00:30'));
    input().dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    await flushPromises();

    expect(onChoose).not.toHaveBeenCalled();
    expect(harness.snoozeAt).not.toHaveBeenCalled();
    expect(useUiStore().omniOpen).toBe(true);
    // The rebuilt list no longer offers it.
    expect(document.body.textContent).not.toContain('This afternoon');
    wrapper.unmount();
  });

  it('closes on Escape when a row opened it, without showing the command list', async () => {
    const onChoose = vi.fn();
    const wrapper = await open('2026-12-07T10:00:00', (ui) => ui.openReminder([], { title: 'Follow up', onChoose }));

    expect(useUiStore().dismissTopmostOverlay()).toBe(true);

    expect(useUiStore().omniOpen).toBe(false);
    expect(useUiStore().omniMode).toBe('default');
    wrapper.unmount();
  });

  it('goes back to the command list on Escape when the palette opened it', async () => {
    const wrapper = await open('2026-12-07T10:00:00', (ui) => { ui.openOmni(); ui.openReminder(['t1']); });

    expect(useUiStore().dismissTopmostOverlay()).toBe(true);
    expect(useUiStore().omniOpen).toBe(true);
    expect(useUiStore().omniMode).toBe('default');
    wrapper.unmount();
  });
});
