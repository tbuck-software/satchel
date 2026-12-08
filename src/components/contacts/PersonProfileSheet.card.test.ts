// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { useToast } from '@/composables/useToast';
import { useContactsStore } from '@/stores/contacts';
import { useContactCardsStore } from '@/stores/contactCards';
import { answerConfirms, type DialogStub } from '@/test/dialogs';
import type { ConfirmRequest } from '@/composables/useConfirm';
import type { BackendContactCard } from '@/types/contacts';

const backend = vi.hoisted(() => ({
  backendGetContactCard: vi.fn(),
  backendDeleteContactCard: vi.fn(),
  backendListContactCards: vi.fn(async () => []),
  backendListContactDestinations: vi.fn(async () => []),
  backendListContacts: vi.fn(async () => []),
  backendCommandsAvailable: vi.fn(() => true),
  backendSupportsNativeCommands: vi.fn(() => false),
}));
vi.mock('@/services/backend', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/services/backend')>()),
  ...backend,
}));
vi.mock('@/services/backend/contactCards', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/services/backend/contactCards')>()),
  ...backend,
}));
vi.mock('vue-router', () => ({ useRouter: () => ({ push: vi.fn() }) }));

import PersonProfileSheet from './PersonProfileSheet.vue';

const card = (over: Partial<BackendContactCard> = {}): BackendContactCard => ({
  id: 'card-x', provider: 'google', account_id: 'g1', revision: 1, sync_state: 'synced', sync_error: null,
  conflict: null, conflict_kind: null, deleting: false, created_at: '', updated_at: '',
  fields: {
    display_name: 'Pat Doe', given_name: null, family_name: null, organization: 'Initech', job_title: null,
    birthday: null, notes: null, emails: [{ value: 'pat@example.test', kind: null, primary: true }],
    phones: [{ value: '+49 30 555', kind: null }], addresses: [], categories: [],
  },
  ...over,
});

const row = (cardId: string | null) => ({
  id: 'contact-1', email: 'pat@example.test', display_name: 'Pat Doe', avatar_url: null, avatar_source: null,
  avatar_locked: 0, avatar_updated_at: null, frequency: 1, last_contacted: null, notes: null, card_id: cardId,
  created_at: '', updated_at: '',
});

const button = (label: string) => Array.from(document.body.querySelectorAll<HTMLButtonElement>('button'))
  .find((candidate) => candidate.textContent?.trim() === label);

let confirms: DialogStub<ConfirmRequest, boolean>;
beforeEach(() => {
  confirms = answerConfirms(true);
  setActivePinia(createPinia());
  vi.clearAllMocks();
  document.body.innerHTML = '';
  useToast().clear();
});
afterEach(() => confirms.stop());

describe('the profile of a person with a card', () => {
  it('loads the card by id when it opens before the card list was read', async () => {
    useContactsStore().contacts = [row('card-x')];
    backend.backendGetContactCard.mockResolvedValue({ card: card(), destination: null });
    const wrapper = mount(PersonProfileSheet, { props: { open: true, person: { name: 'Pat', email: 'pat@example.test' } } });
    await flushPromises();
    expect(backend.backendGetContactCard).toHaveBeenCalledWith('card-x');
    expect(document.body.textContent).toContain('+49 30 555');
    wrapper.unmount();
  });

  it('names the provider and the whole card in the delete confirmation, then deletes by card id', async () => {
    useContactsStore().contacts = [row('card-x')];
    useContactCardsStore().cards = [card()];
    backend.backendDeleteContactCard.mockResolvedValue(undefined);
    const wrapper = mount(PersonProfileSheet, { props: { open: true, person: { name: 'Pat', email: 'pat@example.test' } } });
    button('Delete contact')!.click();
    await vi.waitFor(() => expect(confirms.asked).toHaveBeenCalledTimes(1));
    const body = confirms.asked.mock.calls[0]![0].body ?? '';
    expect(body).toContain('Pat Doe');
    expect(body).toContain('Google Contacts');
    expect(body).toContain('every address, phone number and detail');
    expect(body).toContain('Google cannot check a contact before deleting it');
    await vi.waitFor(() => expect(backend.backendDeleteContactCard).toHaveBeenCalledWith('card-x'));
    await vi.waitFor(() => expect(wrapper.emitted('dismiss')).toBeTruthy());
    wrapper.unmount();
  });

  it('says the card is removed from this device only when it never left it', async () => {
    useContactsStore().contacts = [row('card-x')];
    useContactCardsStore().cards = [card({ provider: 'local', account_id: null, sync_state: 'local' })];
    const wrapper = mount(PersonProfileSheet, { props: { open: true, person: { name: 'Pat', email: 'pat@example.test' } } });
    button('Delete contact')!.click();
    await vi.waitFor(() => expect(confirms.asked).toHaveBeenCalledTimes(1));
    expect(confirms.asked.mock.calls[0]![0].body).toContain('from this device');
    wrapper.unmount();
  });

  it('asks for the write grant in the same step when the account has not given it yet', async () => {
    useContactsStore().contacts = [row('card-x')];
    const cards = useContactCardsStore();
    cards.cards = [card()];
    cards.destinations = [{ account_id: 'g1', email: 'me@gmail.test', provider: 'google', can_write: false }];
    cards.allowWriting = vi.fn().mockResolvedValue(undefined);
    backend.backendDeleteContactCard.mockResolvedValue(undefined);
    const wrapper = mount(PersonProfileSheet, { props: { open: true, person: { name: 'Pat', email: 'pat@example.test' } } });
    button('Delete contact')!.click();
    await vi.waitFor(() => expect(confirms.asked).toHaveBeenCalledTimes(1));
    const asked = confirms.asked.mock.calls[0]![0];
    expect(asked.confirmLabel).toBe('Allow and delete');
    expect(asked.body).toContain('me@gmail.test');
    await vi.waitFor(() => expect(cards.allowWriting).toHaveBeenCalledWith('g1'));
    await vi.waitFor(() => expect(backend.backendDeleteContactCard).toHaveBeenCalled());
    wrapper.unmount();
  });

  it('offers the consent step on a cold profile, because the card comes with its destination', async () => {
    useContactsStore().contacts = [row('card-x')];
    const destination = { account_id: 'g1', email: 'me@gmail.test', provider: 'google', can_write: false };
    backend.backendGetContactCard.mockResolvedValue({ card: card(), destination });
    const wrapper = mount(PersonProfileSheet, { props: { open: true, person: { name: 'Pat', email: 'pat@example.test' } } });
    await flushPromises();
    button('Delete contact')!.click();
    await vi.waitFor(() => expect(confirms.asked).toHaveBeenCalledTimes(1));
    expect(confirms.asked.mock.calls[0]![0].confirmLabel).toBe('Allow and delete');
    wrapper.unmount();
  });

  it('does not offer delete while the card is loading or after its lookup failed', async () => {
    useContactsStore().contacts = [row('card-x')];
    let fail: (cause: Error) => void = () => {};
    backend.backendGetContactCard.mockReturnValue(new Promise((_, reject) => { fail = reject; }));
    const wrapper = mount(PersonProfileSheet, { props: { open: true, person: { name: 'Pat', email: 'pat@example.test' } } });
    await flushPromises();
    expect(button('Delete contact')!.disabled).toBe(true);
    fail(new Error('backend.errors.contactPersistenceFailed'));
    await flushPromises();
    const delete_ = button('Delete contact')!;
    expect(delete_.disabled).toBe(true);
    delete_.click();
    await flushPromises();
    expect(confirms.asked).not.toHaveBeenCalled();
    expect(backend.backendDeleteContactCard).not.toHaveBeenCalled();
    wrapper.unmount();
  });

  it('opens a card that has only a phone number without address actions', () => {
    useContactCardsStore().cards = [card({ fields: { ...card().fields, emails: [] } })];
    const wrapper = mount(PersonProfileSheet, { props: { open: true, person: { name: 'Pat', email: '' }, cardId: 'card-x' } });
    expect(button('All emails')).toBeUndefined();
    expect(button('Copy address')).toBeUndefined();
    expect(document.body.textContent).toContain('+49 30 555');
    wrapper.unmount();
  });
});
