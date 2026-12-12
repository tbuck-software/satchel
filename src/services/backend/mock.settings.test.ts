import { expect, it } from 'vitest';
import { sendCommand } from './mock';

it('keeps vacation settings separate across accounts', async () => {
  const input = {
    account_id: 'a', enabled: true, subject: null, body: 'Away', starts_at: null, ends_at: null, only_contacts: false,
  };
  await sendCommand('set_vacation', { input });
  await sendCommand('set_vacation', { input: { ...input, account_id: 'b', body: 'Other' } });
  expect(await sendCommand('get_vacation', { accountId: 'a' }))
    .toMatchObject({ account_id: 'a', enabled: 1, body: 'Away', only_contacts: 0, remote_confirmed: true });
  expect(await sendCommand('get_vacation', { accountId: 'c' })).toBeNull();
});

it('round trips a normalized block in each scope and removes only the selected entry', async () => {
  const add = (pattern: string, account_id: string | null = null) =>
    sendCommand<{ id: string }>('block_sender', { input: { pattern, account_id } });
  const global = await add(' @EXAMPLE.ORG ');
  expect(await add('@example.org')).toEqual(global);
  const local = await add('@example.org', 'a');
  expect(local).toMatchObject({ account_id: 'a', pattern: '@example.org', pattern_type: 'domain' });
  await sendCommand('unblock_sender', { id: global.id });
  expect(await sendCommand('list_blocked_senders')).toEqual([local]);
});

it('preserves unrelated settings when a switch changes', async () => {
  await sendCommand('set_notification_preferences', { preferences: { trash_auto_delete_days: 0 } });
  await sendCommand('set_notification_preferences', { preferences: { enabled: false } });
  expect(await sendCommand('get_notification_preferences')).toMatchObject({ trash_auto_delete_days: 0, enabled: false });
});

it('allows the signature editor to discover suggestions', async () => {
  expect(await sendCommand('discover_signature_suggestions', { accountId: 'a', identityEmail: 'a@example.org' })).toEqual([]);
});
