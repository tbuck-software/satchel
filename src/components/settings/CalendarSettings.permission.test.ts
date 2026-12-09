// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import * as backend from '@/services/backend/reminders';
import CalendarSettings from './CalendarSettings.vue';

enableAutoUnmount(afterEach);
beforeEach(() => setActivePinia(createPinia()));
afterEach(() => vi.restoreAllMocks());

const open = async (state: backend.NotificationPermission) => {
  const read = vi.spyOn(backend, 'backendNotificationPermission').mockResolvedValue(state);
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

    read.mockResolvedValue('granted');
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
