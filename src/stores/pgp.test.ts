import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendPgpKey } from '@/services/backend';

const backend = vi.hoisted(() => ({
  backendCommandsAvailable: vi.fn(() => true),
  backendListPgpKeys: vi.fn(),
  backendListDefaultPgpKeys: vi.fn(),
  backendPgpEngineStatus: vi.fn(async () => ({ available: true })),
}));
vi.mock('@/services/backend', () => backend);

import { usePgpStore } from './pgp';

describe('PGP recipient matching', () => {
  beforeEach(() => setActivePinia(createPinia()));

  it('matches Rust ASCII lowercase semantics', () => {
    const store = usePgpStore();
    store.keys = [{
      id: 'alice',
      label: 'Alice',
      key_type: 'public',
      fingerprint: '1234',
      user_ids: ['Alice <ALICE@EXAMPLE.COM>', 'Älice <ÄLICE@EXAMPLE.COM>'],
      has_passphrase: false,
      is_unlocked: false,
      is_expired: false,
      can_encrypt: true,
      can_sign: false,
      created_at: '2026-08-29T00:00:00Z',
      updated_at: '2026-08-29T00:00:00Z',
    }];

    expect(store.hasKeyFor('alice@example.com')).toBe(true);
    expect(store.hasKeyFor('älice@example.com')).toBe(false);
  });

  it('does not offer expired or signing-only keys for encryption', () => {
    const store = usePgpStore();
    store.keys = [
      {
        id: 'expired', label: 'Expired', key_type: 'public', fingerprint: '1',
        user_ids: ['Alice <alice@example.com>'], has_passphrase: false, is_unlocked: false,
        is_expired: true, can_encrypt: true, can_sign: false, created_at: '', updated_at: '',
      },
      {
        id: 'signing', label: 'Signing', key_type: 'public', fingerprint: '2',
        user_ids: ['Bob <bob@example.com>'], has_passphrase: false, is_unlocked: false,
        is_expired: false, can_encrypt: false, can_sign: false, created_at: '', updated_at: '',
      },
    ];

    expect(store.hasKeyFor('alice@example.com')).toBe(false);
    expect(store.hasKeyFor('bob@example.com')).toBe(false);
  });
});

function privateKey(id: string, uid: string, overrides: Partial<BackendPgpKey> = {}): BackendPgpKey {
  return {
    id, label: id, key_type: 'private', fingerprint: id, user_ids: [uid], has_passphrase: false,
    is_unlocked: true, is_expired: false, can_encrypt: true, can_sign: true,
    created_at: '', updated_at: '', ...overrides,
  };
}

describe('PGP signing key choice', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    backend.backendListDefaultPgpKeys.mockResolvedValue([]);
    backend.backendListPgpKeys.mockResolvedValue([]);
  });

  async function storeWith(keys: BackendPgpKey[], defaults: Array<{ address: string; key_id: string }> = []) {
    backend.backendListPgpKeys.mockResolvedValue(keys);
    backend.backendListDefaultPgpKeys.mockResolvedValue(defaults);
    const store = usePgpStore();
    await store.load();
    return store;
  }

  it('never signs with another identity\'s key', async () => {
    const store = await storeWith([privateKey('alice', 'Alice <alice@example.org>')]);
    expect(store.signingKeyFor('alice@example.org')?.id).toBe('alice');
    expect(store.signingChoice('bob@example.org')).toEqual({ key: null, reason: 'no-key' });
  });

  it('uses the chosen key for each of two identities', async () => {
    const store = await storeWith(
      [privateKey('a1', 'A <a@example.org>'), privateKey('a2', 'A <a@example.org>'), privateKey('b', 'B <b@example.org>')],
      [{ address: 'a@example.org', key_id: 'a2' }, { address: 'b@example.org', key_id: 'b' }],
    );
    expect(store.signingKeyFor('a@example.org')?.id).toBe('a2');
    expect(store.signingKeyFor('b@example.org')?.id).toBe('b');
  });

  it('skips an expired default and a locked one for another unlocked key of the same sender', async () => {
    const store = await storeWith(
      [
        privateKey('old', 'A <a@example.org>', { is_expired: true }),
        privateKey('locked', 'A <a@example.org>', { is_unlocked: false }),
        privateKey('ok', 'A <a@example.org>'),
      ],
      [{ address: 'a@example.org', key_id: 'old' }],
    );
    expect(store.signingKeyFor('a@example.org')?.id).toBe('ok');
    store.keys = store.keys.filter((key) => key.id !== 'ok');
    expect(store.signingChoice('a@example.org')).toEqual({ key: null, reason: 'locked' });
  });

  it('matches the verifier: a quoted name is no identity and local-part case counts', async () => {
    const store = await storeWith([
      privateKey('quoted', '"Old <old@example.org>" <new@example.org>'),
      privateKey('anna', 'Anna <Anna@example.org>'),
    ]);
    expect(store.signingKeyFor('old@example.org')).toBeNull();
    expect(store.signingKeyFor('new@example.org')?.id).toBe('quoted');
    expect(store.signingKeyFor('anna@example.org')).toBeNull();
    expect(store.signingKeyFor('Anna@EXAMPLE.org')?.id).toBe('anna');
  });

  it('accepts a signing-only key', async () => {
    const store = await storeWith([privateKey('s', 'S <s@example.org>', { can_encrypt: false })]);
    expect(store.signingKeyFor('s@example.org')?.id).toBe('s');
  });

  it('pauses signing while the preference cannot be read and recovers on reload', async () => {
    backend.backendListPgpKeys.mockResolvedValue([privateKey('a', 'A <a@example.org>')]);
    backend.backendListDefaultPgpKeys.mockRejectedValueOnce(new Error('busy'));
    const store = usePgpStore();
    await store.load();
    expect(store.defaultsFailed).toBe(true);
    expect(store.signingChoice('a@example.org')).toEqual({ key: null, reason: 'preference-unknown' });

    backend.backendListDefaultPgpKeys.mockResolvedValue([]);
    await store.load();
    expect(store.defaultsFailed).toBe(false);
    expect(store.signingKeyFor('a@example.org')?.id).toBe('a');
  });
});
