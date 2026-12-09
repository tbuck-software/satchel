// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { certificateRejection } from '@/utils/certificateRejection';

beforeEach(() => {
  vi.resetModules();
  window.history.replaceState({}, '', '/');
});

async function load() {
  const [{ sendCommand }, certificates] = await Promise.all([import('./mock'), import('./mockCertificates')]);
  /** The rejection a command failed with, or null when it connected. */
  const refusal = async (command: string, payload: Record<string, unknown>) => {
    try {
      await sendCommand(command, payload);
      return null;
    } catch (error) {
      // As the UI reads it: bare, or wrapped as the `reason` of a failed check.
      const { params } = error as { params: { reason?: string } };
      return certificateRejection(JSON.stringify(error)) ?? certificateRejection(params.reason);
    }
  };
  return { sendCommand, refusal, ...certificates };
}

const imap = { protocol: 'imap', host: '127.0.0.1', port: 1143 };
const test = (setup: string) => ({
  input: { email: 'me@proton.test', setup_id: setup, config: { host: '127.0.0.1', port: 1143 } },
});

describe('mock certificate pinning', () => {
  it('confirms only what was refused, once, for the setup that met it', async () => {
    const { sendCommand, refusal } = await load();
    const rejection = (await refusal('test_imap_connection', test('one')))!;
    const input = { ...imap, setup_id: 'one', fingerprint: rejection.fingerprint, refusal_id: rejection.refusalId };

    for (const other of [{ setup_id: 'two' }, { port: 1025 }, { protocol: 'smtp' }]) {
      await expect(sendCommand('trust_local_certificate', { input: { ...input, ...other } }))
        .rejects.toThrow('tlsExceptionNoRejection');
    }
    await expect(sendCommand('trust_local_certificate', { input: { ...input, refusal_id: 'made-up' } }))
      .rejects.toThrow('tlsExceptionNoRejection');
    await sendCommand('trust_local_certificate', { input });
    await expect(sendCommand('trust_local_certificate', { input })).rejects.toThrow('tlsExceptionNoRejection');
    expect(await refusal('test_imap_connection', test('one'))).toBeNull();
    expect(await refusal('test_imap_connection', test('two'))).not.toBeNull();

    await sendCommand('discard_certificate_setup', { setupId: 'one' });
    expect(await refusal('test_imap_connection', test('one'))).not.toBeNull();
  });

  it('moves the setup pin to the new account, then undoes and removes like the backend', async () => {
    const { sendCommand, refusal, setMockLocalCertificate } = await load();
    const first = (await refusal('test_imap_connection', test('one')))!;
    await sendCommand('trust_local_certificate', { input: { ...imap, setup_id: 'one', fingerprint: first.fingerprint, refusal_id: first.refusalId } });
    const account = await sendCommand<{ id: string }>('add_account', {
      input: {
        display_name: 'Bridge', label: null, email: 'me@proton.test', provider: 'imap', setup_id: 'one',
        config: { imap: { host: '127.0.0.1', port: 1143 } },
      },
    });
    const listed = () => sendCommand<{ fingerprint: string }[]>('list_certificate_pins');
    expect(await listed()).toMatchObject([{ account_id: account.id, ...imap }]);

    setMockLocalCertificate('99:88');
    const save = { accountId: account.id, incoming: 'starttls', smtp: null };
    const changed = (await refusal('update_account_connection_security', save))!;
    expect(changed.reason).toBe('pinChanged');
    const input = { ...imap, account_id: account.id, fingerprint: '99:88', refusal_id: changed.refusalId };
    await sendCommand('trust_local_certificate', { input });
    expect(await refusal('update_account_connection_security', save)).toBeNull();

    expect(await sendCommand('undo_certificate_pin', { input })).toBe(true);
    // Replaying the confirmation that was taken back grants nothing.
    await expect(sendCommand('trust_local_certificate', { input })).rejects.toThrow('tlsExceptionNoRejection');
    expect(await listed()).toMatchObject([{ fingerprint: first.fingerprint }]);
    expect(await sendCommand('undo_certificate_pin', { input })).toBe(false);

    expect(await sendCommand('remove_certificate_pin', { accountId: account.id, ...imap })).toBe(true);
    expect(await listed()).toEqual([]);
  });
});
