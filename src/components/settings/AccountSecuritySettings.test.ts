// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const get = vi.fn();
const update = vi.fn();
vi.mock('@/services/backend', () => ({
  backendCommandsAvailable: () => true,
  backendGetAccountConnectionSecurity: (...args: unknown[]) => get(...args),
  backendUpdateAccountConnectionSecurity: (...args: unknown[]) => update(...args),
  translateBackendError: (raw: string) => raw,
}));

import AccountSecuritySettings from './AccountSecuritySettings.vue';

describe('the connection security of an existing account', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    get.mockReset().mockResolvedValue({ incoming: null, smtp: 'starttls' });
    update.mockReset().mockResolvedValue(undefined);
  });

  it('shows the stored choice and offers saving only after a change', async () => {
    const wrapper = mount(AccountSecuritySettings, { props: { accountId: 'acc-1' } });
    await flushPromises();
    expect(get).toHaveBeenCalledWith('acc-1');
    expect(wrapper.find('[data-testid="account-security-save"]').exists()).toBe(false);

    const buttons = wrapper.findAll('[role="radio"], button').filter((b) => b.text() === 'SSL/TLS');
    await buttons[0]!.trigger('click');
    expect(wrapper.find('[data-testid="account-security-save"]').exists()).toBe(true);
  });

  it('saves the incoming and outgoing choice together', async () => {
    const wrapper = mount(AccountSecuritySettings, { props: { accountId: 'acc-1' } });
    await flushPromises();
    const buttons = wrapper.findAll('[role="radio"], button').filter((b) => b.text() === 'SSL/TLS');
    await buttons[0]!.trigger('click');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(update).toHaveBeenCalledWith('acc-1', 'implicit', 'starttls');
  });
});
