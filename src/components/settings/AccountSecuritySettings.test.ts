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

  it('locks the selectors while the request runs and saves what was submitted', async () => {
    let finish: () => void = () => {};
    update.mockReturnValue(new Promise<void>((resolve) => { finish = resolve; }));
    const wrapper = mount(AccountSecuritySettings, { props: { accountId: 'acc-1' } });
    await flushPromises();
    const tls = () => wrapper.findAll('button').filter((b) => b.text() === 'SSL/TLS');
    await tls()[0]!.trigger('click');
    await wrapper.get('form').trigger('submit');
    expect(tls()[0]!.attributes('disabled')).toBeDefined();
    await tls()[0]!.trigger('click');
    finish();
    await flushPromises();
    expect(update).toHaveBeenCalledWith('acc-1', 'implicit', 'starttls');
    expect(wrapper.find('[data-testid="account-security-save"]').exists()).toBe(false);
  });

  it('shows a stored unencrypted server as needing a choice and leaves it until one is made', async () => {
    get.mockResolvedValue({ incoming: null, smtp: null, incoming_plaintext: 'refused', smtp_plaintext: 'localOnly' });
    const wrapper = mount(AccountSecuritySettings, { props: { accountId: 'acc-1' } });
    await flushPromises();
    expect(wrapper.find('[data-testid="account-security-incoming-plaintext"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="account-security-outgoing-plaintext"]').exists()).toBe(true);
    // Neither "Automatic" nor a security may look chosen for an unencrypted server.
    expect(wrapper.findAll('button[aria-pressed="true"]')).toHaveLength(0);
    expect(wrapper.findAll('button').map((b) => b.text())).toEqual(['SSL/TLS', 'STARTTLS', 'SSL/TLS', 'STARTTLS']);

    await wrapper.findAll('button').filter((b) => b.text() === 'STARTTLS')[0]!.trigger('click');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    // The untouched side sends no choice, so the backend keeps it as stored.
    expect(update).toHaveBeenCalledWith('acc-1', 'starttls', null);
    expect(wrapper.find('[data-testid="account-security-incoming-plaintext"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="account-security-outgoing-plaintext"]').exists()).toBe(true);
  });
});
