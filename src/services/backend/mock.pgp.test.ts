// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';

/** The mock answers key commands with the errors `pgp.rs` returns. */
describe('mock OpenPGP unlock', () => {
  beforeEach(() => {
    vi.resetModules();
  });

  it('rejects a wrong passphrase for the chat key as a mismatch', async () => {
    const { sendCommand } = await import('./mock');
    await expect(sendCommand('unlock_pgp_keys', { input: { key_id: 'pgp-own-chat', passphrase: 'wrong' } }))
      .rejects.toThrow('backend.errors.pgpPassphraseMismatch');
  });

  it('asks for a passphrase when a protected key has none stored', async () => {
    const { sendCommand } = await import('./mock');
    await sendCommand('import_pgp_keys', { input: {
      armored_bundle: '-----BEGIN PGP PRIVATE KEY BLOCK-----\nComment: uid=A <a@example.org>\nComment: passphrase=pw\n-----END PGP PRIVATE KEY BLOCK-----',
      label_prefix: null, passphrase: null,
    } });
    const [key] = await sendCommand<Array<{ id: string; has_passphrase: boolean }>>('list_pgp_keys');
    expect(key!.has_passphrase).toBe(false);
    await expect(sendCommand('unlock_pgp_keys', { input: { key_id: key!.id, passphrase: null } }))
      .rejects.toThrow('backend.errors.pgpStoredPassphraseRejected');
    await expect(sendCommand('unlock_pgp_keys', { input: { key_id: key!.id, passphrase: 'pw' } }))
      .resolves.toMatchObject({ unlocked: 1 });
  });
});
