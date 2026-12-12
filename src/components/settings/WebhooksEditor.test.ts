// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendWebhook } from '@/services/backend';
import { answerConfirms } from '@/test/dialogs';

const backend = vi.hoisted(() => ({
  backendCommandsAvailable: vi.fn(() => true),
  backendErrorKey: vi.fn(() => null),
  backendDeleteWebhook: vi.fn(),
  backendListMailboxes: vi.fn(async (): Promise<unknown[]> => []),
  backendListWebhooks: vi.fn(async (): Promise<unknown[]> => []),
  backendListWebhookDeliveries: vi.fn(async (): Promise<unknown[]> => []),
  backendTestWebhook: vi.fn(async () => undefined),
  backendUpsertWebhook: vi.fn(),
  translateBackendError: vi.fn(() => null),
}));
const toast = vi.hoisted(() => ({
  info: vi.fn(),
  success: vi.fn(),
  warning: vi.fn(),
  error: vi.fn(),
}));

vi.mock('@/services/backend', () => backend);
vi.mock('@/services/backend/webhooksAdmin', () => backend);
vi.mock('@/stores/accounts', () => ({ useAccountsStore: () => ({ emailAccounts: [] }) }));
const mailboxRows = vi.hoisted(() => [
  { id: 'fld-inbox', account_id: 'a', account_email: 'a@example.test', name: 'INBOX', mailbox_type: 'inbox', thread_count: 0, unread_count: 0 },
  { id: 'fld-work', account_id: 'a', account_email: 'a@example.test', name: 'Work', mailbox_type: 'custom', thread_count: 0, unread_count: 0 },
]);
vi.mock('@/services/clipboard', () => ({ writeClipboardText: vi.fn(async () => undefined) }));
vi.mock('@/composables/useToast', () => ({ useToast: () => toast }));

import WebhooksEditor from './WebhooksEditor.vue';

/** A webhook forwards message metadata to a foreign host, so it must be removable. */
function webhook(overrides: Partial<BackendWebhook> = {}): BackendWebhook {
  return {
    id: 'hook-1',
    name: 'Home server',
    url: 'https://example.test/satchel',
    events_json: '["message.received","thread.updated"]',
    enabled: 1,
    filter: { account_ids: [], senders: [], folders: [] },
    filter_unreadable: false,
    include_preview: 0,
    has_secret: false,
    last_delivery_at: null,
    last_delivery_status: null,
    last_error: null,
    failed_count: 0,
    pending_count: 0,
    created_at: '2026-08-01T10:00:00Z',
    updated_at: '2026-08-01T10:00:00Z',
    ...overrides,
  };
}

async function renderWithWebhook(entry: BackendWebhook = webhook()) {
  backend.backendListWebhooks.mockResolvedValue([entry]);
  const wrapper = mount(WebhooksEditor);
  await vi.waitFor(() => {
    expect(wrapper.find('.webhook-row').exists()).toBe(true);
  });
  return wrapper;
}

async function openEditor(wrapper: ReturnType<typeof mount>) {
  await wrapper.find('.webhook-row .webhooks__actions button').trigger('click');
  await vi.waitFor(() => {
    expect(wrapper.find('form').exists()).toBe(true);
  });
}

describe('webhooks settings', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    backend.backendDeleteWebhook.mockResolvedValue(undefined);
    backend.backendListMailboxes.mockResolvedValue(mailboxRows);
    backend.backendUpsertWebhook.mockResolvedValue(webhook());
  });

  it('names the subscribed events instead of showing a JSON string', async () => {
    const wrapper = await renderWithWebhook();

    expect(wrapper.find('.webhook-events').text()).toContain('New message, Thread changed');
    expect(wrapper.find('.webhook-row').text()).not.toContain('["message.received"');
  });

  it('does not present a restored delivery as queued', async () => {
    backend.backendListWebhookDeliveries.mockResolvedValueOnce([{
      id: 'delivery', event_name: 'message.received', status: 'held_after_restore',
      updated_at: '2026-08-01T10:00:00Z', attempt_count: 1,
    }]);
    const wrapper = await renderWithWebhook();
    await openEditor(wrapper);
    await vi.waitFor(() => expect(wrapper.text()).toContain('Automatic delivery stopped'));
  });

  it('keeps the row readable when the stored event list is broken', async () => {
    const wrapper = await renderWithWebhook(webhook({ events_json: 'not json' }));

    expect(wrapper.find('.webhook-url').text()).toBe('https://example.test/satchel');
    expect(wrapper.find('.webhook-events').text()).toContain('no events');
  });

  it('deletes nothing when the confirmation is declined', async () => {
    const confirmSpy = answerConfirms(false);
    const wrapper = await renderWithWebhook();

    await openEditor(wrapper);
    await wrapper.findAll('.webhooks__form-actions button').find((b) => b.text() === 'Delete webhook')!.trigger('click');

    expect(backend.backendDeleteWebhook).not.toHaveBeenCalled();
    expect(wrapper.findAll('.webhook-row')).toHaveLength(1);
    confirmSpy.stop();
  });

  it('names the target URL in the question and deletes the confirmed webhook once', async () => {
    const confirmSpy = answerConfirms(true);
    const wrapper = await renderWithWebhook(webhook({ id: 'hook-7' }));

    await openEditor(wrapper);
    await wrapper.findAll('.webhooks__form-actions button').find((b) => b.text() === 'Delete webhook')!.trigger('click');
    await vi.waitFor(() => {
      expect(backend.backendDeleteWebhook).toHaveBeenCalledTimes(1);
    });

    expect(confirmSpy.asked.mock.calls[0]?.[0]?.body ?? '').toContain('https://example.test/satchel');
    expect(backend.backendDeleteWebhook).toHaveBeenCalledWith('hook-7');
    confirmSpy.stop();
  });

  it('keeps the row and raises a toast when the deletion fails', async () => {
    const confirmSpy = answerConfirms(true);
    backend.backendDeleteWebhook.mockRejectedValue(new Error('database is locked'));
    const wrapper = await renderWithWebhook();

    await openEditor(wrapper);
    await wrapper.findAll('.webhooks__form-actions button').find((b) => b.text() === 'Delete webhook')!.trigger('click');
    await vi.waitFor(() => {
      expect(toast.error).toHaveBeenCalledWith('Could not delete webhook: database is locked');
    });

    expect(wrapper.findAll('.webhook-row')).toHaveLength(1);
    confirmSpy.stop();
  });

  it('switches a webhook off through the upsert', async () => {
    const wrapper = await renderWithWebhook();

    await wrapper.find('.webhook-row .webhooks__actions input[type="checkbox"]').setValue(false);
    await vi.waitFor(() => {
      expect(backend.backendUpsertWebhook).toHaveBeenCalledTimes(1);
    });

    expect(backend.backendUpsertWebhook).toHaveBeenCalledWith({
      id: 'hook-1',
      url: 'https://example.test/satchel',
      events: ['message.received', 'thread.updated'],
      enabled: false,
    });
  });

  it('drops the secret only through the explicit remove action', async () => {
    const wrapper = await renderWithWebhook(webhook({ has_secret: true }));
    await openEditor(wrapper);

    await wrapper.findAll('.webhooks__secret-actions button').find((b) => b.text() === 'Remove secret')!.trigger('click');
    await wrapper.find('form').trigger('submit');
    await vi.waitFor(() => {
      expect(backend.backendUpsertWebhook).toHaveBeenCalledTimes(1);
    });

    const sent = backend.backendUpsertWebhook.mock.calls[0]?.[0] as Record<string, unknown>;
    expect(sent.clearSecret).toBe(true);
    expect(sent.secret).toBeUndefined();
  });

  it('keeps the stored secret when the form is saved untouched', async () => {
    const wrapper = await renderWithWebhook(webhook({ has_secret: true }));
    await openEditor(wrapper);

    await wrapper.find('form').trigger('submit');
    await vi.waitFor(() => {
      expect(backend.backendUpsertWebhook).toHaveBeenCalledTimes(1);
    });

    const sent = backend.backendUpsertWebhook.mock.calls[0]?.[0] as Record<string, unknown>;
    expect(sent.clearSecret).toBeUndefined();
    expect(sent.secret).toBeUndefined();
  });

  it('leaves the text preview off for a new webhook', async () => {
    const wrapper = await renderWithWebhook();
    await wrapper.find('.setting-row--single button').trigger('click');
    await wrapper.find('input[type="url"]').setValue('https://hooks.example.test/in');
    await wrapper.find('form').trigger('submit');
    await vi.waitFor(() => {
      expect(backend.backendUpsertWebhook).toHaveBeenCalledTimes(1);
    });

    const sent = backend.backendUpsertWebhook.mock.calls[0]?.[0] as Record<string, unknown>;
    expect(sent.includePreview).toBe(false);
    expect(typeof sent.secret).toBe('string');
  });

  it('puts the switch back when the backend refuses', async () => {
    backend.backendUpsertWebhook.mockRejectedValue(new Error('webhook store unavailable'));
    const wrapper = await renderWithWebhook();

    await wrapper.find('.webhook-row .webhooks__actions input[type="checkbox"]').setValue(false);
    await vi.waitFor(() => {
      expect(toast.error).toHaveBeenCalledWith(
        'Could not switch webhook: webhook store unavailable',
      );
    });

    const toggle = wrapper.find('.webhook-row .webhooks__actions input[type="checkbox"]')
      .element as HTMLInputElement;
    expect(toggle.checked).toBe(true);
  });

  it('says the list could not be loaded, with a retry, instead of "No webhooks yet"', async () => {
    backend.backendListWebhooks.mockRejectedValueOnce(new Error('locked'));
    const wrapper = mount(WebhooksEditor);
    await vi.waitFor(() => {
      expect(wrapper.text()).toContain('The webhooks could not be loaded.');
    });
    expect(wrapper.text()).not.toContain('No webhooks yet.');

    backend.backendListWebhooks.mockResolvedValueOnce([webhook()]);
    await wrapper.find('.collection-error button').trigger('click');
    await vi.waitFor(() => {
      expect(wrapper.find('.webhook-row').exists()).toBe(true);
    });
    expect(wrapper.text()).not.toContain('could not be loaded');
  });

  it('keeps Send test off while the address or secret has unsaved edits', async () => {
    const wrapper = await renderWithWebhook();
    await openEditor(wrapper);
    const sendTest = () => wrapper.findAll('.webhooks__form-actions button')
      .find((b) => b.text() === 'Send test')!;
    expect(sendTest().attributes('disabled')).toBeUndefined();

    await wrapper.find('input[type="url"]').setValue('https://elsewhere.test/in');
    expect(sendTest().attributes('disabled')).toBeDefined();
    await wrapper.find('input[type="url"]').setValue('https://example.test/satchel');
    expect(sendTest().attributes('disabled')).toBeUndefined();

    await wrapper.findAll('.webhooks__secret-actions button')[0]!.trigger('click');
    expect(sendTest().attributes('disabled')).toBeDefined();
  });

  it('keeps Send test off while the filter, events or preview choice have unsaved edits', async () => {
    const wrapper = await renderWithWebhook();
    await openEditor(wrapper);
    const sendTest = () => wrapper.findAll('.webhooks__form-actions button')
      .find((b) => b.text() === 'Send test')!;
    const groups = () => wrapper.findAll('fieldset');

    // Event list: untick one, then put it back.
    const events = groups()[0]!.findAll('input[type="checkbox"]');
    await events[0]!.setValue(false);
    expect(sendTest().attributes('disabled')).toBeDefined();
    await events[0]!.setValue(true);
    expect(sendTest().attributes('disabled')).toBeUndefined();

    // Preview choice.
    const preview = wrapper.find('.webhooks__fields .toggle-switch input[type="checkbox"]');
    await preview.setValue(true);
    expect(sendTest().attributes('disabled')).toBeDefined();
    await preview.setValue(false);
    expect(sendTest().attributes('disabled')).toBeUndefined();

    // Folder filter.
    const folders = groups().find((group) => group.text().includes('Only these folders'))!;
    await folders.findAll('input[type="checkbox"]')[1]!.setValue(true);
    expect(sendTest().attributes('disabled')).toBeDefined();
    await folders.findAll('input[type="checkbox"]')[1]!.setValue(false);
    expect(sendTest().attributes('disabled')).toBeUndefined();
  });

  it('saves the picked folders as part of the filter', async () => {
    const wrapper = await renderWithWebhook();
    await openEditor(wrapper);
    const folders = wrapper.findAll('fieldset').find((group) => group.text().includes('Only these folders'))!;
    await folders.findAll('input[type="checkbox"]')[1]!.setValue(true);
    await wrapper.find('form').trigger('submit');
    await vi.waitFor(() => expect(backend.backendUpsertWebhook).toHaveBeenCalled());
    expect(backend.backendUpsertWebhook.mock.calls[0]![0].filter).toEqual({
      account_ids: [], senders: [], folders: ['fld-work'],
    });
  });

  it('leaves the stored filter alone when only something else is saved', async () => {
    const wrapper = await renderWithWebhook(webhook({ filter: { account_ids: [], senders: [], folders: ['gone'] } }));
    await openEditor(wrapper);
    await wrapper.find('form').trigger('submit');
    await vi.waitFor(() => expect(backend.backendUpsertWebhook).toHaveBeenCalled());
    // Nothing in the filter was touched, so it is not sent and the stored one stays.
    expect(backend.backendUpsertWebhook.mock.calls[0]![0]).not.toHaveProperty('filter');
  });

  it('shows an unreadable filter and blocks saving until it is repaired', async () => {
    // The backend decides what is readable; the editor only follows its flag.
    const wrapper = await renderWithWebhook(webhook({ filter: null, filter_unreadable: true }));
    expect(wrapper.find('.webhook-events').text()).toContain('filter unreadable');
    await openEditor(wrapper);
    expect(wrapper.find('.webhooks__unreadable').exists()).toBe(true);
    const save = () => wrapper.findAll('.webhooks__form-actions button').find((b) => b.text() === 'Save')!;
    expect(save().attributes('disabled')).toBeDefined();
    await wrapper.find('form').trigger('submit');
    expect(backend.backendUpsertWebhook).not.toHaveBeenCalled();

    await wrapper.find('.webhooks__unreadable button').trigger('click');
    expect(wrapper.find('.webhooks__unreadable').exists()).toBe(false);
    expect(save().attributes('disabled')).toBeUndefined();
    await wrapper.find('form').trigger('submit');
    await vi.waitFor(() => expect(backend.backendUpsertWebhook).toHaveBeenCalled());
    expect(backend.backendUpsertWebhook.mock.calls[0]![0].filter).toEqual({ account_ids: [], senders: [], folders: [] });
  });

  it('does not touch an unreadable filter when only the switch is flipped', async () => {
    const wrapper = await renderWithWebhook(webhook({ filter: null, filter_unreadable: true }));
    await wrapper.find('.webhook-row .webhooks__actions input[type="checkbox"]').setValue(false);
    await vi.waitFor(() => expect(backend.backendUpsertWebhook).toHaveBeenCalled());
    expect(backend.backendUpsertWebhook.mock.calls[0]![0]).not.toHaveProperty('filter');
  });

  it('treats an empty object as an unrestricted filter', async () => {
    const wrapper = await renderWithWebhook(webhook({ filter: { account_ids: [], senders: [], folders: [] } }));
    await openEditor(wrapper);
    expect(wrapper.find('.webhooks__unreadable').exists()).toBe(false);
  });
});
