// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@/stores/ui', () => ({ useUiStore: () => ({ registerOverlay: () => () => {} }) }));
vi.mock('@/composables/useToast', () => ({ useToast: () => ({ success: vi.fn(), error: vi.fn() }) }));
import ContactTransferDialog from './ContactTransferDialog.vue';
import { useContactCardsStore } from '@/stores/contactCards';

function render() {
  setActivePinia(createPinia());
  const store = useContactCardsStore();
  store.destinations = [{ account_id: 'g1', email: 'me@gmail.test', provider: 'google', can_write: false }];
  return { store, wrapper: mount(ContactTransferDialog, { global: { stubs: {
    ModalShell: { template: '<section><slot /></section>' }, PaneHeader: true,
  } } }) };
}

beforeEach(() => vi.clearAllMocks());

describe('ContactTransferDialog', () => {
  it('asks for the write grant before an import into an account that has not given it', async () => {
    const { store, wrapper } = render();
    store.importFile = vi.fn();
    store.allowWriting = vi.fn().mockResolvedValue(undefined);
    await wrapper.get('select').setValue('g1');
    expect(wrapper.text()).toContain('needs your permission');
    const importButton = wrapper.findAll('button').find((b) => b.text() === 'Import vCard file…')!;
    expect(importButton.attributes('disabled')).toBeDefined();
    await wrapper.findAll('button').find((b) => b.text() === 'Allow editing')!.trigger('click');
    expect(store.allowWriting).toHaveBeenCalledWith('g1');
  });

  it('reports skipped, oversized and truncated cards instead of a bare success', async () => {
    const { store, wrapper } = render();
    store.importFile = vi.fn().mockResolvedValue({ imported: 3, skipped: 1, failed: 0, oversized: 2, truncated: true });
    await wrapper.findAll('button').find((b) => b.text() === 'Import vCard file…')!.trigger('click');
    await flushPromises();
    const text = wrapper.get('[role=status]').text();
    expect(text).toContain('3 imported, 1 skipped, 0 failed.');
    expect(text).toContain('2 cards were too large');
    expect(text).toContain('more cards than one import takes');
  });
});
