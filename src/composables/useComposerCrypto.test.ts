import { nextTick, ref, type Ref } from 'vue';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendPgpKey, BackendSmimeCert } from '@/services/backend';
import { usePgpStore } from '@/stores/pgp';
import { useSmimeStore } from '@/stores/smime';
import { useComposerCrypto, type ComposerCryptoTranslator } from './useComposerCrypto';

const sender = 'sender@example.com';
const recipient = 'recipient@example.com';

function translate(key: string, params?: Record<string, string | number>): string {
  return params?.recipients ? `${key}:${params.recipients}` : key;
}

function certificate(overrides: Partial<BackendSmimeCert> = {}): BackendSmimeCert {
  return {
    id: 'cert-1',
    label: 'Test certificate',
    cert_type: 'public',
    fingerprint: 'fingerprint',
    subject_email: recipient,
    mailboxes: [recipient],
    subject_cn: null,
    issuer_cn: null,
    not_before: null,
    not_after: null,
    has_passphrase: false,
    is_unlocked: true,
    created_at: '',
    updated_at: '',
    ...overrides,
  };
}

function pgpKey(overrides: Partial<BackendPgpKey> = {}): BackendPgpKey {
  return {
    id: 'key-1',
    label: 'Test key',
    key_type: 'public',
    fingerprint: 'fingerprint',
    user_ids: [`Recipient <${recipient}>`],
    mailboxes: [recipient],
    has_passphrase: false,
    is_unlocked: false,
    is_expired: false,
    can_encrypt: true,
    can_sign: true,
    created_at: '',
    updated_at: '',
    ...overrides,
  };
}

interface Harness {
  to: Ref<string[]>;
  cc: Ref<string[]>;
  bcc: Ref<string[]>;
  fromAddress: Ref<string>;
  policy: ReturnType<typeof useComposerCrypto>;
}

function createHarness(): Harness {
  const to = ref<string[]>([]);
  const cc = ref<string[]>([]);
  const bcc = ref<string[]>([]);
  const fromAddress = ref(sender);
  // The backend reports these identities; the composable only compares strings.
  useSmimeStore().loaded = true;
  const pgp = usePgpStore();
  pgp.senderIdentities = { [sender]: sender, 'other@example.com': 'other@example.com' };
  pgp.recipientIdentities = { [recipient]: recipient, 'bob@example.com': 'bob@example.com' };
  return {
    to,
    cc,
    bcc,
    fromAddress,
    policy: useComposerCrypto({ to, cc, bcc, fromAddress, t: translate as ComposerCryptoTranslator }),
  };
}

describe('useComposerCrypto', () => {
  beforeEach(() => setActivePinia(createPinia()));

  it('keeps the selected security method mutually exclusive and resets its controls', async () => {
    const smime = useSmimeStore();
    const pgp = usePgpStore();
    smime.certs = [
      certificate({ id: 'sender-cert', cert_type: 'private', subject_email: sender, mailboxes: [sender] }),
      certificate(),
    ];
    pgp.engine = {
      available: true,
      engine: 'native',
      can_decrypt: true,
      can_sign: true,
      can_encrypt: true,
    };
    pgp.keys = [
      pgpKey({ key_type: 'private', is_unlocked: true, user_ids: [`Sender <${sender}>`], mailboxes: [sender] }),
      pgpKey(),
    ];

    const { policy, to, fromAddress } = createHarness();
    to.value = [recipient];
    fromAddress.value = sender;

    policy.cryptoMethod.value = 'smime';
    await nextTick();
    policy.cryptoSign.value = true;
    policy.cryptoEncrypt.value = true;
    expect(policy.smimeSignCertId.value).toBe('sender-cert');
    expect(policy.smimeEncrypt.value).toBe(true);

    policy.cryptoMethod.value = 'pgp';
    await nextTick();
    expect(policy.smimeSignCertId.value).toBeNull();
    expect(policy.smimeEncrypt.value).toBe(false);
    expect(policy.pgpSignKeyId.value).toBeNull();
    expect(policy.pgpEncrypt.value).toBe(false);

    policy.cryptoSign.value = true;
    policy.cryptoEncrypt.value = true;
    expect(policy.pgpSignKeyId.value).toBe('key-1');
    expect(policy.pgpEncrypt.value).toBe(true);

    policy.cryptoMethod.value = 'none';
    await nextTick();
    expect(policy.cryptoSign.value).toBe(false);
    expect(policy.cryptoEncrypt.value).toBe(false);
    expect(policy.pgpSignKeyId.value).toBeNull();
    expect(policy.pgpEncrypt.value).toBe(false);
  });

  it('gates S/MIME controls on sender certificate and every recipient certificate', async () => {
    const smime = useSmimeStore();
    const { policy, to } = createHarness();
    policy.cryptoMethod.value = 'smime';
    await nextTick();

    expect(policy.canSignSelected.value).toBe(false);
    expect(policy.canEncryptSelected.value).toBe(false);
    expect(policy.cryptoHint.value).toContain('compose.crypto.noSmimeCertificate');
    expect(policy.cryptoHint.value).toContain('compose.crypto.addRecipientsFirst');

    smime.certs = [certificate({ id: 'sender-cert', cert_type: 'private', subject_email: sender, mailboxes: [sender] })];
    to.value = [recipient];
    await nextTick();
    expect(policy.canSignSelected.value).toBe(true);
    expect(policy.canEncryptSelected.value).toBe(false);
    expect(policy.cryptoHint.value).toContain('compose.crypto.missingSmimeCertificates:recipient@example.com');
    policy.cryptoEncrypt.value = true;
    expect(policy.cryptoEncrypt.value).toBe(false);

    smime.certs = [...smime.certs, certificate()];
    await nextTick();
    expect(policy.canEncryptSelected.value).toBe(true);
    policy.cryptoSign.value = true;
    policy.cryptoEncrypt.value = true;
    expect(policy.smimeSignCertId.value).toBe('sender-cert');
    expect(policy.smimeEncrypt.value).toBe(true);

    to.value = [];
    await nextTick();
    expect(policy.canEncryptSelected.value).toBe(false);
    expect(policy.smimeEncrypt.value).toBe(false);
  });

  it('matches certificates by backend identity and keeps encryption while one is pending', async () => {
    const smime = useSmimeStore();
    const pgp = usePgpStore();
    smime.certs = [certificate({ subject_email: 'first@example.com', mailboxes: ['first@example.com', recipient] })];
    const { policy, to } = createHarness();
    policy.cryptoMethod.value = 'smime';
    to.value = [recipient];
    await nextTick();
    policy.cryptoEncrypt.value = true;
    expect(policy.cryptoEncrypt.value).toBe(true);

    const typed = 'Recipient <Recipient@Example.com>';
    to.value = [recipient, typed];
    await nextTick();
    expect(policy.canEncryptSelected.value).toBe(false);
    expect(policy.cryptoEncrypt.value).toBe(true);

    pgp.recipientIdentities = { ...pgp.recipientIdentities, [typed]: recipient };
    await nextTick();
    expect(policy.canEncryptSelected.value).toBe(true);

    to.value = [recipient, 'bob@example.com'];
    await nextTick();
    expect(policy.cryptoEncrypt.value).toBe(false);
  });

  it('keeps a restored S/MIME choice while certificates and identities arrive', async () => {
    const smime = useSmimeStore();
    const pgp = usePgpStore();
    const { policy, to, fromAddress } = createHarness();
    smime.loaded = false;
    pgp.senderIdentities = {};
    pgp.recipientIdentities = {};
    policy.cryptoMethod.value = 'smime';
    await nextTick();
    to.value = [recipient];
    fromAddress.value = sender;
    policy.smimeSignCertId.value = 'sender-cert';
    policy.smimeEncrypt.value = true;
    await nextTick();

    pgp.recipientIdentities = { [sender]: sender, [recipient]: recipient };
    await nextTick();
    expect(policy.smimeSignCertId.value).toBe('sender-cert');
    expect(policy.smimeEncrypt.value).toBe(true);

    smime.certs = [
      certificate({ id: 'sender-cert', cert_type: 'private', subject_email: sender, mailboxes: [sender] }),
      certificate(),
    ];
    expect(policy.signingBlocked.value).toBe(true);
    smime.loaded = true;
    await nextTick();
    expect(policy.smimeSignCertId.value).toBe('sender-cert');
    expect(policy.smimeEncrypt.value).toBe(true);
    expect(policy.signingBlocked.value).toBe(false);

    // A sender that resolves later without a certificate drops the signature.
    fromAddress.value = 'new@example.com';
    await nextTick();
    pgp.recipientIdentities = { ...pgp.recipientIdentities, 'new@example.com': 'new@example.com' };
    await nextTick();
    expect(policy.smimeSignCertId.value).toBeNull();
  });

  it('holds Send while a new sender is looked up, then drops the old signature', async () => {
    const smime = useSmimeStore();
    const pgp = usePgpStore();
    smime.certs = [certificate({ id: 'sender-cert', cert_type: 'private', subject_email: sender, mailboxes: [sender] })];
    const { policy, fromAddress } = createHarness();
    policy.cryptoMethod.value = 'smime';
    await nextTick();
    policy.cryptoSign.value = true;
    expect(policy.signingBlocked.value).toBe(false);

    // Blocked in the same tick as the change, before any watcher has run.
    fromAddress.value = 'new@example.com';
    expect(policy.signingBlocked.value).toBe(true);
    await nextTick();
    expect(policy.smimeSignCertId.value).toBe('sender-cert');
    expect(policy.signingBlocked.value).toBe(true);
    expect(policy.cryptoHint.value).toContain('compose.crypto.smimeSignerPending');

    pgp.recipientIdentities = { ...pgp.recipientIdentities, 'new@example.com': 'new@example.com' };
    await nextTick();
    expect(policy.smimeSignCertId.value).toBeNull();
    expect(policy.signingBlocked.value).toBe(false);
  });

  it('drops a restored certificate that does not name the sender', async () => {
    const smime = useSmimeStore();
    smime.certs = [certificate({ id: 'foreign-cert', cert_type: 'private', mailboxes: [recipient] })];
    const { policy } = createHarness();
    policy.cryptoMethod.value = 'smime';
    await nextTick();

    policy.smimeSignCertId.value = 'foreign-cert'; // as a restored draft sets it
    expect(policy.signingBlocked.value).toBe(true);
    await nextTick();
    expect(policy.smimeSignCertId.value).toBeNull();
  });

  it('gates PGP controls on an available engine, unlocked signing key, and recipient keys', async () => {
    const pgp = usePgpStore();
    const { policy, to } = createHarness();
    pgp.engine = {
      available: true,
      engine: 'native',
      can_decrypt: true,
      can_sign: true,
      can_encrypt: true,
    };
    pgp.keys = [pgpKey({ key_type: 'private', is_unlocked: true, user_ids: [`Sender <${sender}>`], mailboxes: [sender] })];
    policy.cryptoMethod.value = 'pgp';
    await nextTick();

    to.value = [recipient];
    await nextTick();
    expect(policy.canSignSelected.value).toBe(true);
    expect(policy.canEncryptSelected.value).toBe(false);
    expect(policy.cryptoHint.value).toContain('compose.crypto.missingPgpKeys:recipient@example.com');

    pgp.keys = [...pgp.keys, pgpKey()];
    await nextTick();
    expect(policy.canEncryptSelected.value).toBe(true);
    policy.cryptoSign.value = true;
    policy.cryptoEncrypt.value = true;
    expect(policy.pgpSignKeyId.value).toBe('key-1');
    expect(policy.pgpEncrypt.value).toBe(true);

    pgp.engine = { ...pgp.engine, available: false };
    await nextTick();
    expect(policy.canEncryptSelected.value).toBe(false);
    expect(policy.cryptoEncrypt.value).toBe(false);
    expect(policy.cryptoOptions.value.find((option) => option.value === 'pgp')?.disabled).toBe(true);
  });

  it('offers disabled PGP with an unavailable engine and clears a vanished signing certificate', async () => {
    const smime = useSmimeStore();
    const { policy, fromAddress } = createHarness();
    smime.certs = [certificate({ id: 'sender-cert', cert_type: 'private', subject_email: sender, mailboxes: [sender] })];
    policy.cryptoMethod.value = 'smime';
    await nextTick();
    policy.cryptoSign.value = true;
    expect(policy.smimeSignCertId.value).toBe('sender-cert');

    smime.certs = [];
    fromAddress.value = 'other@example.com';
    await nextTick();
    expect(policy.canSignSelected.value).toBe(false);
    expect(policy.cryptoSign.value).toBe(false);
    expect(policy.smimeSignCertId.value).toBeNull();
    expect(policy.cryptoOptions.value.find((option) => option.value === 'pgp')?.disabled).toBe(true);
  });

  it('drops the PGP signature when the sender changes to an identity without a key, and says why', async () => {
    const pgp = usePgpStore();
    pgp.engine = { available: true, engine: 'native', can_decrypt: true, can_sign: true, can_encrypt: true };
    pgp.keys = [pgpKey({ key_type: 'private', is_unlocked: true, user_ids: [`Sender <${sender}>`], mailboxes: [sender] })];
    const { policy, fromAddress } = createHarness();
    fromAddress.value = sender;
    policy.cryptoMethod.value = 'pgp';
    await nextTick();
    policy.cryptoSign.value = true;
    expect(policy.pgpSignKeyId.value).toBe('key-1');

    fromAddress.value = 'other@example.com';
    await nextTick();
    expect(policy.pgpSignKeyId.value).toBeNull();
    expect(policy.canSignSelected.value).toBe(false);
    expect(policy.cryptoHint.value).toContain('compose.crypto.noPgpKey');
  });

  it('explains a locked key and an unreadable preference instead of picking another key', async () => {
    const pgp = usePgpStore();
    pgp.engine = { available: true, engine: 'native', can_decrypt: true, can_sign: true, can_encrypt: true };
    pgp.keys = [pgpKey({ key_type: 'private', is_unlocked: false, user_ids: [`Sender <${sender}>`], mailboxes: [sender] })];
    const { policy, fromAddress } = createHarness();
    fromAddress.value = sender;
    policy.cryptoMethod.value = 'pgp';
    await nextTick();
    expect(policy.cryptoHint.value).toContain('compose.crypto.pgpKeyLocked');

    pgp.keys = [pgpKey({ key_type: 'private', is_unlocked: true, user_ids: [`Sender <${sender}>`], mailboxes: [sender] })];
    pgp.defaultsFailed = true;
    await nextTick();
    expect(policy.canSignSelected.value).toBe(false);
    expect(policy.cryptoHint.value).toContain('compose.crypto.pgpPreferenceUnknown');
  });

  it('rejects its load when the PGP keys cannot be read, so the composer offers its retry', async () => {
    const pgp = usePgpStore();
    const { policy } = createHarness();
    pgp.keysFailed = true;
    const loading = vi.spyOn(pgp, 'load').mockResolvedValue(undefined);
    vi.spyOn(useSmimeStore(), 'load').mockResolvedValue(undefined);
    await expect(policy.load()).rejects.toThrow('compose.crypto.pgpPreferenceUnknown');
    pgp.keysFailed = false;
    await expect(policy.load()).resolves.toBeDefined();
    loading.mockRestore();
  });

  it('never counts a key that only mentions a recipient in a comment', async () => {
    const pgp = usePgpStore();
    pgp.engine = { available: true, engine: 'native', can_decrypt: true, can_sign: true, can_encrypt: true };
    // The backend derived `mailboxes` from "Alice (cc <bob@example.com>) <recipient@example.com>".
    pgp.keys = [pgpKey({ user_ids: ['Alice (cc <bob@example.com>) <recipient@example.com>'], mailboxes: [recipient] })];
    const { policy, to } = createHarness();
    policy.cryptoMethod.value = 'pgp';
    to.value = ['bob@example.com'];
    await nextTick();
    expect(policy.canEncryptSelected.value).toBe(false);
    expect(policy.cryptoHint.value).toContain('compose.crypto.missingPgpKeys:bob@example.com');
    to.value = [recipient];
    await nextTick();
    expect(pgp.hasKeyFor(recipient)).toBe(true);
  });

  it('keeps a restored signing choice while the keys are unreadable, and blocks sending', async () => {
    const pgp = usePgpStore();
    pgp.engine = { available: true, engine: 'native', can_decrypt: true, can_sign: true, can_encrypt: true };
    pgp.keys = [pgpKey({ key_type: 'private', is_unlocked: true, user_ids: [`Sender <${sender}>`], mailboxes: [sender] })];
    const { policy, fromAddress } = createHarness();
    fromAddress.value = sender;
    policy.cryptoMethod.value = 'pgp';
    await nextTick();
    pgp.keysFailed = true;
    policy.pgpSignKeyId.value = 'key-1'; // as a restored draft sets it
    await nextTick();
    expect(policy.pgpSignKeyId.value).toBe('key-1');
    expect(policy.signingBlocked.value).toBe(true);

    pgp.keysFailed = false;
    await nextTick();
    expect(policy.pgpSignKeyId.value).toBe('key-1');
    expect(policy.signingBlocked.value).toBe(false);

    // Turning signing off also lifts the block.
    pgp.keysFailed = true;
    policy.pgpSignKeyId.value = null;
    expect(policy.signingBlocked.value).toBe(false);
  });
});
