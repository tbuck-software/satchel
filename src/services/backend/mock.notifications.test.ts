// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';

beforeEach(() => {
  vi.resetModules();
  window.history.replaceState({}, '', '/');
});

const override = (scope: string | null) => ({
  value: { subject_id: 'a1', enabled: null, scope, sound: null },
});

/** Mirrors `notification_settings::save_override`. */
describe('mock notification overrides', () => {
  it('rejects a per-account "all" and unknown scopes like the backend', async () => {
    const { sendCommand } = await import('./mock');
    await expect(sendCommand('set_notification_override', override('all'))).rejects.toThrow(
      'unknown notification scope',
    );
    await expect(sendCommand('set_notification_override', override('bogus'))).rejects.toThrow(
      'unknown notification scope',
    );
    await expect(
      sendCommand('set_notification_override', { value: { subject_id: ' ', enabled: false, scope: null, sound: null } }),
    ).rejects.toThrow('subject must not be empty');
    expect(await sendCommand('get_notification_overrides')).toEqual([]);
  });

  it('stores vip, inbox and off, folded to lower case', async () => {
    const { sendCommand } = await import('./mock');
    await sendCommand('set_notification_override', override(' VIP '));
    expect(await sendCommand('get_notification_overrides')).toEqual([
      { subject_id: 'a1', enabled: null, scope: 'vip', sound: null },
    ]);
  });
});
