// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia } from 'pinia';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';

const { traySnapshot, openThread, openDestination, actOnThread } = vi.hoisted(() => ({
  traySnapshot: vi.fn(),
  openThread: vi.fn(),
  openDestination: vi.fn(),
  actOnThread: vi.fn(),
}));

const tauriWindow = vi.hoisted(() => ({
  hide: vi.fn(),
}));

const supportsNative = vi.hoisted(() => vi.fn(() => true));
vi.mock('@/services/backend/core', () => ({
  backendCommandsAvailable: () => true,
  backendSupportsNativeCommands: supportsNative,
}));

vi.mock('@/services/backend/system', () => ({
  backendTraySnapshot: traySnapshot,
  backendOpenTrayThread: openThread,
  backendOpenTrayDestination: openDestination,
  backendActOnTrayThread: actOnThread,
}));

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => tauriWindow,
}));

vi.mock('@/components/common/Avatar.vue', () => ({
  default: { template: '<span class="avatar-stub" />' },
}));

import TrayPopover from './TrayPopover.vue';

enableAutoUnmount(afterEach);

function mountPopover() {
  return mount(TrayPopover, { global: { plugins: [createPinia()] } });
}

describe('tray briefing', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.spyOn(document, 'hasFocus').mockReturnValue(true);
    traySnapshot.mockResolvedValue({
      new_threads: [
        {
          id: 'thread-1',
          sender_name: 'Mara Hoffmann',
          sender_address: 'mara@example.com',
          subject: 'Sign-off for the next release',
          received_at: new Date().toISOString(),
          is_unread: true,
        },
      ],
      upcoming_events: [
        {
          title: 'Project meeting',
          starts_at: new Date(Date.now() + 20 * 60_000).toISOString(),
          ends_at: new Date(Date.now() + 80 * 60_000).toISOString(),
          all_day: false,
          location: 'Meet',
        },
        {
          title: 'Planning session',
          starts_at: new Date(Date.now() + 26 * 60 * 60_000).toISOString(),
          ends_at: new Date(Date.now() + 27 * 60 * 60_000).toISOString(),
          all_day: false,
          location: null,
        },
      ],
      otp_archive_on_copy: true,
    });
  });

  it('labels all-day DATE values on their calendar day west of UTC', async () => {
    const now = vi.spyOn(Date, 'now').mockReturnValue(new Date(2026, 2, 28, 12).getTime());
    traySnapshot.mockResolvedValueOnce({ new_threads: [], upcoming_events: [{
      title: 'All-day holiday', starts_at: '2026-03-29', ends_at: '2026-03-30', all_day: true, location: null,
    }], otp_archive_on_copy: true });
    const wrapper = mountPopover();
    await flushPromises();
    expect(wrapper.text()).toContain('Tomorrow');
    expect(wrapper.text()).toContain('All day');
    wrapper.unmount();
    now.mockRestore();
  });

  it('loads only when the hidden popover is actually shown and refreshes on reopen', async () => {
    vi.mocked(document.hasFocus).mockReturnValue(false);
    const wrapper = mountPopover();
    await flushPromises();

    expect(traySnapshot).not.toHaveBeenCalled();

    window.dispatchEvent(new Event('focus'));
    document.dispatchEvent(new Event('visibilitychange'));
    await flushPromises();
    expect(traySnapshot).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain('Mara Hoffmann');

    window.dispatchEvent(new Event('focus'));
    await flushPromises();
    expect(traySnapshot).toHaveBeenCalledTimes(2);
    wrapper.unmount();
  });

  it('shows the two workflow actions without adding read or reply controls', async () => {
    const wrapper = mountPopover();
    await flushPromises();

    expect(wrapper.text()).toContain('Just arrived');
    expect(wrapper.text()).toContain('Mara Hoffmann');
    expect(wrapper.text()).toContain('Sign-off for the next release');
    expect(wrapper.text()).toContain('Project meeting');
    expect(wrapper.text()).toContain('Planning session');
    expect(wrapper.find('[title="Mark as read"]').exists()).toBe(false);
    expect(wrapper.find('[title="Mark as done"]').exists()).toBe(true);
    expect(wrapper.find('[title="Wait for a reply"]').exists()).toBe(true);
    expect(wrapper.find('[title="Reply"]').exists()).toBe(false);
  });

  it('completes a mail without opening it and removes the handled row', async () => {
    actOnThread.mockResolvedValueOnce(undefined);
    const wrapper = mountPopover();
    await flushPromises();

    await wrapper.get('[title="Mark as done"]').trigger('click');
    await flushPromises();

    expect(actOnThread).toHaveBeenCalledWith('thread-1', 'done');
    expect(openThread).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('All clear');
  });

  it('moves a mail to waiting from the same hover action group', async () => {
    actOnThread.mockResolvedValueOnce(undefined);
    const wrapper = mountPopover();
    await flushPromises();

    await wrapper.get('[title="Wait for a reply"]').trigger('click');
    await flushPromises();

    expect(actOnThread).toHaveBeenCalledWith('thread-1', 'waiting');
  });

  it('opens a selected mail in Satchel', async () => {
    const wrapper = mountPopover();
    await flushPromises();

    await wrapper.get('.mail-card__open').trigger('click');
    await flushPromises();

    expect(openThread).toHaveBeenCalledWith('thread-1');
  });

  it('opens calendar account settings from the header control', async () => {
    const wrapper = mountPopover();
    await flushPromises();

    expect(wrapper.text()).not.toContain('Overview');
    await wrapper.get('[title="Calendar settings"]').trigger('click');
    await flushPromises();

    expect(openDestination).toHaveBeenCalledWith('calendar_settings');
  });

  it('renders a calm empty state without inventing an unread count', async () => {
    traySnapshot.mockResolvedValueOnce({ new_threads: [], upcoming_events: [], otp_archive_on_copy: true });
    const wrapper = mountPopover();
    await flushPromises();

    expect(wrapper.text()).toContain('All clear');
    expect(wrapper.text()).toContain('No upcoming events found.');
    expect(wrapper.text()).not.toMatch(/\b\d+ unread\b/i);
  });

  it('loads and updates the briefing through the mock transport outside Tauri', async () => {
    const { sendCommand } = await import('@/services/backend/mock');
    supportsNative.mockReturnValue(false);
    traySnapshot.mockImplementation(() => sendCommand('tray_snapshot'));
    actOnThread.mockImplementation((threadId, action) =>
      sendCommand('act_on_tray_thread', { input: { thread_id: threadId, action } }),
    );
    const wrapper = mountPopover();
    try {
      await flushPromises();
      expect(wrapper.findAll('.mail-card')).toHaveLength(2);
      expect(wrapper.get('.event-card').text()).toContain('Project meeting');
      await wrapper.get('button[aria-label="Mark as done"]').trigger('click');
      await flushPromises();
      expect(wrapper.findAll('.mail-card')).toHaveLength(1);

      window.dispatchEvent(new Event('focus'));
      await flushPromises();
      expect(wrapper.findAll('.mail-card')).toHaveLength(1);
      expect(wrapper.get('.mail-card').text()).toContain('Jonas Weber');
    } finally {
      supportsNative.mockReturnValue(true);
      wrapper.unmount();
    }
  });

  it('shows a copyable OTP code pill and removes the card when archive-on-copy is enabled', async () => {
    traySnapshot.mockResolvedValueOnce({
      new_threads: [
        {
          id: 'thread-otp',
          sender_name: 'GitHub',
          sender_address: 'noreply@github.com',
          subject: 'Your verification code',
          received_at: new Date().toISOString(),
          is_unread: true,
          otp_code: '482910',
        },
      ],
      upcoming_events: [],
      otp_archive_on_copy: true,
    });
    actOnThread.mockResolvedValueOnce(undefined);

    const wrapper = mountPopover();
    await flushPromises();

    const otpButton = wrapper.get('.mail-card__otp button');
    expect(otpButton.text()).toContain('482 910');

    await otpButton.trigger('click');
    await flushPromises();

    expect(actOnThread).toHaveBeenCalledWith('thread-otp', 'copy_otp');
    expect(wrapper.findAll('.mail-card')).toHaveLength(0);
  });
});
