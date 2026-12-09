// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import type { BackendContact, BackendContactCard, CardFields } from '@/types/contacts';
import { createContactCardHandlers } from './mockContactCards';

const GOOGLE_WRITE = 'https://www.googleapis.com/auth/contacts';

function setup() {
  const contacts: BackendContact[] = [];
  const mock = createContactCardHandlers({
    contacts,
    accounts: () => [{ id: 'g1', email: 'me@gmail.test', provider: 'gmail' }],
    scopes: () => [GOOGLE_WRITE],
  });
  const h = mock.handlers as unknown as Record<string, (payload?: never) => unknown>;
  const call = <T>(name: string, payload?: object) => h[name]!(payload as never) as T;
  const fields = (name: string): CardFields => ({
    display_name: name, given_name: null, family_name: null, organization: null, job_title: null,
    birthday: null, notes: null, emails: [{ value: 'pat@example.test', kind: null, primary: true }],
    phones: [], addresses: [], categories: [], groups: [],
  });
  const save = (name: string, over: object = {}) =>
    call<BackendContactCard>('save_contact_card', { input: { id: null, account_id: 'g1', fields: fields(name), ...over } });
  const list = () => call<BackendContactCard[]>('list_contact_cards');
  const state = (id: string) => list().find((card) => card.id === id);
  return { call, save, list, state, fields, contacts };
}

describe('mock contact cards queue', () => {
  it('keeps a provider write pending for two reads, then settles it', () => {
    const { save, list } = setup();
    const card = save('Pat');
    expect(card.sync_state).toBe('pending');
    expect(list()[0]!.sync_state).toBe('pending');
    expect(list()[0]!.sync_state).toBe('synced');
  });

  it('turns a changed-on-server answer into a conflict and honours the chosen side', () => {
    const { save, list, call, state } = setup();
    const card = save('Pat [conflict]');
    list(); list();
    const conflict = state(card.id)!;
    expect(conflict).toMatchObject({ sync_state: 'conflict', conflict_kind: 'changed' });
    expect(conflict.conflict?.display_name).toBe('Pat (server)');
    // Editing waits for a decision, as on the real backend.
    expect(() => save('Edit', { id: card.id })).toThrow('backend.errors.contactConflictUnresolved');

    const kept = call<BackendContactCard>('resolve_contact_card_conflict', { id: card.id, keepLocal: true });
    expect(kept.sync_state).toBe('pending');
    expect(kept.fields.display_name).toBe('Pat [conflict]');
    list(); list();
    expect(state(card.id)!.sync_state).toBe('synced');

    const second = save('Sam [conflict]', { fields: { ...setup().fields('Sam [conflict]'), emails: [{ value: 'sam@example.test', kind: null, primary: true }] } });
    list(); list();
    const taken = call<BackendContactCard>('resolve_contact_card_conflict', { id: second.id, keepLocal: false });
    expect(taken).toMatchObject({ sync_state: 'synced' });
    expect(taken.fields.display_name).toBe('Sam (server)');
    expect(taken.conflict).toBeNull();
  });

  it('answers a card deleted on the server with a choice: restore or accept', () => {
    const { save, list, call, state } = setup();
    const card = save('Pat [gone]');
    list(); list();
    expect(state(card.id)).toMatchObject({ sync_state: 'conflict', conflict_kind: 'deleted' });
    call('resolve_contact_card_conflict', { id: card.id, keepLocal: true });
    list(); list();
    expect(state(card.id)!.sync_state).toBe('synced');

    const other = save('Sam [gone]', { fields: { ...setup().fields('x'), display_name: 'Sam [gone]', emails: [{ value: 'sam@example.test', kind: null, primary: true }] } });
    list(); list();
    call('resolve_contact_card_conflict', { id: other.id, keepLocal: false });
    expect(state(other.id)).toBeUndefined();
  });

  it('fails a rejected write once and recovers on retry', () => {
    const { save, list, call, state } = setup();
    const card = save('Pat [failed]');
    list(); list();
    expect(state(card.id)).toMatchObject({ sync_state: 'failed', sync_error: 'backend.errors.contactWriteFailed' });
    expect(call<BackendContactCard>('retry_contact_card', { id: card.id }).sync_state).toBe('pending');
    list(); list();
    expect(state(card.id)!.sync_state).toBe('synced');
  });

  it('hides a card while its delete waits and removes it when the server confirms', () => {
    const { save, list, call, state } = setup();
    const card = save('Pat');
    list(); list();
    call('delete_contact_card', { id: card.id });
    expect(list()).toHaveLength(0);
    list();
    expect(state(card.id)).toBeUndefined();
  });

  it('shows a contested delete as a conflict that can go either way', () => {
    const { save, list, call, state } = setup();
    const card = save('Pat [changed]');
    list(); list();
    call('delete_contact_card', { id: card.id });
    list(); list();
    expect(state(card.id)).toMatchObject({ sync_state: 'conflict', deleting: true });
    const kept = call<BackendContactCard>('resolve_contact_card_conflict', { id: card.id, keepLocal: false });
    expect(kept).toMatchObject({ sync_state: 'synced', deleting: false });
    expect(state(card.id)).toBeDefined();

    call('delete_contact_card', { id: card.id });
    list(); list();
    expect(state(card.id)).toBeUndefined();
  });

  it('keeps the personal note of an address row apart from the card notes', () => {
    const { save, contacts, fields } = setup();
    save('Pat', { fields: { ...fields('Pat'), notes: 'provider note' } });
    expect(contacts.find((row) => row.email === 'pat@example.test')!.notes).toBeNull();
  });

  it('parks an edit made on a revision the card has moved on from, and merges nothing', () => {
    const { save, list, call } = setup();
    const card = save('Pat');
    list(); list();
    const opened = call<BackendContactCard>('get_contact_card', { id: card.id }) as unknown as { card: BackendContactCard };
    // Another edit lands first.
    const base = { id: card.id, account_id: null, base_revision: opened.card.revision, base_etag: opened.card.etag };
    save('Pat B', base);
    list(); list();
    const stale = save('Pat C', base);
    expect(stale).toMatchObject({ sync_state: 'conflict', conflict_kind: 'changed' });
    expect(stale.fields.display_name).toBe('Pat C');
    expect(stale.conflict?.display_name).toBe('Pat B');
  });

  it('parks a form opened before a queued write settled, though the revision never moved', () => {
    const { save, list, call, fields } = setup();
    const card = save('Pat');
    list(); list();
    save('Pat B', { id: card.id });
    // Opened while that write is still on its way.
    const opened = call<{ card: BackendContactCard }>('get_contact_card', { id: card.id }).card;
    list(); list();
    const saved = save('ignored', {
      id: card.id, fields: { ...fields('Pat B'), organization: 'Initech' }, changed: ['organization'],
      base_revision: opened.revision, base_etag: opened.etag,
    });
    expect(saved).toMatchObject({ revision: opened.revision + 1, sync_state: 'conflict' });
  });

  it('applies only the changed groups to what the card holds now', () => {
    const { save, list, call, fields } = setup();
    const card = save('Pat');
    list(); list();
    const current = call<{ card: BackendContactCard }>('get_contact_card', { id: card.id }).card;
    const form = { ...fields('Old Name'), organization: 'Initech' };
    const saved = save('ignored', { id: card.id, fields: form, changed: ['organization'], base_revision: current.revision, base_etag: current.etag });
    expect(saved.fields).toMatchObject({ display_name: 'Pat', organization: 'Initech' });
  });

  it('returns a card with its destination so a cold profile can offer consent', () => {
    const { save, call } = setup();
    const card = save('Pat');
    const detail = call<{ card: BackendContactCard; destination: { account_id: string; can_write: boolean } | null }>(
      'get_contact_card', { id: card.id });
    expect(detail.destination).toMatchObject({ account_id: 'g1', can_write: true });
  });

  it('counts visible cards, and plain correspondents only on request, in an export', () => {
    const { save, list, call, contacts } = setup();
    const card = save('Pat');
    list(); list();
    contacts.push({ id: 'p', email: 'plain@example.test', card_id: null } as BackendContact);
    expect(call<{ count: number }>('export_contacts')).toEqual({ count: 1 });
    expect(call<{ count: number }>('export_contacts', { includeCorrespondents: true })).toEqual({ count: 2 });
    call('delete_contact_card', { id: card.id });
    // Hidden while its delete waits for the server.
    expect(call<{ count: number }>('export_contacts', { includeCorrespondents: true })).toEqual({ count: 1 });
  });
});
