// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const harness = vi.hoisted(() => ({ ask: vi.fn(), error: vi.fn() }));
vi.mock('@/stores/ui', () => ({ useUiStore: () => ({ registerOverlay: () => () => {} }) }));
vi.mock('@/composables/useToast', () => ({ useToast: () => ({ success: vi.fn(), error: harness.error }) }));
vi.mock('@/composables/useConfirm', () => ({ useConfirm: () => ({ ask: harness.ask }) }));
import ContactGroupsDialog from './ContactGroupsDialog.vue';
import { useContactCardsStore } from '@/stores/contactCards';

function render(canWrite = true) {
  setActivePinia(createPinia());
  const store = useContactCardsStore();
  store.destinations = [{ account_id: 'g1', email: 'me@gmail.test', provider: 'google', can_write: canWrite }];
  store.groups = [
    { account_id: 'g1', resource_name: 'contactGroups/team', name: 'Team', system: false, etag: 'v1' },
    { account_id: 'g1', resource_name: 'contactGroups/starred', name: 'Starred', system: true, etag: null },
  ];
  store.cards = [];
  store.loadGroups = vi.fn();
  store.createGroup = vi.fn().mockResolvedValue(undefined);
  store.deleteGroup = vi.fn().mockResolvedValue(undefined);
  const wrapper = mount(ContactGroupsDialog, { global: { stubs: {
    ModalShell: { template: '<section><slot /></section>' }, PaneHeader: true,
  } } });
  return { store, wrapper };
}

beforeEach(() => vi.clearAllMocks());

describe('ContactGroupsDialog', () => {
  it('creates a group and deletes one only after asking', async () => {
    const { store, wrapper } = render();
    await wrapper.get('input[aria-label="New group name"]').setValue(' Choir ');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(store.createGroup).toHaveBeenCalledWith('g1', 'Choir');

    harness.ask.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    const remove = wrapper.get('button[aria-label="Delete Team"]');
    await remove.trigger('click');
    await flushPromises();
    expect(store.deleteGroup).not.toHaveBeenCalled();
    await remove.trigger('click');
    await flushPromises();
    expect(store.deleteGroup).toHaveBeenCalledWith(expect.objectContaining({ resource_name: 'contactGroups/team' }));
  });

  it('renames against the group as it was when the form opened', async () => {
    const { store, wrapper } = render();
    store.renameGroup = vi.fn().mockRejectedValue(new Error('backend.errors.contactGroupConflict'));
    await wrapper.get('button[aria-label="Rename Team"]').trigger('click');
    await wrapper.get('input[aria-label="Group name"]').setValue('Squad');
    // Someone else's change arrives while the form is open.
    store.groups = [{ account_id: 'g1', resource_name: 'contactGroups/team', name: 'Crew', system: false, etag: 'v2' }];
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(store.renameGroup).toHaveBeenCalledWith(expect.anything(), 'Squad', 'v1');
    expect(wrapper.find('input[aria-label="Group name"]').exists()).toBe(false);
    expect(wrapper.text()).toContain('Crew');
  });

  it('offers no change to an empty system group or without the write grant', () => {
    const { wrapper } = render(false);
    // Google's groups are listed only when they have members.
    expect(wrapper.text()).not.toContain('Starred');
    expect(wrapper.find('button[aria-label="Delete Team"]').exists()).toBe(false);
    expect(wrapper.find('form').exists()).toBe(false);
    expect(wrapper.text()).toContain('me@gmail.test needs your permission');
  });
});
