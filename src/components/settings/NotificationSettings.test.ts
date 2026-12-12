// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { flushPromises, mount } from '@vue/test-utils';

const permission = vi.hoisted(() => ({ ensureNotificationPermission: vi.fn() }));
vi.mock('@/composables/useNotifications', () => permission);

const backend = vi.hoisted(() => ({
  backendGetNotificationPreferences: vi.fn(),
  backendSetNotificationPreferences: vi.fn(),
  backendSetBackgroundSync: vi.fn(),
  backendGetNotificationOverrides: vi.fn(),
  backendSetNotificationOverride: vi.fn(),
  backendListVipSenders: vi.fn(),
  backendSetVipSender: vi.fn(),
  backendCommandsAvailable: vi.fn(() => true),
  backendSupportsNativeCommands: vi.fn(() => true),
}));
vi.mock('@/services/backend', () => backend);

import NotificationSettings from './NotificationSettings.vue';
import { useAccountsStore } from '@/stores/accounts';

const PREFS = {
  enabled: false,
  scope: 'inbox',
  sound: true,
  undo_send_seconds: 5,
  trash_auto_delete_days: 30,
  send_read_receipts: false,
  body_window_days: 0,
  otp_auto_copy: false,
  otp_archive_on_copy: true,
};

beforeEach(() => {
  setActivePinia(createPinia());
  vi.clearAllMocks();
  backend.backendGetNotificationPreferences.mockResolvedValue({ ...PREFS });
  backend.backendSetNotificationPreferences.mockResolvedValue(undefined);
  backend.backendSetBackgroundSync.mockResolvedValue(undefined);
  backend.backendGetNotificationOverrides.mockResolvedValue([]);
  backend.backendSetNotificationOverride.mockResolvedValue(undefined);
  backend.backendListVipSenders.mockResolvedValue([]);
  backend.backendSetVipSender.mockResolvedValue(undefined);
});

async function mountSettings() {
  const wrapper = mount(NotificationSettings);
  await vi.waitFor(() => expect(backend.backendGetNotificationPreferences).toHaveBeenCalled());
  await wrapper.vm.$nextTick();
  return wrapper;
}

// ToggleSwitch is a clipped checkbox behind a painted track (UI-20), so the
// state is the input's own property rather than an aria attribute.
const toggle = (wrapper: ReturnType<typeof mount>) =>
  wrapper.findAll('input[role="switch"]')[0]!;

const isOn = (wrapper: ReturnType<typeof mount>) =>
  (toggle(wrapper).element as HTMLInputElement).checked;

async function flip(wrapper: ReturnType<typeof mount>) {
  await toggle(wrapper).setValue(!isOn(wrapper));
  await flushPromises();
}

describe('turning notifications on', () => {
  /**
   * Android 13 and newer post nothing until the user has been asked, and refuse
   * silently. The preference used to read "an" while nothing ever arrived,
   * because nothing in the app ever requested the permission.
   */
  it('asks the system before claiming to be on', async () => {
    permission.ensureNotificationPermission.mockResolvedValue(true);
    const wrapper = await mountSettings();

    await flip(wrapper);

    expect(permission.ensureNotificationPermission).toHaveBeenCalledOnce();
    expect(isOn(wrapper)).toBe(true);
  });

  it('stays off and says why when the system refuses', async () => {
    permission.ensureNotificationPermission.mockResolvedValue(false);
    const wrapper = await mountSettings();

    await flip(wrapper);

    expect(isOn(wrapper)).toBe(false);
    expect(wrapper.text()).toContain('system settings');
  });

  it('does not ask again just to turn them off', async () => {
    permission.ensureNotificationPermission.mockResolvedValue(true);
    const wrapper = await mountSettings();

    await flip(wrapper);
    permission.ensureNotificationPermission.mockClear();

    await flip(wrapper);

    expect(permission.ensureNotificationPermission).not.toHaveBeenCalled();
    expect(isOn(wrapper)).toBe(false);
  });
});

/**
 * The switch used to change nothing until a Speichern button elsewhere on the
 * page was pressed. It had visibly moved, so it read as applied, and a user who
 * walked away got no notifications and no hint why.
 */
describe('the switch itself', () => {
  it('persists without waiting for the save button', async () => {
    permission.ensureNotificationPermission.mockResolvedValue(true);
    const wrapper = await mountSettings();

    await flip(wrapper);

    expect(backend.backendSetNotificationPreferences).toHaveBeenCalledWith(
      expect.objectContaining({ enabled: true }),
    );
  });

  /** Off means the process no longer has to be held open. */
  it('takes the background connection with it', async () => {
    permission.ensureNotificationPermission.mockResolvedValue(true);
    const wrapper = await mountSettings();

    await flip(wrapper);
    expect(backend.backendSetBackgroundSync).toHaveBeenLastCalledWith(true);

    await flip(wrapper);
    expect(backend.backendSetBackgroundSync).toHaveBeenLastCalledWith(false);
  });
});

describe('per-account overrides', () => {
  function seedAccounts() {
    backend.backendGetNotificationPreferences.mockResolvedValue({ ...PREFS, enabled: true });
    useAccountsStore().accounts = [
      { id: 'a1', displayName: 'Work', email: 'me@work.example', provider: 'imap', kind: 'email', color: '#000' },
      { id: 'a2', displayName: 'Home', email: 'me@home.example', provider: 'imap', kind: 'email', color: '#000' },
    ];
  }

  const scopeButton = (wrapper: ReturnType<typeof mount>, account: string, label: string) =>
    wrapper
      .find(`[aria-label="Notices for ${account}"]`)
      .findAll('button')
      .find((button) => button.text() === label)!;

  it('offers default, inbox, VIP only and none per account, never "all"', async () => {
    seedAccounts();
    const wrapper = await mountSettings();
    await flushPromises();
    const labels = wrapper
      .find('[aria-label="Notices for Work"]')
      .findAll('button')
      .map((button) => button.text());
    expect(labels).toEqual(['Default', 'Inbox only', 'VIP only', 'None']);
  });

  it('lists each account and stores a VIP-only scope for just that account', async () => {
    seedAccounts();
    const wrapper = await mountSettings();
    await flushPromises();

    expect(wrapper.find('[data-testid="notification-accounts"]').text()).toContain('me@home.example');

    await scopeButton(wrapper, 'Work', 'VIP only').trigger('click');
    await flushPromises();

    expect(backend.backendSetNotificationOverride).toHaveBeenCalledWith({
      subject_id: 'a1', enabled: null, scope: 'vip', sound: null,
    });
    expect(backend.backendSetNotificationOverride).toHaveBeenCalledTimes(1);
  });

  it('None mutes the account and Default inherits again', async () => {
    seedAccounts();
    backend.backendGetNotificationOverrides.mockResolvedValue([
      { subject_id: 'a2', enabled: false, scope: null, sound: true },
    ]);
    const wrapper = await mountSettings();
    await flushPromises();

    const muted = wrapper.find('[aria-label="Notices for Home"] .segmented__option--active');
    expect(muted.text()).toBe('None');

    await scopeButton(wrapper, 'Home', 'Default').trigger('click');
    await flushPromises();

    expect(backend.backendSetNotificationOverride).toHaveBeenLastCalledWith({
      subject_id: 'a2', enabled: null, scope: null, sound: true,
    });
  });

  it('sets the sound for one account and leaves its scope alone', async () => {
    seedAccounts();
    backend.backendGetNotificationOverrides.mockResolvedValue([
      { subject_id: 'a1', enabled: null, scope: 'inbox', sound: null },
    ]);
    const wrapper = await mountSettings();
    await flushPromises();

    await wrapper
      .find('[aria-label="Sound for Work"]')
      .findAll('button')
      .find((button) => button.text() === 'Off')!
      .trigger('click');
    await flushPromises();

    expect(backend.backendSetNotificationOverride).toHaveBeenLastCalledWith({
      subject_id: 'a1', enabled: null, scope: 'inbox', sound: false,
    });
  });
});

describe('per-account overrides racing the load and each other', () => {
  const accounts = () => {
    backend.backendGetNotificationPreferences.mockResolvedValue({ ...PREFS, enabled: true });
    useAccountsStore().accounts = [
      { id: 'a1', displayName: 'Work', email: 'me@work.example', provider: 'imap', kind: 'email', color: '#000' },
    ] as never;
  };
  const press = (wrapper: ReturnType<typeof mount>, group: string, label: string) =>
    wrapper.find(`[aria-label="${group}"]`).findAll('button').find((b) => b.text() === label)!;

  it('does not offer the controls until the stored overrides were read', async () => {
    accounts();
    let release!: (rows: unknown[]) => void;
    backend.backendGetNotificationOverrides.mockReturnValue(new Promise((resolve) => { release = resolve; }));
    const wrapper = await mountSettings();
    expect(press(wrapper, 'Sound for Work', 'Off').attributes('disabled')).toBeDefined();
    release([{ subject_id: 'a1', enabled: null, scope: 'vip', sound: null }]);
    await flushPromises();
    expect(press(wrapper, 'Sound for Work', 'Off').attributes('disabled')).toBeUndefined();
    await press(wrapper, 'Sound for Work', 'Off').trigger('click');
    await flushPromises();
    expect(backend.backendSetNotificationOverride).toHaveBeenLastCalledWith({
      subject_id: 'a1', enabled: null, scope: 'vip', sound: false,
    });
  });

  it('keeps a scope and a sound change made back to back', async () => {
    accounts();
    backend.backendGetNotificationOverrides.mockResolvedValue([]);
    let first!: () => void;
    backend.backendSetNotificationOverride
      .mockImplementationOnce(() => new Promise<void>((resolve) => { first = resolve; }))
      .mockResolvedValue(undefined);
    const wrapper = await mountSettings();
    await flushPromises();
    await press(wrapper, 'Notices for Work', 'VIP only').trigger('click');
    await press(wrapper, 'Sound for Work', 'Off').trigger('click');
    first();
    await flushPromises();
    expect(backend.backendSetNotificationOverride).toHaveBeenLastCalledWith({
      subject_id: 'a1', enabled: null, scope: 'vip', sound: false,
    });
  });
});

describe('VIP senders', () => {
  it('adds and removes an address', async () => {
    backend.backendListVipSenders.mockResolvedValue(['boss@example.com']);
    const wrapper = await mountSettings();
    await flushPromises();

    const list = wrapper.find('[data-testid="vip-senders"]');
    expect(list.text()).toContain('boss@example.com');

    await list.find('input').setValue('Anna@Example.com');
    await list.find('form').trigger('submit');
    await flushPromises();
    expect(backend.backendSetVipSender).toHaveBeenCalledWith('anna@example.com', true);

    await list
      .findAll('button')
      .find((button) => button.text() === 'Remove')!
      .trigger('click');
    await flushPromises();
    expect(backend.backendSetVipSender).toHaveBeenLastCalledWith('boss@example.com', false);
  });

  it('refuses something that is not an address', async () => {
    const wrapper = await mountSettings();
    const list = wrapper.find('[data-testid="vip-senders"]');
    await list.find('input').setValue('boss');
    await list.find('form').trigger('submit');
    await flushPromises();
    expect(backend.backendSetVipSender).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('Enter a full email address.');
  });
});

describe('one-time code settings', () => {
  it('defaults archive-on-copy on and auto-copy off, and persists changes', async () => {
    vi.useFakeTimers();
    try {
      backend.backendGetNotificationPreferences.mockResolvedValue({ ...PREFS, enabled: true });
      const wrapper = await mountSettings();
      const otpBlock = wrapper.find('[data-testid="otp-settings"]');
      const switches = otpBlock.findAll('input[role="switch"]');
      expect(switches).toHaveLength(2);
      expect((switches[0]!.element as HTMLInputElement).checked).toBe(false);
      expect((switches[1]!.element as HTMLInputElement).checked).toBe(true);

      await switches[0]!.setValue(true);
      await switches[1]!.setValue(false);
      vi.advanceTimersByTime(450);
      await flushPromises();

      expect(backend.backendSetNotificationPreferences).toHaveBeenCalledWith(
        expect.objectContaining({ otp_auto_copy: true, otp_archive_on_copy: false }),
      );
    } finally {
      vi.useRealTimers();
    }
  });
});

it('keeps the trash retention setting when toggled before preferences arrive', async () => {
  let finish!: (value: typeof PREFS) => void;
  backend.backendGetNotificationPreferences.mockReturnValueOnce(
    new Promise<typeof PREFS>((resolve) => { finish = resolve; }),
  );
  const wrapper = await mountSettings();
  try {
    if (wrapper.find('input[role="switch"]').exists() && toggle(wrapper).attributes('disabled') === undefined) {
      await flip(wrapper);
    }
    expect(backend.backendSetNotificationPreferences).not.toHaveBeenCalled();
    finish({ ...PREFS, enabled: true, trash_auto_delete_days: 0, undo_send_seconds: 30 });
    await flushPromises();
    await flip(wrapper);
    expect(backend.backendSetNotificationPreferences.mock.calls).toEqual([[{ enabled: false }]]);
  } finally {
    wrapper.unmount();
  }
});

it('keeps preferences unavailable after a load error until retry succeeds', async () => {
  backend.backendGetNotificationPreferences.mockRejectedValueOnce(new Error('Read failed'));
  const wrapper = mount(NotificationSettings);
  await flushPromises();

  expect(wrapper.get('[role="alert"]').text()).toContain('Read failed');
  expect(wrapper.find('input[role="switch"]').exists()).toBe(false);
  expect(backend.backendSetNotificationPreferences).not.toHaveBeenCalled();

  await wrapper.get('button').trigger('click');
  await flushPromises();

  expect(wrapper.find('[role="alert"]').exists()).toBe(false);
  expect(isOn(wrapper)).toBe(false);
  wrapper.unmount();
});

it('keeps a newer switch edit visible and orders its write after the older one', async () => {
  let finishSave!: () => void;
  backend.backendSetNotificationPreferences.mockReturnValueOnce(new Promise<void>((resolve) => {
    finishSave = resolve;
  }));
  permission.ensureNotificationPermission.mockResolvedValue(true);
  const wrapper = await mountSettings();

  await flip(wrapper);
  await flip(wrapper);
  expect(isOn(wrapper)).toBe(false);
  expect(backend.backendSetNotificationPreferences.mock.calls).toEqual([[{ enabled: true }]]);

  finishSave();
  await flushPromises();

  expect(isOn(wrapper)).toBe(false);
  expect(backend.backendSetNotificationPreferences.mock.calls).toEqual([
    [{ enabled: true }],
    [{ enabled: false }],
  ]);
  expect(backend.backendSetBackgroundSync.mock.calls).toEqual([[true], [false]]);
  wrapper.unmount();
});

it('flushes only the edited retention field when leaving its settings section', async () => {
  let finishSave!: () => void;
  backend.backendSetNotificationPreferences.mockReturnValueOnce(new Promise<void>((resolve) => {
    finishSave = resolve;
  }));
  const data = mount(NotificationSettings, { props: { section: 'data' } });
  await flushPromises();
  const trashChoices = data.get('[aria-label="Empty trash automatically"]');
  await trashChoices.findAll('button').find((button) => button.text() === 'Never')!.trigger('click');
  data.unmount();

  const sending = mount(NotificationSettings, { props: { section: 'sending' } });
  await flushPromises();
  expect(backend.backendSetNotificationPreferences.mock.calls).toEqual([[{ trash_auto_delete_days: 0 }]]);
  expect(backend.backendGetNotificationPreferences).toHaveBeenCalledOnce();

  finishSave();
  await flushPromises();
  expect(backend.backendGetNotificationPreferences).toHaveBeenCalledTimes(2);
  expect(sending.find('[aria-label="Delay sending"]').exists()).toBe(true);
  expect(backend.backendSetBackgroundSync).not.toHaveBeenCalled();
  sending.unmount();
});
