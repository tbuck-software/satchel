// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const harness = vi.hoisted(() => ({
  save: vi.fn(),
  success: vi.fn(),
  error: vi.fn(),
  warning: vi.fn(),
  unregister: vi.fn(),
}));
vi.mock('@/stores/ui', () => ({ useUiStore: () => ({ registerOverlay: () => harness.unregister }) }));
vi.mock('@/composables/useToast', () => ({ useToast: () => ({ success: harness.success, error: harness.error, warning: harness.warning }) }));
import ContactEditorDialog from './ContactEditorDialog.vue';
import { useContactCardsStore } from '@/stores/contactCards';

function render(props: Record<string, unknown> = {}) {
  setActivePinia(createPinia());
  const store = useContactCardsStore();
  store.save = harness.save;
  return { store, wrapper: mount(ContactEditorDialog, { props, global: { stubs: {
    ModalShell: { template: '<section><slot /></section>' },
    PaneHeader: true,
  } } }) };
}

beforeEach(() => {
  vi.clearAllMocks();
  harness.save.mockResolvedValue({});
});

describe('ContactEditorDialog', () => {
  it('saves a new card with its address, name and extra phone', async () => {
    const { wrapper } = render();
    await wrapper.get('input[type=email]').setValue('Person@Example.com');
    await wrapper.get('input[autocomplete=name]').setValue('Person');
    const add = wrapper.findAll('button').find((b) => b.text() === 'Add phone number')!;
    await add.trigger('click');
    await wrapper.get('input[type=tel]').setValue('+49 30 1');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    const call = harness.save.mock.calls[0]![0];
    expect(call.id).toBeNull();
    expect(call.fields).toMatchObject({
      display_name: 'Person',
      emails: [{ value: 'Person@Example.com', primary: true }],
      phones: [{ value: '+49 30 1' }],
    });
    expect(wrapper.emitted('dismiss')).toHaveLength(1);
  });

  it('only offers to remove an address when there is more than one', async () => {
    const { wrapper } = render();
    expect(wrapper.findAll('button[aria-label^="Remove email"]')).toHaveLength(0);
    const add = wrapper.findAll('button').find((b) => b.text() === 'Add email address')!;
    await add.trigger('click');
    expect(wrapper.findAll('button[aria-label^="Remove email"]')).toHaveLength(2);
  });

  it('keeps the form open and reports a failed save', async () => {
    harness.save.mockRejectedValue(new Error('database is locked'));
    const { wrapper } = render();
    await wrapper.get('input[type=email]').setValue('person@example.com');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(wrapper.emitted('dismiss')).toBeUndefined();
    expect(harness.error).toHaveBeenCalledWith(expect.stringContaining('The contact could not be saved.'));
  });

  it('blocks saving a provider card that has no write grant and offers consent', async () => {
    const { store, wrapper } = render();
    store.destinations = [{ account_id: 'a1', email: 'me@gmail.test', provider: 'google', can_write: false }];
    await wrapper.vm.$nextTick();
    await wrapper.get('select').setValue('a1');
    expect(wrapper.text()).toContain('me@gmail.test needs your permission');
    expect(wrapper.get('button[type=submit]').attributes('disabled')).toBeDefined();
  });

  it('opens a saved card from the store by id and saves edits against that id', async () => {
    setActivePinia(createPinia());
    const store = useContactCardsStore();
    store.save = harness.save;
    store.cards = [{
      id: 'card-9', provider: 'local', account_id: null, revision: 3, etag: 'e1', sync_state: 'local', sync_error: null, conflict: null, deleting: false,
      created_at: '', updated_at: '',
      fields: {
        display_name: 'Pat', given_name: null, family_name: null, organization: 'Initech', job_title: null,
        birthday: null, notes: null, emails: [{ value: 'pat@example.test', kind: 'work', primary: true }],
        phones: [{ value: '+49 1', kind: null }], addresses: [], categories: ['Team'], groups: [],
      },
    }];
    const wrapper = mount(ContactEditorDialog, { props: { cardId: 'card-9' }, global: { stubs: {
      ModalShell: { template: '<section><slot /></section>' }, PaneHeader: true,
    } } });
    expect((wrapper.get('input[type=email]').element as HTMLInputElement).value).toBe('pat@example.test');
    await wrapper.get('input[autocomplete=name]').setValue('Pat Q');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    // Only what the user changed is sent, with the revision the form opened on.
    expect(harness.save.mock.calls[0]![0]).toMatchObject({
      id: 'card-9', changed: ['display_name'], baseRevision: 3, baseEtag: 'e1',
      fields: { display_name: 'Pat Q', organization: 'Initech', categories: ['Team'], groups: [] },
    });
  });

  function storeWith(provider: string, accountId: string | null, groups: string[] = []) {
    setActivePinia(createPinia());
    const store = useContactCardsStore();
    store.save = harness.save;
    store.cards = [{
      id: 'card-p', provider, account_id: accountId, revision: 3, sync_state: 'synced', sync_error: null, conflict: null, deleting: false,
      created_at: '', updated_at: '',
      fields: {
        display_name: 'Pat', given_name: null, family_name: null, organization: null, job_title: null,
        birthday: null, notes: 'server note', emails: [{ value: 'pat@example.test', kind: null, primary: true }],
        phones: [], addresses: [], categories: ['Team'], groups,
      },
    }];
    return mount(ContactEditorDialog, { props: { cardId: 'card-p' }, global: { stubs: {
      ModalShell: { template: '<section><slot /></section>' }, PaneHeader: true,
    } } });
  }

  it('labels the notes of a provider card by where they are saved, not as personal notes', () => {
    expect(storeWith('google', 'g1').text()).toContain('Notes (saved to Google Contacts)');
    expect(storeWith('local', null).text()).not.toContain('saved to');
  });

  it('hides categories for a Google card, which are not written back, and keeps them on save', async () => {
    const wrapper = storeWith('google', 'g1');
    expect(wrapper.text()).not.toContain('Groups');
    await wrapper.get('textarea').setValue('changed note');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(harness.save.mock.calls[0]![0].fields.categories).toEqual(['Team']);
    expect(harness.save.mock.calls[0]![0].changed).toEqual(['notes']);
    expect(storeWith('graph', 'o1').text()).toContain('Groups');
  });

  it('fetches a card that is not in the store yet and fills the form from it', async () => {
    setActivePinia(createPinia());
    const store = useContactCardsStore();
    store.loadCard = vi.fn(async () => {
      store.cards = [{
        id: 'card-late', provider: 'local', account_id: null, revision: 3, sync_state: 'local', sync_error: null, conflict: null, deleting: false,
        created_at: '', updated_at: '',
        fields: {
          display_name: 'Late Loader', given_name: null, family_name: null, organization: null, job_title: null,
          birthday: null, notes: null, emails: [{ value: 'late@example.test', kind: null, primary: true }],
          phones: [], addresses: [], categories: [], groups: [],
        },
      }];
      return store.cards[0]!;
    });
    store.save = harness.save;
    const wrapper = mount(ContactEditorDialog, { props: { cardId: 'card-late' }, global: { stubs: {
      ModalShell: { template: '<section><slot /></section>' }, PaneHeader: true,
    } } });
    await flushPromises();
    expect((wrapper.get('input[autocomplete=name]').element as HTMLInputElement).value).toBe('Late Loader');
    await wrapper.get('input[autocomplete=organization]').setValue('Initech');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(harness.save.mock.calls[0]![0]).toMatchObject({ id: 'card-late', baseRevision: 3, changed: ['organization'] });
  });

  it('closes without saving when nothing was changed', async () => {
    const wrapper = storeWith('local', null);
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(harness.save).not.toHaveBeenCalled();
    expect(wrapper.emitted('dismiss')).toHaveLength(1);
  });

  it('needs an email only when there is no name', async () => {
    const { wrapper } = render();
    const email = wrapper.get('input[type=email]');
    expect(email.attributes('required')).toBeDefined();
    await wrapper.get('input[autocomplete=name]').setValue('Just A Name');
    expect(email.attributes('required')).toBeUndefined();
    await wrapper.get('input[autocomplete=name]').setValue('');
    await wrapper.get('input[autocomplete=given-name]').setValue('Ada');
    expect(email.attributes('required')).toBeUndefined();
  });

  it('tells the user when the card moved on and their edit became a conflict', async () => {
    harness.save.mockResolvedValue({ sync_state: 'conflict' });
    const wrapper = storeWith('google', 'g1');
    await wrapper.get('textarea').setValue('changed note');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(harness.warning).toHaveBeenCalledWith(expect.stringContaining('changed on the server'));
    expect(harness.success).not.toHaveBeenCalled();
  });

  it('does not create the card again when it was deleted while the form was open', async () => {
    const wrapper = storeWith('local', null);
    const store = useContactCardsStore();
    await wrapper.get('input[autocomplete=name]').setValue('Pat Q');
    store.cards = [];
    await flushPromises();
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(harness.save).not.toHaveBeenCalled();
    expect(harness.error).toHaveBeenCalledWith(expect.stringContaining('could not be found'));
  });

  it('ticks the own groups of a Google card and keeps the one Google manages', async () => {
    // The card is starred before the form opens.
    const wrapper = storeWith('google', 'g1', ['contactGroups/starred']);
    const store = useContactCardsStore();
    store.groups = [
      { account_id: 'g1', resource_name: 'contactGroups/team', name: 'Team', system: false, etag: null },
      { account_id: 'g1', resource_name: 'contactGroups/starred', name: 'Starred', system: true, etag: null },
      { account_id: 'g2', resource_name: 'contactGroups/other', name: 'Elsewhere', system: false, etag: null },
    ];
    await wrapper.vm.$nextTick();
    expect(wrapper.text()).toContain('Team');
    expect(wrapper.text()).not.toContain('Starred');
    expect(wrapper.text()).not.toContain('Elsewhere');
    await wrapper.get('input[type=checkbox]').setValue(true);
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    const call = harness.save.mock.calls[0]![0];
    expect(call.changed).toContain('groups');
    expect(call.fields.groups).toEqual(['contactGroups/starred', 'contactGroups/team']);
  });
});
