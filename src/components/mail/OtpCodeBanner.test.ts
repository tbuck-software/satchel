// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { flushPromises, mount } from '@vue/test-utils';

const clipboard = vi.hoisted(() => ({ writeClipboardText: vi.fn() }));
vi.mock('@/services/clipboard', () => clipboard);

const backend = vi.hoisted(() => ({
  backendCommandsAvailable: vi.fn(() => true),
  backendGetNotificationPreferences: vi.fn(),
}));
vi.mock('@/services/backend', () => backend);

const threadActions = vi.hoisted(() => ({ archive: vi.fn() }));
vi.mock('@/composables/useThreadActions', () => ({
  useThreadActions: () => threadActions,
}));

const toast = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn() }));
vi.mock('@/composables/useToast', () => ({
  useToast: () => toast,
}));

import OtpCodeBanner from './OtpCodeBanner.vue';
import { useThreadsStore } from '@/stores/threads';

beforeEach(() => {
  setActivePinia(createPinia());
  vi.clearAllMocks();
  clipboard.writeClipboardText.mockResolvedValue(undefined);
  threadActions.archive.mockResolvedValue(true);
  backend.backendGetNotificationPreferences.mockResolvedValue({
    enabled: true,
    scope: 'inbox',
    sound: true,
    undo_send_seconds: 5,
    trash_auto_delete_days: 30,
    send_read_receipts: false,
    body_window_days: 0,
    otp_auto_copy: false,
    otp_archive_on_copy: true,
  });
  useThreadsStore().threads = [
    {
      id: 'thread-otp',
      accountId: 'acc-1',
      subject: 'Your verification code',
      participants: [{ name: 'GitHub', email: 'noreply@github.com' }],
      snippet: '482910',
      lastMessageAt: new Date().toISOString(),
      lastMessageAtMs: Date.now(),
      unreadCount: 1,
      messageCount: 1,
      hasAttachments: false,
      isStarred: false,
      workflowState: 'inbox',
      mailboxNames: ['INBOX'],
      priority: 0,
      category: 'updates',
    },
  ];
});

describe('OtpCodeBanner', () => {
  it('displays the grouped code, copies the raw digits, and archives when enabled', async () => {
    const wrapper = mount(OtpCodeBanner, {
      props: { code: '482910', threadId: 'thread-otp' },
    });

    expect(wrapper.text()).toContain('482 910');

    await wrapper.find('button').trigger('click');
    await flushPromises();

    expect(clipboard.writeClipboardText).toHaveBeenCalledWith('482910');
    expect(threadActions.archive).toHaveBeenCalledWith(['thread-otp']);
    expect(toast.success).toHaveBeenCalledWith(expect.stringContaining('482 910'));
  });

  it('copies without archiving when otp_archive_on_copy is off', async () => {
    backend.backendGetNotificationPreferences.mockResolvedValueOnce({
      enabled: true,
      scope: 'inbox',
      sound: true,
      undo_send_seconds: 5,
      trash_auto_delete_days: 30,
      send_read_receipts: false,
      body_window_days: 0,
      otp_auto_copy: false,
      otp_archive_on_copy: false,
    });

    const wrapper = mount(OtpCodeBanner, {
      props: { code: 'TNXRR4', threadId: 'thread-otp' },
    });

    await wrapper.find('button').trigger('click');
    await flushPromises();

    expect(clipboard.writeClipboardText).toHaveBeenCalledWith('TNXRR4');
    expect(threadActions.archive).not.toHaveBeenCalled();
    expect(toast.success).toHaveBeenCalledWith(expect.stringContaining('TNXRR4'));
  });
});
