// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useUiStore } from '@/stores/ui';
import { useReminderPickerStore } from '@/stores/reminderPicker';

const harness = vi.hoisted(() => ({ snoozeAt: vi.fn() }));
vi.mock('@/composables/useThreadActions', () => ({ useThreadActions: () => ({ snoozeAt: harness.snoozeAt }) }));

import ReminderPopover from './ReminderPopover.vue';

const anchor = { left: 40, top: 60, right: 40, bottom: 60 };

async function open(threadIds = ['t1']) {
  useUiStore().openReminderPicker(threadIds, { anchor });
  const wrapper = mount(ReminderPopover, { props: { open: true }, attachTo: document.body });
  await flushPromises();
  return wrapper;
}

const field = () => document.body.querySelector<HTMLInputElement>('.reminder-picker__input')!;
const rowLabels = () => Array.from(document.body.querySelectorAll('.menu-item__label')).map((row) => row.textContent?.trim());

function press(key: string) {
  field().dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
}

async function type(value: string) {
  field().value = value;
  field().dispatchEvent(new Event('input', { bubbles: true }));
  await flushPromises();
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date(2026, 11, 7, 10, 0));
  window.localStorage.clear();
  setActivePinia(createPinia());
  harness.snoozeAt.mockReset();
});

afterEach(() => {
  vi.useRealTimers();
  document.body.innerHTML = '';
});

describe('the reminder picker', () => {
  it('opens at the anchor with the presets and snoozes with the first on Enter', async () => {
    const wrapper = await open();

    expect(rowLabels()).toEqual(['In an hour', 'This afternoon', 'Tomorrow morning', 'Next week', 'Next month']);
    expect(document.activeElement).toBe(field());
    press('Enter');
    await flushPromises();

    expect(harness.snoozeAt).toHaveBeenCalledWith(['t1'], new Date(2026, 11, 7, 11, 0).toISOString());
    expect(useUiStore().reminderPicker).toBeNull();
    wrapper.unmount();
  });

  it('moves the highlight with the arrows', async () => {
    const wrapper = await open();
    press('ArrowDown');
    press('ArrowDown');
    press('Enter');
    await flushPromises();

    expect(harness.snoozeAt).toHaveBeenCalledWith(['t1'], new Date(2026, 11, 8, 8, 0).toISOString());
    wrapper.unmount();
  });

  it('offers a typed time again at the top for the next mail', async () => {
    const wrapper = await open(['t1']);
    await type('freitag 15:00');
    expect(rowLabels()).toEqual(['freitag 15:00']);
    press('Enter');
    await flushPromises();
    const friday = new Date(2026, 11, 11, 15, 0).toISOString();
    expect(harness.snoozeAt).toHaveBeenLastCalledWith(['t1'], friday);

    vi.setSystemTime(new Date(2026, 11, 7, 10, 20));
    useUiStore().openReminderPicker(['t2'], { anchor });
    await flushPromises();
    expect(rowLabels()[0]).toBe('Again: freitag 15:00');
    press('Enter');
    await flushPromises();
    expect(harness.snoozeAt).toHaveBeenLastCalledWith(['t2'], friday);
    wrapper.unmount();
  });

  it('drops the typed time once its period is over', async () => {
    useReminderPickerStore().setRetention('m15');
    const wrapper = await open();
    await type('in 2h');
    press('Enter');
    await flushPromises();

    vi.setSystemTime(new Date(2026, 11, 7, 10, 16));
    useUiStore().openReminderPicker(['t2'], { anchor });
    await flushPromises();
    expect(rowLabels()[0]).toBe('In an hour');
    wrapper.unmount();
  });

  it('says so when the input is not a date and does nothing on Enter', async () => {
    const wrapper = await open();
    await type('irgendwann');
    expect(rowLabels()).toEqual([]);
    expect(document.body.querySelector('[role="status"]')?.textContent).toBeTruthy();
    press('Enter');
    await flushPromises();

    expect(harness.snoozeAt).not.toHaveBeenCalled();
    expect(useUiStore().reminderPicker).not.toBeNull();
    wrapper.unmount();
  });
});
