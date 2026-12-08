import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendPgpKey } from '@/services/backend';

const backend = vi.hoisted(() => ({
  backendCommandsAvailable: vi.fn(() => true),
  backendListPgpKeys: vi.fn(),
  backendListDefaultPgpKeys: vi.fn(),
  backendListPgpSenderIdentities: vi.fn(),
  backendResolvePgpIdentities: vi.fn(),
  backendPgpEngineStatus: vi.fn(async () => ({ available: true })),
}));
vi.mock('@/services/backend', () => backend);

import { usePgpStore } from './pgp';

describe('PGP recipient matching', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
  });

  function publicKey(id: string, mailboxes: string[], overrides: Partial<BackendPgpKey> = {}): BackendPgpKey {
    return {
      id, label: id, key_type: 'public', fingerprint: id, user_ids: mailboxes.map((m) => `<${m}>`),
      mailboxes, has_passphrase: false, is_unlocked: false, is_expired: false,
      can_encrypt: true, can_sign: false, created_at: '', updated_at: '', ...overrides,
    };
  }

  it('compares the backend identity of the recipient with the key mailboxes, exactly', () => {
    const store = usePgpStore();
    store.keys = [publicKey('alice', ['alice@example.com']), publicKey('umlaut', ['Älice@example.com'])];
    store.recipientIdentities = {
      'ALICE@example.com': 'alice@example.com',
      'älice@example.com': 'älice@example.com',
    };

    expect(store.hasKeyFor('ALICE@example.com')).toBe(true);
    expect(store.hasKeyFor('älice@example.com')).toBe(false);
    // Not resolved yet: no key counts.
    expect(store.hasKeyFor('carol@example.com')).toBe(false);
  });

  it('never picks Alice\'s key for Bob because her user ID mentions him', () => {
    const store = usePgpStore();
    // `mailboxes` is what the backend derived from "Alice (cc <bob@example.org>) <alice@example.org>".
    store.keys = [publicKey('alice', ['alice@example.org'])];
    store.recipientIdentities = { 'bob@example.org': 'bob@example.org', 'alice@example.org': 'alice@example.org' };
    expect(store.hasKeyFor('bob@example.org')).toBe(false);
    expect(store.hasKeyFor('alice@example.org')).toBe(true);
  });

  it('does not offer expired or signing-only keys for encryption', () => {
    const store = usePgpStore();
    store.keys = [
      publicKey('expired', ['alice@example.com'], { is_expired: true }),
      publicKey('signing', ['bob@example.com'], { can_encrypt: false, can_sign: true }),
    ];
    store.recipientIdentities = { 'alice@example.com': 'alice@example.com', 'bob@example.com': 'bob@example.com' };

    expect(store.hasKeyFor('alice@example.com')).toBe(false);
    expect(store.hasKeyFor('bob@example.com')).toBe(false);
  });

  it('asks the backend once for addresses it has not resolved', async () => {
    backend.backendResolvePgpIdentities.mockResolvedValue([{ address: 'a@x.org', identity: 'a@x.org' }]);
    const store = usePgpStore();
    await store.resolveIdentities(['a@x.org', ' a@x.org ', 'junk']);
    await store.resolveIdentities(['a@x.org', 'junk']);
    expect(backend.backendResolvePgpIdentities).toHaveBeenCalledTimes(1);
    expect(backend.backendResolvePgpIdentities).toHaveBeenCalledWith(['a@x.org', 'junk']);
    expect(store.recipientIdentities).toEqual({ 'a@x.org': 'a@x.org', junk: '' });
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
    backend.backendListPgpSenderIdentities.mockResolvedValue([]);
  });

  /** `senders` maps a configured address to the identity the backend reports for it. */
  async function storeWith(
    keys: BackendPgpKey[],
    senders: Record<string, string>,
    defaults: Array<{ address: string; key_id: string }> = [],
  ) {
    backend.backendListPgpKeys.mockResolvedValue(keys);
    backend.backendListDefaultPgpKeys.mockResolvedValue(defaults);
    backend.backendListPgpSenderIdentities.mockResolvedValue(
      Object.entries(senders).map(([address, identity]) => ({ address, identity })),
    );
    const store = usePgpStore();
    await store.load();
    return store;
  }

  it('never signs with another identity\'s key', async () => {
    const store = await storeWith(
      [privateKey('alice', ['alice@example.org'])],
      { 'alice@example.org': 'alice@example.org', 'bob@example.org': 'bob@example.org' },
    );
    expect(store.signingKeyFor('alice@example.org')?.id).toBe('alice');
    expect(store.signingChoice('bob@example.org')).toEqual({ key: null, reason: 'no-key' });
  });

  it('uses the chosen key for each of two identities', async () => {
    const store = await storeWith(
      [privateKey('a1', ['a@example.org']), privateKey('a2', ['a@example.org']), privateKey('b', ['b@example.org'])],
      { 'a@example.org': 'a@example.org', 'b@example.org': 'b@example.org' },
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
      { 'a@example.org': 'a@example.org' },
      [{ address: 'a@example.org', key_id: 'old' }],
    );
    expect(store.signingKeyFor('a@example.org')?.id).toBe('ok');
    store.keys = store.keys.filter((key) => key.id !== 'ok');
    expect(store.signingChoice('a@example.org')).toEqual({ key: null, reason: 'locked' });
  });

  it('compares backend identities as plain strings and never normalizes', async () => {
    // The backend dropped the address inside the comment; it lowercased everything
    // and kept `127.1` and the unquoted local part as they are.
    const store = await storeWith(
      [privateKey('commented', ['alice@example.org']), privateKey('ip', ['alice@127.1'])],
      {
        'Alice@Example.ORG': 'alice@example.org',
        '"Alice"@127.1': 'alice@127.1',
        'old@example.org': 'old@example.org',
        'alice@bücher.example': 'alice@xn--bcher-kva.example',
      },
    );
    expect(store.signingKeyFor('Alice@Example.ORG')?.id).toBe('commented');
    expect(store.signingKeyFor('"Alice"@127.1')?.id).toBe('ip');
    expect(store.signingKeyFor('old@example.org')).toBeNull();
    // An address the backend did not list has no identity, so no key.
    expect(store.signingChoice('alice@example.org')).toEqual({ key: null, reason: 'no-key' });
    // An identity the keys do not carry in the same form never matches.
    expect(store.signingKeyFor('alice@bücher.example')).toBeNull();
  });

  it('accepts a signing-only key', async () => {
    const store = await storeWith(
      [privateKey('s', ['s@example.org'], { can_encrypt: false })],
      { 's@example.org': 's@example.org' },
    );
    expect(store.signingKeyFor('s@example.org')?.id).toBe('s');
  });

  it.each([
    ['defaults', () => backend.backendListDefaultPgpKeys],
    ['senders', () => backend.backendListPgpSenderIdentities],
    ['keys', () => backend.backendListPgpKeys],
  ])('does not sign from a stale cache when the %s read fails, and recovers on reload', async (_name, read) => {
    const store = await storeWith([privateKey('a', ['a@example.org'])], { 'a@example.org': 'a@example.org' });
    expect(store.signingKeyFor('a@example.org')?.id).toBe('a');

    read().mockRejectedValueOnce(new Error('busy'));
    await store.load();
    expect(store.unreadable).toBe(true);
    expect(store.signingChoice('a@example.org')).toEqual({ key: null, reason: 'preference-unknown' });

    await store.load();
    expect(store.unreadable).toBe(false);
    expect(store.signingKeyFor('a@example.org')?.id).toBe('a');
  });
});
