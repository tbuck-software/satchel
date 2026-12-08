// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendPgpKey } from '@/services/backend';
import { answerConfirms } from '@/test/dialogs';

const backend = vi.hoisted(() => ({
  backendCommandsAvailable: vi.fn(() => true),
  backendErrorKey: vi.fn(() => null),
  backendChooseSavePath: vi.fn(),
  backendDeletePgpKey: vi.fn(),
  backendExportPgpPublicKey: vi.fn(),
  backendListPgpSenderIdentities: vi.fn(async (): Promise<Array<{ address: string; identity: string }>> => []),
  backendListDefaultPgpKeys: vi.fn(async () => []),
  backendSetDefaultPgpKey: vi.fn(),
  backendGeneratePgpKey: vi.fn(),
  backendImportPgpKeys: vi.fn(),
  backendListPgpKeys: vi.fn(),
  backendPgpEngineStatus: vi.fn(async () => ({ engine: 'builtin', available: true })),
  backendUnlockPgpKeys: vi.fn(),
  backendValidatePgpBundlePassphrase: vi.fn(),
  translateBackendError: vi.fn(() => null),
}));
const toast = vi.hoisted(() => ({
  info: vi.fn(),
  success: vi.fn(),
  warning: vi.fn(),
  error: vi.fn(),
}));
const messages = vi.hoisted(() => ({ reloadPgpMessages: vi.fn(async () => {}) }));

vi.mock('@/services/backend', () => backend);
vi.mock('@/composables/useToast', () => ({ useToast: () => toast }));
vi.mock('@/services/clipboard', () => ({ writeClipboardText: vi.fn(async () => {}) }));
vi.mock('@/stores/messages', () => ({ useMessagesStore: () => messages }));

import PgpKeysSettings from './PgpKeysSettings.vue';

function pgpKey(overrides: Partial<BackendPgpKey> = {}): BackendPgpKey {
  return {
    id: 'key-1',
    label: 'Alex (privat)',
    key_type: 'private',
    fingerprint: 'AAAABBBBCCCCDDDDEEEEFFFF0000111122223333',
    user_ids: ['alex@example.com'],
    mailboxes: ['alex@example.com'],
    has_passphrase: true,
    is_unlocked: false,
    is_expired: false,
    can_encrypt: true,
    can_sign: true,
    created_at: '2026-08-01T10:00:00Z',
    updated_at: '2026-08-01T10:00:00Z',
    ...overrides,
  };
}

async function renderWithKey(key: BackendPgpKey) {
  backend.backendListPgpKeys.mockResolvedValue([key]);
  const wrapper = mount(PgpKeysSettings);
  await vi.waitFor(() => {
    expect(wrapper.find('.key-card').exists()).toBe(true);
  });
  const deleteButton = wrapper
    .findAll('.key-card-actions button')
    .find((button) => button.text() === 'Delete');
  if (!deleteButton) throw new Error('no delete button');
  return { wrapper, deleteButton };
}

describe('PgpKeysSettings key deletion', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    backend.backendDeletePgpKey.mockResolvedValue(undefined);
  });

  it('deletes nothing when the confirmation is declined', async () => {
    const confirmSpy = answerConfirms(false);
    const { wrapper, deleteButton } = await renderWithKey(pgpKey());

    await deleteButton.trigger('click');

    expect(backend.backendDeletePgpKey).not.toHaveBeenCalled();
    expect(wrapper.findAll('.key-card')).toHaveLength(1);
    confirmSpy.stop();
  });

  it('names the fingerprint and the permanent loss before deleting a private key', async () => {
    const confirmSpy = answerConfirms(true);
    const { deleteButton } = await renderWithKey(pgpKey());

    await deleteButton.trigger('click');

    const question = confirmSpy.asked.mock.calls[0]?.[0]?.body ?? '';
    expect(question).toContain('AAAA BBBB CCCC DDDD EEEE FFFF 0000 1111 2222 3333');
    expect(question).toContain('can never be opened again');
    confirmSpy.stop();
  });

  it('deletes the confirmed key exactly once', async () => {
    const confirmSpy = answerConfirms(true);
    const { deleteButton } = await renderWithKey(pgpKey({ id: 'key-7' }));

    await deleteButton.trigger('click');
    await vi.waitFor(() => {
      expect(backend.backendDeletePgpKey).toHaveBeenCalledTimes(1);
    });

    expect(backend.backendDeletePgpKey).toHaveBeenCalledWith('key-7');
    confirmSpy.stop();
  });

  it('raises a toast when the deletion fails', async () => {
    const confirmSpy = answerConfirms(true);
    backend.backendDeletePgpKey.mockRejectedValue(new Error('keyring locked'));
    const { deleteButton } = await renderWithKey(pgpKey());

    await deleteButton.trigger('click');
    await vi.waitFor(() => {
      expect(toast.error).toHaveBeenCalledWith('Delete failed: keyring locked');
    });
    confirmSpy.stop();
  });
});

describe('PgpKeysSettings', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    backend.backendListPgpKeys.mockResolvedValue([pgpKey()]);
  });

  it('reloads cached encrypted messages when a private key is unlocked', async () => {
    backend.backendUnlockPgpKeys.mockResolvedValue({ unlocked: 1, key_ids: ['key-1'] });
    const { wrapper } = await renderWithKey(pgpKey());
    const unlock = wrapper.findAll('.key-card-actions button').find((button) => button.text() === 'Unlock');
    await unlock!.trigger('click');
    await vi.waitFor(() => expect(messages.reloadPgpMessages).toHaveBeenCalledOnce());
  });

  it('puts existing keys before import and generation and omits plugin internals', async () => {
    const { wrapper } = await renderWithKey(pgpKey({ is_unlocked: true }));
    const text = wrapper.text();
    expect(text.indexOf('Stored keys')).toBeLessThan(text.indexOf('Import keys'));
    expect(text).not.toContain('read_threads');
    expect(text).not.toContain('Webhooks');
  });
});


describe('PgpKeysSettings without the plugin runtime', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    backend.backendListPgpKeys.mockResolvedValue([pgpKey()]);
  });

  it('lists, imports and generates keys without asking for any plugin', async () => {
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.find('.key-card').exists()).toBe(true));
    expect(wrapper.text()).toContain('Import keys');
    expect(wrapper.text()).toContain('Generate');
    expect(wrapper.text()).not.toContain('plugin');
  });
});

describe('PgpKeysSettings export and signing defaults', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    backend.backendListPgpKeys.mockResolvedValue([pgpKey({ id: 'key-1', user_ids: ['Alex <Alex@example.com>'], mailboxes: ['alex@example.com'] })]);
    backend.backendListPgpSenderIdentities.mockResolvedValue([{ address: 'Alex@Example.com', identity: 'alex@example.com' }]);
  });

  it('saves the public key to the path the backend dialog granted', async () => {
    backend.backendChooseSavePath.mockResolvedValue('/granted/key.asc');
    backend.backendExportPgpPublicKey.mockResolvedValue('-----BEGIN PGP PUBLIC KEY BLOCK-----');
    const { wrapper } = await renderWithKey(pgpKey());
    const save = wrapper.findAll('.key-card-actions button').find((button) => button.text() === 'Save public key');
    await save!.trigger('click');
    await vi.waitFor(() => expect(backend.backendExportPgpPublicKey).toHaveBeenCalledWith('key-1', '/granted/key.asc'));
  });

  it('writes nothing when the save dialog is cancelled', async () => {
    backend.backendChooseSavePath.mockResolvedValue(null);
    const { wrapper } = await renderWithKey(pgpKey());
    const save = wrapper.findAll('.key-card-actions button').find((button) => button.text() === 'Save public key');
    await save!.trigger('click');
    await vi.waitFor(() => expect(backend.backendChooseSavePath).toHaveBeenCalled());
    expect(backend.backendExportPgpPublicKey).not.toHaveBeenCalled();
  });

  it('offers a signing key per own address and stores the choice', async () => {
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.find('.default-key-row select').exists()).toBe(true));
    await wrapper.find('.default-key-row select').setValue('key-1');
    await vi.waitFor(() => expect(backend.backendSetDefaultPgpKey).toHaveBeenCalledWith('alex@example.com', 'key-1'));
  });
});

describe('PgpKeysSettings identity and recovery', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    backend.backendListDefaultPgpKeys.mockResolvedValue([]);
    backend.backendListPgpSenderIdentities.mockResolvedValue([{ address: 'old@example.org', identity: 'old@example.org' }]);
  });

  it('offers a signing-only key as a default', async () => {
    backend.backendListPgpSenderIdentities.mockResolvedValue([{ address: 'alex@example.com', identity: 'alex@example.com' }]);
    backend.backendListPgpKeys.mockResolvedValue([
      pgpKey({ user_ids: ['Alex <alex@example.com>'], mailboxes: ['alex@example.com'], can_encrypt: false, can_sign: true }),
    ]);
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.findAll('.default-key-row option')).toHaveLength(2));
  });

  it('does not offer a key whose quoted display name merely contains the address', async () => {
    backend.backendListPgpKeys.mockResolvedValue([
      pgpKey({ user_ids: ['"Old <old@example.org>" <new@example.org>'], mailboxes: ['new@example.org'] }),
    ]);
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.find('.key-card').exists()).toBe(true));
    expect(wrapper.find('.default-key-row').exists()).toBe(false);
  });

  it('does not offer an expired key or one that cannot sign', async () => {
    backend.backendListPgpKeys.mockResolvedValue([
      pgpKey({ id: 'a', user_ids: ['Old <old@example.org>'], mailboxes: ['old@example.org'], is_expired: true }),
      pgpKey({ id: 'b', fingerprint: 'B'.repeat(40), user_ids: ['Old <old@example.org>'], mailboxes: ['old@example.org'], can_sign: false }),
    ]);
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.findAll('.key-card')).toHaveLength(2));
    expect(wrapper.find('.default-key-row').exists()).toBe(false);
  });

  it('keeps the choices locked while the defaults are unreadable and retries on Refresh', async () => {
    backend.backendListPgpKeys.mockResolvedValue([pgpKey({ user_ids: ['Old <old@example.org>'], mailboxes: ['old@example.org'] })]);
    backend.backendListDefaultPgpKeys.mockRejectedValueOnce(new Error('db busy'));
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.text()).toContain('could not be read'));
    expect(wrapper.find('.default-key-row select').exists()).toBe(false);

    await wrapper.findAll('button').find((button) => button.text() === 'Refresh')!.trigger('click');
    await vi.waitFor(() => expect(wrapper.find('.default-key-row select').exists()).toBe(true));
    expect(wrapper.text()).not.toContain('could not be read');
  });

  it('opens the passphrase field when a key without a stored passphrase is rejected', async () => {
    backend.backendListPgpKeys.mockResolvedValue([pgpKey({ has_passphrase: false })]);
    backend.backendErrorKey.mockReturnValue('backend.errors.pgpStoredPassphraseRejected' as never);
    backend.backendUnlockPgpKeys.mockRejectedValue(new Error('rejected'));
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.find('.key-card').exists()).toBe(true));
    await wrapper.findAll('.key-card-actions button').find((button) => button.text() === 'Unlock')!.trigger('click');
    await vi.waitFor(() => expect(wrapper.find('.unlock-editor input').exists()).toBe(true));
    backend.backendErrorKey.mockReturnValue(null as never);
  });

  it('lists a key under an own address that differs only in IDN spelling, using backend mailboxes', async () => {
    backend.backendListPgpSenderIdentities.mockResolvedValue([{ address: 'alice@BÜCHER.example', identity: 'alice@xn--bcher-kva.example' }]);
    backend.backendListPgpKeys.mockResolvedValue([
      pgpKey({ user_ids: ['Alice <alice@bücher.example>'], mailboxes: ['alice@xn--bcher-kva.example'] }),
    ]);
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.find('.default-key-row select').exists()).toBe(true));
    expect(wrapper.find('.default-key-row .setting-label').text()).toBe('alice@xn--bcher-kva.example');
  });

  it('offers no key for an address that only appears in a comment of the user ID', async () => {
    backend.backendListPgpSenderIdentities.mockResolvedValue([{ address: 'old@example.org', identity: 'old@example.org' }]);
    backend.backendListPgpKeys.mockResolvedValue([
      pgpKey({ user_ids: ['Alice (previous <old@example.org>) <alice@example.org>'], mailboxes: ['alice@example.org'] }),
    ]);
    const wrapper = mount(PgpKeysSettings);
    await vi.waitFor(() => expect(wrapper.find('.key-card').exists()).toBe(true));
    expect(wrapper.find('.default-key-row').exists()).toBe(false);
  });
});
