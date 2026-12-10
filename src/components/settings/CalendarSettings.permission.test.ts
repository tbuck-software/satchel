// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import * as backend from '@/services/backend/reminders';
import CalendarSettings from './CalendarSettings.vue';

/** Set to answer the status command as an older shell did. */
const shell = vi.hoisted(() => ({ bareStatus: null as string | null }));
vi.mock('@/services/backend', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/services/backend')>();
  return {
    ...actual,
    invoke: (command: string, args?: Record<string, unknown>) =>
      command === 'notification_permission_status' && shell.bareStatus !== null
        ? Promise.resolve(shell.bareStatus)
        : actual.invoke(command, args),
  };
});

enableAutoUnmount(afterEach);
beforeEach(() => setActivePinia(createPinia()));
afterEach(() => {
  shell.bareStatus = null;
  vi.restoreAllMocks();
});

const open = async (state: backend.NotificationPermission, exactAlarms = true) => {
  const read = vi.spyOn(backend, 'backendReminderStatus').mockResolvedValue({ state, exactAlarms });
  const view = mount(CalendarSettings, {
    global: { stubs: { GoogleConnections: true, AvailabilitySettings: true } },
  });
  await flushPromises();
  return { view, read };
};

describe('refused notifications in calendar settings', () => {
  it('keeps a hint with a way to the system settings, and rechecks on return', async () => {
    const settings = vi.spyOn(backend, 'backendOpenNotificationSettings').mockResolvedValue();
    const { view, read } = await open('denied');
    const hint = view.get('[data-testid="notifications-off"]');
    await hint.get('button').trigger('click');
    await flushPromises();
    expect(settings).toHaveBeenCalledOnce();

    read.mockResolvedValue({ state: 'granted', exactAlarms: true });
    window.dispatchEvent(new Event('focus'));
    await flushPromises();
    expect(view.find('[data-testid="notifications-off"]').exists()).toBe(false);
  });

  for (const state of ['granted', 'unknown'] as const) {
    it(`shows no hint when the permission is ${state}`, async () => {
      const { view } = await open(state);
      expect(view.find('[data-testid="notifications-off"]').exists()).toBe(false);
    });
  }
});

describe('inexact alarms in calendar settings', () => {
  const hint = '[data-testid="exact-alarms-off"]';

  it('offers the system page, and drops the hint once exact alarms are allowed', async () => {
    const settings = vi.spyOn(backend, 'backendOpenExactAlarmSettings').mockResolvedValue();
    const { view, read } = await open('granted', false);
    await view.get(hint).get('button').trigger('click');
    await flushPromises();
    expect(settings).toHaveBeenCalledOnce();

    read.mockResolvedValue({ state: 'granted', exactAlarms: true });
    window.dispatchEvent(new Event('focus'));
    await flushPromises();
    expect(view.find(hint).exists()).toBe(false);
  });

  it('says so when the system page does not open', async () => {
    vi.spyOn(backend, 'backendOpenExactAlarmSettings')
      .mockRejectedValue(new Error('backend.errors.exactAlarmSettingsUnavailable'));
    const { view } = await open('granted', false);
    await view.get(hint).get('button').trigger('click');
    await flushPromises();
    expect(view.get(hint).text()).toContain('The alarm settings could not be opened.');
  });

  for (const [state, exactAlarms] of [['granted', true], ['denied', false], ['unknown', false]] as const) {
    it(`shows no hint with notifications ${state} and exact alarms ${exactAlarms}`, async () => {
      const { view } = await open(state, exactAlarms);
      expect(view.find(hint).exists()).toBe(false);
    });
  }
});

describe('a status answered as the bare permission', () => {
  it('still hints at refused notifications, and not at inexact alarms', async () => {
    shell.bareStatus = 'denied';
    const view = mount(CalendarSettings, {
      global: { stubs: { GoogleConnections: true, AvailabilitySettings: true } },
    });
    await flushPromises();
    expect(view.find('[data-testid="notifications-off"]').exists()).toBe(true);
    await expect(backend.backendReminderStatus()).resolves.toEqual({ state: 'denied', exactAlarms: true });
  });
});
