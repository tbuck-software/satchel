// @vitest-environment jsdom
import { createPinia, setActivePinia } from 'pinia';
import { flushPromises, mount } from '@vue/test-utils';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import AccountSentCopySettings from './AccountSentCopySettings.vue';
import { useConnectionStore } from '@/stores/connection';

const backend = vi.hoisted(() => ({
  backendGetAccountSentCopyMode: vi.fn(),
  backendSetAccountSentCopyMode: vi.fn(),
}));
vi.mock('@/services/backend', async importOriginal => ({
  ...await importOriginal<typeof import('@/services/backend')>(),
  backendCommandsAvailable: () => true,
  ...backend,
}));

const buttons = (wrapper: ReturnType<typeof mount>) => wrapper.findAll('.segmented__option');

beforeEach(() => {
  vi.resetAllMocks();
  setActivePinia(createPinia());
});

describe('Sent copy setting', () => {
  it('keeps the options disabled until the stored mode has loaded', async () => {
    let resolve: (mode: string) => void = () => {};
    backend.backendGetAccountSentCopyMode.mockReturnValue(new Promise(r => { resolve = r; }));
    const wrapper = mount(AccountSentCopySettings, { props: { accountId: 'a1' } });
    expect(buttons(wrapper).every(button => button.attributes('disabled') !== undefined)).toBe(true);
    resolve('skip');
    await flushPromises();
    expect(buttons(wrapper).every(button => button.attributes('disabled') === undefined)).toBe(true);
    expect(buttons(wrapper)[2]!.attributes('aria-pressed')).toBe('true');
  });

  it('offers a retry when the read fails and then enables the options', async () => {
    backend.backendGetAccountSentCopyMode.mockRejectedValueOnce(new Error('boom'));
    backend.backendGetAccountSentCopyMode.mockResolvedValueOnce('append');
    const wrapper = mount(AccountSentCopySettings, { props: { accountId: 'a1' } });
    await flushPromises();
    expect(wrapper.get('[role="alert"]').text()).toContain('could not be loaded');
    expect(useConnectionStore().backendErrorFor('accounts')).toBeTruthy();
    await wrapper.get('[role="alert"] button').trigger('click');
    await flushPromises();
    expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    expect(useConnectionStore().backendErrorFor('accounts')).toBeFalsy();
    expect(buttons(wrapper)[1]!.attributes('aria-pressed')).toBe('true');
  });

  it('puts a failed save on the error channel and restores the previous mode', async () => {
    backend.backendGetAccountSentCopyMode.mockResolvedValue('auto');
    backend.backendSetAccountSentCopyMode.mockRejectedValue(new Error('disk full'));
    const wrapper = mount(AccountSentCopySettings, { props: { accountId: 'a1' } });
    await flushPromises();
    await buttons(wrapper)[1]!.trigger('click');
    await flushPromises();
    expect(buttons(wrapper)[0]!.attributes('aria-pressed')).toBe('true');
    expect(useConnectionStore().backendErrorFor('accounts')).toBeTruthy();
  });
});
