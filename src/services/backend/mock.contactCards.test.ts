// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendContact, BackendContactCard, BackendContactDestination, BackendContactGroup, CardFields } from '@/types/contacts';

beforeEach(() => vi.resetModules());

const fields = (over: Partial<CardFields> = {}): CardFields => ({
  display_name: 'Pat Doe', given_name: null, family_name: null, organization: null, job_title: null,
  birthday: null, notes: null, emails: [{ value: 'pat@example.test', kind: 'work', primary: true }],
  phones: [], addresses: [], categories: [], groups: [], ...over,
});
const save = (sendCommand: typeof import('./mock').sendCommand, input: object) =>
  sendCommand('save_contact_card', { input }) as Promise<BackendContactCard>;

describe('mock contact cards', () => {
  it('autocompletes over every address of a card', async () => {
    const { sendCommand } = await import('./mock');
    await save(sendCommand, {
      id: null, account_id: null,
      fields: fields({ emails: [
        { value: 'pat@example.test', kind: 'work', primary: true },
        { value: 'pat.private@example.test', kind: 'home', primary: false },
      ] }),
    });
    const hits = await sendCommand<BackendContact[]>('search_contacts', { query: 'pat.private' });
    expect(hits.map((hit) => hit.email)).toEqual(['pat.private@example.test']);
    expect(hits[0]!.card_id).toBeTruthy();
  });

  it('keeps an address with one card and unlinks it when the card goes', async () => {
    const { sendCommand } = await import('./mock');
    const first = await save(sendCommand, { id: null, account_id: null, fields: fields() });
    await expect(save(sendCommand, { id: null, account_id: null, fields: fields({ display_name: 'Other' }) }))
      .rejects.toThrow('backend.errors.contactEmailInUse');
    await sendCommand('delete_contact_card', { id: first.id });
    expect(await sendCommand('search_contacts', { query: 'pat@example.test' })).toEqual([]);
  });

  it('refuses a provider card until the write grant exists', async () => {
    const { sendCommand } = await import('./mock');
    const destinations = await sendCommand<BackendContactDestination[]>('list_contact_destinations');
    const blocked = destinations.find((item) => !item.can_write);
    if (!blocked) return;
    await expect(save(sendCommand, { id: null, account_id: blocked.account_id, fields: fields() }))
      .rejects.toThrow('backend.errors.contactsWritePermissionRequired');
  });

  it('round-trips an export through the grant-checked commands', async () => {
    const { sendCommand } = await import('./mock');
    await save(sendCommand, { id: null, account_id: null, fields: fields() });
    const path = await sendCommand<string>('choose_save_path', { suggestedName: 'c.vcf', filterName: 'v', extensions: ['vcf'] });
    const result = await sendCommand<{ count: number }>('export_contacts', { path, format: 'vcard3' });
    expect(result.count).toBe(1);
    const all = await sendCommand<string>('choose_save_path', { suggestedName: 'c.vcf', filterName: 'v', extensions: ['vcf'] });
    const everyone = await sendCommand<{ count: number }>('export_contacts', { path: all, format: 'vcard3', includeCorrespondents: true });
    // The card, and every correspondent that belongs to no card.
    const plain = (await sendCommand<Array<{ card_id?: string | null }>>('list_contacts', {})).filter((row) => !row.card_id).length;
    expect(everyone.count).toBe(1 + plain);
  });

  it('changes only the user’s own groups and takes a deleted one off its cards', async () => {
    window.history.replaceState(null, '', '/?mockGoogleCalendar');
    const { sendCommand } = await import('./mock');
    window.history.replaceState(null, '', '/');
    const destinations = await sendCommand<BackendContactDestination[]>('list_contact_destinations');
    const google = destinations.find((item) => item.provider === 'google')!;
    const accountId = google.account_id;
    const flow = await sendCommand<{ state: string }>('start_oauth_flow', { input: { account_id: accountId, provider: 'gmail', purpose: 'contacts_write' } });
    await sendCommand('poll_oauth_flow', { input: { state: flow.state } });

    await expect(sendCommand('rename_contact_group', { accountId, resourceName: 'contactGroups/starred', name: 'Mine' }))
      .rejects.toThrow('backend.errors.contactGroupReadOnly');
    const made = await sendCommand<BackendContactGroup>('create_contact_group', { accountId, name: 'Choir' });
    await expect(sendCommand('create_contact_group', { accountId, name: 'choir' }))
      .rejects.toThrow('backend.errors.contactGroupConflict');
    const card = await save(sendCommand, {
      id: null, account_id: accountId, fields: fields({ groups: [made.resource_name, 'contactGroups/nope'] }),
    });
    expect(card.fields.groups).toEqual([made.resource_name]);

    // Google's own groups cannot be put on a card.
    await expect(save(sendCommand, {
      id: card.id, account_id: accountId, fields: fields({ groups: [made.resource_name, 'contactGroups/starred'] }),
    })).rejects.toThrow('backend.errors.contactGroupReadOnly');

    // A rename names the version it was begun on.
    await expect(sendCommand('rename_contact_group', { accountId, resourceName: made.resource_name, name: 'Singers', baseEtag: 'old' }))
      .rejects.toThrow('backend.errors.contactGroupConflict');

    // A conflict's server copy loses the deleted group too.
    const parked = await save(sendCommand, {
      id: card.id, account_id: accountId, base_revision: 0, fields: fields({ groups: [made.resource_name] }),
    });
    expect(parked.conflict?.groups).toEqual([made.resource_name]);

    await sendCommand('delete_contact_group', { accountId, resourceName: made.resource_name });
    const after = (await sendCommand<BackendContactCard[]>('list_contact_cards')).find((item) => item.id === card.id)!;
    expect(after.fields.groups).toEqual([]);
    expect(after.conflict?.groups).toEqual([]);
    const local = await save(sendCommand, {
      id: null, account_id: null,
      fields: fields({ emails: [], groups: ['contactGroups/team'] }),
    });
    expect(local.fields.groups).toEqual([]);
  });
});
