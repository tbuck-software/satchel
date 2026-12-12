// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendContactCard, CardFields } from '@/types/contacts';
import { createContactCardHandlers } from '@/services/backend/mockContactCards';

// The store talks to the mock's queue, so the notice runs against the same
// pending, conflict and failed transitions the app shows in mock mode.
const mock = vi.hoisted(() => ({ handlers: {} as Record<string, (payload?: unknown) => unknown> }));
vi.mock('@/services/backend', () => ({ backendCommandsAvailable: () => true, backendSupportsNativeCommands: () => false }));
vi.mock('@/services/backend/contactCards', () => {
  const call = (name: string, payload?: unknown) => Promise.resolve(mock.handlers[name]!(payload));
  return {
    backendListContactCards: () => call('list_contact_cards'),
    backendListContactDestinations: () => call('list_contact_destinations'),
    backendListContactGroups: () => call('list_contact_groups'),
    backendResolveContactCardConflict: (id: string, keepLocal: boolean) => call('resolve_contact_card_conflict', { id, keepLocal }),
    backendRetryContactCard: (id: string) => call('retry_contact_card', { id }),
    backendSaveContactCard: (input: { id?: string; accountId?: string; fields: CardFields }) =>
      call('save_contact_card', { input: { id: input.id ?? null, account_id: input.accountId ?? null, fields: input.fields } }),
    backendDeleteContactCard: (id: string) => call('delete_contact_card', { id }),
    backendGetContactCard: (id: string) => call('get_contact_card', { id }),
  };
});
vi.mock('@/stores/contacts', () => ({ useContactsStore: () => ({ load: vi.fn() }) }));
vi.mock('@/stores/accounts', () => ({ useAccountsStore: () => ({ startReauth: vi.fn() }) }));
vi.mock('@/stores/connection', () => ({ useConnectionStore: () => ({ reportBackendError: vi.fn(), clearBackendError: vi.fn() }) }));
vi.mock('@/composables/useToast', () => ({ useToast: () => ({ success: vi.fn(), error: vi.fn() }) }));

import ContactSyncNotice from './ContactSyncNotice.vue';
import { useContactCardsStore } from '@/stores/contactCards';

const fields = (name: string): CardFields => ({
  display_name: name, given_name: null, family_name: null, organization: null, job_title: null,
  birthday: null, notes: null, emails: [{ value: 'pat@example.test', kind: null, primary: true }],
  phones: [], addresses: [], categories: [], groups: [],
});

beforeEach(() => {
  setActivePinia(createPinia());
  mock.handlers = createContactCardHandlers({
    contacts: [],
    accounts: () => [{ id: 'g1', email: 'me@gmail.test', provider: 'gmail' }],
    scopes: () => ['https://www.googleapis.com/auth/contacts'],
  }).handlers as unknown as typeof mock.handlers;
});

async function settled(name: string): Promise<{ store: ReturnType<typeof useContactCardsStore>; card: BackendContactCard }> {
  const store = useContactCardsStore();
  const saved = await store.save({ accountId: 'g1', fields: fields(name) });
  await store.load();
  await store.load();
  return { store, card: store.byId.get(saved.id)! };
}

const buttons = (wrapper: ReturnType<typeof mount>) => wrapper.findAll('button').map((button) => button.text());

describe('ContactSyncNotice against the mock queue', () => {
  it('explains why a copied edit is held and offers no automatic retry', async () => {
    const { card } = await settled('Pat');
    const wrapper = mount(ContactSyncNotice, { props: { card: { ...card, sync_state: 'restore_held' } } });
    expect(wrapper.text()).toContain('restored from a backup');
    expect(wrapper.find('button').exists()).toBe(false);
  });

  it('says a save is pending, then goes quiet once the server has it', async () => {
    const store = useContactCardsStore();
    const saved = await store.save({ accountId: 'g1', fields: fields('Pat') });
    expect(mount(ContactSyncNotice, { props: { card: store.byId.get(saved.id)! } }).text()).toContain('Waiting to be sent');
    await store.load();
    expect(mount(ContactSyncNotice, { props: { card: store.byId.get(saved.id)! } }).text()).toBe('');
  });

  it('offers a changed-on-server conflict and applies the side the user picks', async () => {
    const { store, card } = await settled('Pat [conflict]');
    const wrapper = mount(ContactSyncNotice, { props: { card } });
    expect(wrapper.text()).toContain('Changed here and on the server');
    expect(buttons(wrapper)).toEqual(['Keep my version', "Use the server's version"]);
    await wrapper.findAll('button')[1]!.trigger('click');
    await flushPromises();
    expect(store.byId.get(card.id)).toMatchObject({ sync_state: 'synced' });
    expect(store.byId.get(card.id)!.fields.display_name).toBe('Pat (server)');
    expect(wrapper.emitted('changed')).toHaveLength(1);
  });

  it('asks to restore or accept when the server deleted the card, and restoring keeps the edit', async () => {
    const { store, card } = await settled('Pat [gone]');
    const wrapper = mount(ContactSyncNotice, { props: { card } });
    expect(wrapper.text()).toContain('Deleted on the server');
    expect(buttons(wrapper)).toEqual(['Restore with my changes', 'Accept the deletion']);
    await wrapper.findAll('button')[0]!.trigger('click');
    await flushPromises();
    expect(store.byId.get(card.id)).toMatchObject({ sync_state: 'pending', conflict_kind: null });
    expect(store.byId.get(card.id)!.fields.display_name).toBe('Pat [gone]');
  });

  it('asks before deleting a card that changed on the server', async () => {
    const { store, card } = await settled('Pat [changed]');
    await store.remove(card.id);
    await store.load();
    await store.load();
    const contested = store.byId.get(card.id)!;
    const wrapper = mount(ContactSyncNotice, { props: { card: contested } });
    expect(buttons(wrapper)).toEqual(['Delete anyway', 'Keep the contact']);
    await wrapper.findAll('button')[0]!.trigger('click');
    await flushPromises();
    await store.load();
    await store.load();
    expect(store.byId.get(card.id)).toBeUndefined();
  });

  it('retries a rejected write from the failed notice', async () => {
    const { store, card } = await settled('Pat [failed]');
    const wrapper = mount(ContactSyncNotice, { props: { card } });
    expect(buttons(wrapper)).toEqual(['Try again']);
    await wrapper.get('button').trigger('click');
    await flushPromises();
    expect(store.byId.get(card.id)!.sync_state).toBe('pending');
    await store.load();
    expect(store.byId.get(card.id)!.sync_state).toBe('synced');
  });
});
