// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const get = vi.fn();
const update = vi.fn();
const listPins = vi.fn();
const trustLocal = vi.fn();
const removePin = vi.fn();
vi.mock('@/services/backend', () => ({
  backendCommandsAvailable: () => true,
  backendGetAccountConnectionSecurity: (...args: unknown[]) => get(...args),
  backendUpdateAccountConnectionSecurity: (...args: unknown[]) => update(...args),
}));
vi.mock('@/services/backend/certificatePins', () => ({
  backendListCertificatePins: (...args: unknown[]) => listPins(...args),
  backendTrustLocalCertificate: (...args: unknown[]) => trustLocal(...args),
  backendRemoveCertificatePin: (...args: unknown[]) => removePin(...args),
}));

import AccountSecuritySettings from './AccountSecuritySettings.vue';

describe('the connection security of an existing account', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    get.mockReset().mockResolvedValue({ incoming: null, smtp: 'starttls' });
    update.mockReset().mockResolvedValue(undefined);
    listPins.mockReset().mockResolvedValue([]);
    trustLocal.mockReset().mockResolvedValue([]);
    removePin.mockReset().mockResolvedValue(true);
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
    get.mockResolvedValue({ incoming: null, smtp: null, incoming_plaintext: true, smtp_plaintext: true });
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

  it('offers to trust the certificate of a local server and then saves again', async () => {
    const rejection = JSON.stringify({
      key: 'backend.errors.tlsCertificateRejected',
      params: {
        protocol: 'imap', host: '127.0.0.1', port: '1143',
        reason: 'unknownIssuer', fingerprint: 'AA:BB', exceptionAllowed: false, pinAllowed: true, refusalId: 'refusal-1',
      },
    });
    // As `invoke` rejects: a translated message, the command error as cause.
    update.mockRejectedValueOnce(Object.assign(new Error('The servers did not accept this.'), {
      cause: { key: 'backend.errors.connectionSecurityCheckFailed', params: { reason: rejection } },
    }));
    const wrapper = mount(AccountSecuritySettings, { props: { accountId: 'acc-1' } });
    await flushPromises();
    await wrapper.findAll('button').filter((b) => b.text() === 'STARTTLS')[0]!.trigger('click');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(wrapper.get('[data-testid="local-certificate-offer"]').text()).toContain('AA:BB');
    expect(trustLocal).not.toHaveBeenCalled();

    listPins.mockResolvedValue([
      { account_id: 'acc-1', protocol: 'imap', host: '127.0.0.1', port: 1143, fingerprint: 'AA:BB', created_at: '2026-12-08T00:00:00Z' },
      { account_id: 'other', protocol: 'imap', host: '127.0.0.1', port: 1143, fingerprint: 'CC:DD', created_at: '2026-12-08T00:00:00Z' },
    ]);
    await wrapper.get('[data-testid="local-certificate-trust"]').trigger('click');
    await flushPromises();
    expect(trustLocal).toHaveBeenCalledWith({
      account_id: 'acc-1', protocol: 'imap', host: '127.0.0.1', port: 1143, fingerprint: 'AA:BB', refusal_id: 'refusal-1',
    });
    expect(update).toHaveBeenCalledTimes(2);
    expect(wrapper.find('[data-testid="local-certificate-offer"]').exists()).toBe(false);
    expect(wrapper.findAll('[data-testid="account-security-pin"]')).toHaveLength(1);

    await wrapper.get('[data-testid="account-security-pin"] button').trigger('click');
    await flushPromises();
    expect(removePin).toHaveBeenCalledWith(expect.objectContaining({ account_id: 'acc-1', protocol: 'imap', port: 1143 }));
  });
});
