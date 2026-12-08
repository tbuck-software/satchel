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
      mailboxes: [],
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
        is_expired: true, can_encrypt: true, can_sign: false, mailboxes: [], created_at: '', updated_at: '',
      },
      {
        id: 'signing', label: 'Signing', key_type: 'public', fingerprint: '2',
        user_ids: ['Bob <bob@example.com>'], has_passphrase: false, is_unlocked: false,
        is_expired: false, can_encrypt: false, can_sign: false, mailboxes: [], created_at: '', updated_at: '',
      },
    ];

    expect(store.hasKeyFor('alice@example.com')).toBe(false);
    expect(store.hasKeyFor('bob@example.com')).toBe(false);
  });
});

function privateKey(id: string, mailboxes: string[], overrides: Partial<BackendPgpKey> = {}): BackendPgpKey {
  return {
    id, label: id, key_type: 'private', fingerprint: id, user_ids: mailboxes.map((mailbox) => `<${mailbox}>`),
    mailboxes, has_passphrase: false,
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
    const store = await storeWith([privateKey('alice', ['alice@example.org'])]);
    expect(store.signingKeyFor('alice@example.org')?.id).toBe('alice');
    expect(store.signingChoice('bob@example.org')).toEqual({ key: null, reason: 'no-key' });
  });

  it('uses the chosen key for each of two identities', async () => {
    const store = await storeWith(
      [privateKey('a1', ['a@example.org']), privateKey('a2', ['a@example.org']), privateKey('b', ['b@example.org'])],
      [{ address: 'a@example.org', key_id: 'a2' }, { address: 'b@example.org', key_id: 'b' }],
    );
    expect(store.signingKeyFor('a@example.org')?.id).toBe('a2');
    expect(store.signingKeyFor('b@example.org')?.id).toBe('b');
  });

  it('skips an expired default and a locked one for another unlocked key of the same sender', async () => {
    const store = await storeWith(
      [
        privateKey('old', ['a@example.org'], { is_expired: true }),
        privateKey('locked', ['a@example.org'], { is_unlocked: false }),
        privateKey('ok', ['a@example.org']),
      ],
      [{ address: 'a@example.org', key_id: 'old' }],
    );
    expect(store.signingKeyFor('a@example.org')?.id).toBe('ok');
    store.keys = store.keys.filter((key) => key.id !== 'ok');
    expect(store.signingChoice('a@example.org')).toEqual({ key: null, reason: 'locked' });
  });

  it('compares the sender with the backend mailboxes exactly', async () => {
    // The backend dropped the address inside the comment and the quoted name.
    const store = await storeWith([
      privateKey('commented', ['alice@example.org']),
      privateKey('quoted', ['new@example.org']),
      privateKey('anna', ['Anna@example.org']),
    ]);
    expect(store.signingKeyFor('old@example.org')).toBeNull();
    expect(store.signingKeyFor('ops@example.org')).toBeNull();
    expect(store.signingKeyFor('alice@example.org')?.id).toBe('commented');
    expect(store.signingKeyFor('new@example.org')?.id).toBe('quoted');
    expect(store.signingKeyFor('anna@example.org')).toBeNull();
    expect(store.signingKeyFor('Anna@EXAMPLE.org')?.id).toBe('anna');
  });

  it('treats unicode, punycode and upper-case domains as one sender', async () => {
    const store = await storeWith(
      [privateKey('idn', ['alice@xn--bcher-kva.example'])],
      [{ address: 'alice@xn--bcher-kva.example', key_id: 'idn' }],
    );
    for (const address of ['alice@bücher.example', 'alice@BÜCHER.example', 'alice@xn--bcher-kva.example']) {
      expect(store.signingKeyFor(address)?.id).toBe('idn');
    }
  });

  it('accepts a signing-only key', async () => {
    const store = await storeWith([privateKey('s', ['s@example.org'], { can_encrypt: false })]);
    expect(store.signingKeyFor('s@example.org')?.id).toBe('s');
  });

  it('pauses signing while the preference cannot be read and recovers on reload', async () => {
    backend.backendListPgpKeys.mockResolvedValue([privateKey('a', ['a@example.org'])]);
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

  it('does not sign from a stale key cache when the key list can no longer be read', async () => {
    const store = await storeWith([privateKey('a', ['a@example.org'])]);
    expect(store.signingKeyFor('a@example.org')?.id).toBe('a');

    backend.backendListPgpKeys.mockRejectedValueOnce(new Error('busy'));
    await store.load();
    expect(store.keys).toHaveLength(1);
    expect(store.keysFailed).toBe(true);
    expect(store.signingChoice('a@example.org')).toEqual({ key: null, reason: 'preference-unknown' });

    await store.load();
    expect(store.keysFailed).toBe(false);
    expect(store.signingKeyFor('a@example.org')?.id).toBe('a');
  });
});
