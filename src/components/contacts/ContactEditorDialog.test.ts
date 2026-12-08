// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const harness = vi.hoisted(() => ({
  save: vi.fn(),
  success: vi.fn(),
  error: vi.fn(),
  unregister: vi.fn(),
}));
vi.mock('@/stores/ui', () => ({ useUiStore: () => ({ registerOverlay: () => harness.unregister }) }));
vi.mock('@/composables/useToast', () => ({ useToast: () => ({ success: harness.success, error: harness.error }) }));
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
});
