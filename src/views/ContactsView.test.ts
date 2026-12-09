// @vitest-environment jsdom

import { defineComponent } from 'vue';
import { flushPromises, mount } from '@vue/test-utils';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const harness = vi.hoisted(() => ({
  route: { query: {} as Record<string, unknown> },
  push: vi.fn(),
  openSettings: vi.fn(),
  addressBook: {
    contacts: [] as Array<{
      email: string;
      display_name?: string | null;
      notes?: string | null;
      card_id?: string | null;
    }>,
    get byEmail() {
      return new Map(this.contacts.map((contact) => [contact.email.trim().toLowerCase(), contact]));
    },
    loaded: true,
    loading: false,
    error: null as unknown,
    load: vi.fn(),
  },
  threads: {
    allContactSummaries: [] as Array<{
      email: string;
      name: string;
      threadCount: number;
      previewText: string;
    }>,
    openContact: vi.fn(),
  },
  settings: {
    pinnedContacts: [] as string[],
  },
  confirmAndDelete: vi.fn().mockResolvedValue(true),
  cards: {
    cards: [] as Array<Record<string, unknown>>,
    get byId() {
      return new Map(this.cards.map((card) => [card.id as string, card]));
    },
    destinations: [] as Array<Record<string, unknown>>,
    groups: [] as Array<Record<string, unknown>>,
    error: null as unknown,
    loading: false,
    load: vi.fn().mockResolvedValue(undefined),
    start: vi.fn(),
    stop: vi.fn(),
  },
}));
vi.mock('@/stores/contactCards', () => ({ useContactCardsStore: () => harness.cards }));
vi.mock('@/composables/useContactCardDelete', () => ({ useContactCardDelete: () => ({ confirmAndDelete: harness.confirmAndDelete }) }));

vi.mock('@/stores/ui', () => ({ useUiStore: () => ({ openSettings: harness.openSettings }) }));

vi.mock('vue-router', () => ({
  useRoute: () => harness.route,
  useRouter: () => ({ push: harness.push }),
}));

vi.mock('@/stores/contacts', () => ({
  useContactsStore: () => harness.addressBook,
}));

vi.mock('@/stores/threads', () => ({
  useThreadsStore: () => harness.threads,
}));

vi.mock('@/stores/settings', () => ({
  useSettingsStore: () => harness.settings,
}));

import ContactsView from './ContactsView.vue';

const PaneHeaderStub = defineComponent({
  name: 'PaneHeader',
  props: {
    title: { type: String, required: true },
    subtitle: { type: String, required: true },
    count: { type: Number, required: true },
  },
  template: '<header data-test="pane-header" :data-title="title" :data-subtitle="subtitle" :data-count="count"><slot name="actions" /></header>',
});

const AvatarStub = defineComponent({
  name: 'Avatar',
  props: {
    name: { type: String, required: true },
    email: { type: String, required: false },
  },
  template: '<span data-test="avatar" :data-name="name" :data-email="email" />',
});

const PersonSheetStub = defineComponent({
  name: 'PersonProfileSheet',
  props: { person: { type: Object, required: true }, cardId: { type: String, default: null }, open: Boolean },
  template: '<aside data-test="sheet" :data-card-id="cardId" :data-email="person.email" />',
});

const card = (id: string, over: Record<string, unknown> = {}) => ({
  id, sync_state: 'synced', provider: 'local', account_id: null,
  fields: { display_name: null, emails: [], phones: [], addresses: [], categories: [], groups: [], organization: null, job_title: null },
  ...over,
});

function render() {
  return mount(ContactsView, {
    global: {
      stubs: {
        PaneHeader: PaneHeaderStub,
        Avatar: AvatarStub,
        ContactEditorDialog: true,
        ContactTransferDialog: true,
        PersonProfileSheet: PersonSheetStub,
      },
    },
  });
}

describe('ContactsView', () => {
  beforeEach(() => {
    harness.openSettings.mockReset();
    harness.route.query = {};
    harness.push.mockReset().mockResolvedValue(undefined);
    harness.addressBook.contacts = [];
    harness.addressBook.loaded = true;
    harness.addressBook.loading = false;
    harness.addressBook.error = null;
    harness.addressBook.load.mockReset();
    harness.threads.allContactSummaries = [];
    harness.threads.openContact.mockReset();
    harness.settings.pinnedContacts = [];
    harness.cards.cards = [];
    harness.cards.destinations = [];
    harness.cards.groups = [];
    harness.cards.error = null;
    harness.cards.load.mockClear();
    harness.confirmAndDelete.mockClear();
  });

  it('shows a person with several addresses once and finds them by a secondary address or phone', async () => {
    harness.addressBook.contacts = [
      { email: 'work@example.com', display_name: 'Pat Doe', notes: null, card_id: 'card-1' },
      { email: 'home@example.com', display_name: 'Pat Doe', notes: null, card_id: 'card-1' },
    ];
    harness.cards.cards = [{
      id: 'card-1', sync_state: 'synced', provider: 'local',
      fields: {
        organization: 'Initech',
        emails: [{ value: 'work@example.com', primary: true }, { value: 'home@example.com', primary: false }],
        phones: [{ value: '+49 30 1234', kind: 'work' }], addresses: [], categories: [], groups: [],
      },
    }];
    const wrapper = render();
    expect(wrapper.findAll('.contact-row')).toHaveLength(1);
    await wrapper.get('input').setValue('home@');
    expect(wrapper.findAll('.contact-row')).toHaveLength(1);
    await wrapper.get('input').setValue('1234');
    expect(wrapper.findAll('.contact-row')).toHaveLength(1);
    await wrapper.get('input').setValue('nobody');
    expect(wrapper.findAll('.contact-row')).toHaveLength(0);
  });

  it('lists a card with only a phone number and opens it by card id', async () => {
    harness.cards.cards = [card('card-7', {
      fields: { display_name: 'Phone Only', emails: [], phones: [{ value: '+49 30 99', kind: null }], addresses: [], categories: [], groups: [] },
    })];
    const wrapper = render();
    const rows = wrapper.findAll('.contact-row');
    expect(rows).toHaveLength(1);
    expect(rows[0]!.attributes('data-page-row')).toBe('card-7');
    await rows[0]!.trigger('click');
    await flushPromises();
    expect(harness.threads.openContact).not.toHaveBeenCalled();
    const sheet = wrapper.get('[data-test="sheet"]');
    expect(sheet.attributes('data-card-id')).toBe('card-7');
    expect(sheet.attributes('data-email')).toBe('');
  });

  it('keeps two cards with the same name apart and says which account each lives in', () => {
    harness.cards.destinations = [
      { account_id: 'a1', email: 'work@corp.test', provider: 'google', can_write: true },
      { account_id: 'a2', email: 'me@home.test', provider: 'graph', can_write: true },
    ];
    const fields = (email: string) => ({
      display_name: 'Pat', emails: [{ value: email, primary: true }], phones: [], addresses: [], categories: [], groups: [],
    });
    harness.cards.cards = [
      card('card-a', { account_id: 'a1', provider: 'google', fields: fields('pat@corp.test') }),
      card('card-b', { account_id: 'a2', provider: 'graph', fields: fields('pat@home.test') }),
    ];
    const rows = render().findAll('.contact-row');
    expect(rows.map((row) => row.attributes('data-page-row'))).toEqual(['card-a', 'card-b']);
    expect(rows[0]!.text()).toContain('work@corp.test');
    expect(rows[1]!.text()).toContain('me@home.test');
  });

  it('keys a card row by its card id and not by an address', () => {
    harness.addressBook.contacts = [{ email: 'pat@example.com', display_name: 'Pat', card_id: 'card-3' }];
    harness.cards.cards = [card('card-3', {
      fields: { display_name: 'Pat', emails: [{ value: 'pat@example.com', primary: true }], phones: [], addresses: [], categories: [], groups: [] },
    })];
    const rows = render().findAll('.contact-row');
    expect(rows).toHaveLength(1);
    expect(rows[0]!.attributes('data-page-row')).toBe('card-3');
  });

  it('shows a failed card read with a retry instead of an empty list', async () => {
    harness.cards.error = new Error('backend.errors.contactPersistenceFailed');
    const wrapper = render();
    expect(wrapper.find('.empty').exists()).toBe(false);
    const state = wrapper.get('[role="alert"]');
    expect(state.text()).toContain('The address book could not be loaded.');
    harness.cards.load.mockClear();
    await state.get('button').trigger('click');
    expect(harness.cards.load).toHaveBeenCalledOnce();
  });

  it('offers address-book setup from the header and empty state, and opens contact creation', async () => {
    const wrapper = render();
    expect(wrapper.get('.empty h3').text()).toBe('No contacts found yet.');
    expect(wrapper.get('.empty p').text()).toContain('mail correspondents and address-book sync');
    await wrapper.get('.empty button').trigger('click');
    expect(harness.openSettings).toHaveBeenLastCalledWith('contacts');
    const actions = wrapper.findAll('header button');
    await actions[0]!.trigger('click');
    expect(harness.openSettings).toHaveBeenCalledTimes(2);
    await actions[1]!.trigger('click');
    await flushPromises();
    expect(wrapper.findComponent({ name: 'ContactTransferDialog' }).exists()).toBe(true);
    await actions[2]!.trigger('click');
    await flushPromises();
    expect(wrapper.findComponent({ name: 'ContactEditorDialog' }).exists()).toBe(true);
  });

  it('normalizes and deduplicates email keys while preserving address-book names and notes', () => {
    harness.addressBook.contacts = [
      {
        email: ' Alice@Example.com ',
        display_name: ' Alice ',
        notes: '  Project colleague  ',
      },
    ];
    harness.threads.allContactSummaries = [
      {
        email: 'alice@example.com',
        name: 'Frequent Alice',
        threadCount: 2,
        previewText: 'Latest conversation',
      },
      {
        email: 'bob@example.com',
        name: 'Bob',
        threadCount: 1,
        previewText: 'A note from Bob',
      },
    ];
    harness.settings.pinnedContacts = ['carol@example.com'];

    const wrapper = render();
    const rows = wrapper.findAll('.contact-list button');

    expect(rows).toHaveLength(3);
    expect(rows.map((row) => row.text())).toEqual([
      expect.stringContaining('Alice'),
      expect.stringContaining('Bob'),
      expect.stringContaining('carol@example.com'),
    ]);
    expect(rows[0]?.attributes('title')).toContain('Project colleague');
    expect(rows[0]?.text()).not.toContain('Latest conversation');
    expect(rows[0]?.text()).toContain('2 conversations');
    expect(wrapper.find('[data-test="pane-header"]').attributes('data-count')).toBe('3');
  });

  it('keeps filenames and data URLs out of the directory', () => {
    harness.addressBook.contacts = [
      { email: 'signature@2x.png' },
      { email: 'data:image/png;base64,abc@def.png' },
      { email: 'not-an-address' },
      { email: 'noreply@3example.test', display_name: '3RPMS' },
      { email: '0123456789abcdef0123456789abcdef@group.calendar.google.com' },
    ];
    const wrapper = render();
    expect(wrapper.findAll('.contact-row')).toHaveLength(2);
    expect(wrapper.text()).not.toContain('signature@2x.png');
    expect(wrapper.text()).toContain('group.calendar.google.com');
    expect(wrapper.text()).toContain('3RPMS');
  });

  it('unescapes mail names and uses a person name over an empty service suffix', () => {
    harness.addressBook.contacts = [
      { email: 'alex@example.com', display_name: '(über Google Docs)' },
      { email: 'list@example.com', display_name: String.raw`\\"Morgan, Alex\\"" (via Mailing List)` },
    ];
    harness.threads.allContactSummaries = [
      { email: 'alex@example.com', name: 'Alex Morgan', threadCount: 2, previewText: '' },
    ];
    const wrapper = render();
    expect(wrapper.findAll('.contact-row strong').map((row) => row.text())).toEqual([
      'Alex Morgan', 'Morgan, Alex (via Mailing List)',
    ]);
    expect(wrapper.findAll('.section-heading__label').map((row) => row.text())).toEqual(['A', 'M']);
  });

  it('always reserves the same name and address lines and keeps context out of row height', () => {
    harness.addressBook.contacts = [
      { email: 'alice@example.com', display_name: 'Alice', notes: 'Design team' },
      { email: 'plain@example.com' },
    ];
    harness.threads.allContactSummaries = [{ email: 'plain@example.com', name: 'plain@example.com', threadCount: 1, previewText: '' }];
    const wrapper = render();
    const rows = wrapper.findAll('.contact-row');
    for (const row of rows) {
      expect(row.findAll('.copy > *')).toHaveLength(2);
      expect(row.get('.contact-email').text()).toContain('@example.com');
    }
    expect(rows[0]!.attributes('title')).toContain('Design team');
    expect(rows[1]!.get('strong').text()).toBe('plain');
  });

  it('uses the route section to select only frequent contacts', () => {
    harness.route.query = { section: 'frequent' };
    harness.addressBook.contacts = [
      { email: 'address-book@example.com', display_name: 'Address Book' },
    ];
    harness.threads.allContactSummaries = [
      {
        email: 'frequent@example.com',
        name: 'Frequent Person',
        threadCount: 3,
        previewText: 'Frequent preview',
      },
    ];

    const wrapper = render();

    expect(wrapper.find('[data-test="pane-header"]').attributes('data-title')).toBe(
      'Frequently contacted',
    );
    expect(wrapper.findAll('.contact-list button')).toHaveLength(1);
    expect(wrapper.text()).toContain('Frequent Person');
    expect(wrapper.text()).not.toContain('Address Book');
  });

  it('supports pinned sections, including pinned addresses absent from other sources', () => {
    harness.route.query = { section: ['pinned', 'all'] };
    harness.addressBook.contacts = [
      { email: 'pinned@example.com', display_name: 'Pinned Person' },
      { email: 'not-pinned@example.com', display_name: 'Other Person' },
    ];
    harness.settings.pinnedContacts = ['pinned@example.com', 'orphan@example.com'];

    const wrapper = render();

    expect(wrapper.find('[data-test="pane-header"]').attributes('data-title')).toBe('Pinned');
    expect(wrapper.findAll('.contact-list button')).toHaveLength(2);
    expect(wrapper.text()).toContain('Pinned Person');
    expect(wrapper.text()).toContain('orphan@example.com');
    expect(wrapper.text()).not.toContain('Other Person');
  });

  /**
   * An address book that failed to load and one that was never imported look
   * identical unless the view says which of the two it is.
   */
  it('shows the failure instead of the empty state when the query failed', async () => {
    harness.addressBook.error = new Error('database is locked');

    const wrapper = render();

    expect(wrapper.find('.empty').exists()).toBe(false);
    const state = wrapper.get('[role="alert"]');
    expect(state.text()).toContain('The address book could not be loaded.');

    await state.get('button').trigger('click');
    expect(harness.addressBook.load).toHaveBeenCalledOnce();
  });

  it('groups and filters contacts by name, email and notes, and distinguishes no matches', async () => {
    harness.addressBook.contacts = [
      { email: 'zoe@example.com', display_name: 'Zoë' },
      { email: 'alice@example.com', display_name: 'Alice', notes: 'Design team' },
      { email: 'amy@example.com', display_name: 'Amy' },
    ];
    const wrapper = render();
    expect(wrapper.findAll('.section-heading__label').map((heading) => heading.text())).toEqual(['A', 'Z']);
    expect(wrapper.findAll('.contact-row strong').map((name) => name.text())).toEqual(['Alice', 'Amy', 'Zoë']);
    for (const query of ['ALICE', 'alice@', 'design']) {
      await wrapper.get('input[type="search"]').setValue(query);
      expect(wrapper.findAll('.contact-row')).toHaveLength(1);
      expect(wrapper.get('.contact-row').text()).toContain('Alice');
    }
    await wrapper.get('input').setValue('missing');
    expect(wrapper.get('.empty h3').text()).toBe('No matching contacts');
    expect(wrapper.get('[data-test="pane-header"]').attributes('data-count')).toBe('0');
    await wrapper.get('input').setValue('');
    expect(wrapper.findAll('.contact-row')).toHaveLength(3);
  });

  it('omits redundant source tags in address book and frequent views', () => {
    harness.addressBook.contacts = [{ email: 'alice@example.com', display_name: 'Alice' }];
    // One source for everyone says nothing; the tag appears once they differ.
    expect(render().find('.source-tag').exists()).toBe(false);
    harness.threads.allContactSummaries = [{ email: 'bob@example.com', name: 'Bob', threadCount: 3, previewText: '' }];
    expect(render().findAll('.source-tag').map((tag) => tag.text())).toContain('Address book');
    harness.threads.allContactSummaries = [];
    harness.route.query = { section: 'address-book' };
    expect(render().find('.source-tag').exists()).toBe(false);
    harness.route.query = { section: 'frequent' };
    harness.threads.allContactSummaries = [{ email: 'alice@example.com', name: 'Alice', threadCount: 2, previewText: '' }];
    expect(render().find('.source-tag').exists()).toBe(false);
  });

  it('opens the contact filter before navigating back to the inbox', async () => {
    harness.threads.allContactSummaries = [
      {
        email: 'person@example.com',
        name: 'Person',
        threadCount: 1,
        previewText: 'A conversation',
      },
    ];

    const wrapper = render();
    await wrapper.get('.contact-list button').trigger('click');

    expect(harness.threads.openContact).toHaveBeenCalledOnce();
    expect(harness.threads.openContact).toHaveBeenCalledWith('person@example.com');
    expect(harness.push).toHaveBeenCalledOnce();
    expect(harness.push).toHaveBeenCalledWith({ name: 'inbox' });
    expect(harness.threads.openContact.mock.invocationCallOrder[0]!).toBeLessThan(
      harness.push.mock.invocationCallOrder[0]!,
    );
  });

  it('narrows the list to the members of the group in the address', () => {
    harness.cards.groups = [{ account_id: 'a1', resource_name: 'contactGroups/team', name: 'Team', system: false, etag: null }];
    const member = (name: string, groups: string[]) => ({
      account_id: 'a1', provider: 'google',
      fields: { display_name: name, emails: [], phones: [], addresses: [], categories: [], groups },
    });
    harness.cards.cards = [card('in', member('Ina', ['contactGroups/team'])), card('out', member('Otto', []))];
    harness.addressBook.contacts = [{ email: 'plain@example.com', display_name: 'Plain' }];
    harness.route.query = { group: 'a1|contactGroups/team' };
    const wrapper = render();
    expect(wrapper.findAll('.contact-row').map((row) => row.attributes('data-page-row'))).toEqual(['in']);
    expect(wrapper.get('[data-test="pane-header"]').attributes('data-title')).toBe('Team');
  });
});
