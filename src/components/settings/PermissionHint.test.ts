// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const sent = vi.hoisted(() => [] as Array<{ command: string; input: Record<string, unknown> }>);
// The mock backend, so grants and dismissals go through real handlers.
vi.mock('@/services/backend/transport', async () => {
  const mock = await import('@/services/backend/mock');
  return {
    ...mock,
    sendCommand: (command: string, payload?: Record<string, unknown>) => {
      sent.push({ command, input: (payload?.input ?? payload ?? {}) as Record<string, unknown> });
      return mock.sendCommand(command, payload);
    },
  };
});

import { sendCommand } from '@/services/backend/mock';
import { useAccountsStore } from '@/stores/accounts';
import PermissionHint from './PermissionHint.vue';

async function signedIn(provider: 'gmail' | 'outlook', purposes: string[] = []) {
  const { id } = await sendCommand<{ id: string }>('add_account', {
    input: { display_name: 'A', label: null, email: `${provider}@example.test`, provider, config: {} },
  });
  const { state } = await sendCommand<{ state: string }>('start_oauth_flow', {
    input: { account_id: id, provider, purpose: null, purposes, created_account: null },
  });
  await sendCommand('poll_oauth_flow', { input: { state } });
  const accounts = useAccountsStore();
  await accounts.load();
  return id;
}

const button = (wrapper: ReturnType<typeof mount>, label: string) =>
  wrapper.findAll('button').find((candidate) => candidate.text() === label)!;
const flows = () => sent.filter((entry) => entry.command === 'start_oauth_flow');

beforeEach(() => {
  setActivePinia(createPinia());
  sent.length = 0;
});

describe('the permission hint', () => {
  it('names only what the account lacks', async () => {
    const accountId = await signedIn('gmail', ['calendar', 'calendar_write']);
    const wrapper = mount(PermissionHint, { props: { accountId } });

    expect(wrapper.text()).toContain('gmail@example.test: Contacts, Server rules');
    expect(wrapper.text()).not.toContain('Calendar');
  });

  it('stays away after Not now, also once the accounts reload', async () => {
    const accountId = await signedIn('outlook');
    const wrapper = mount(PermissionHint, { props: { accountId } });

    await button(wrapper, 'Not now').trigger('click');
    await vi.waitFor(() => expect(wrapper.find('[data-testid="permission-hint"]').exists()).toBe(false));
    expect(sent.find((entry) => entry.command === 'dismiss_permission_hint')?.input).toEqual({
      accountId, purposes: ['calendar', 'contacts_write', 'rules'],
    });
    await useAccountsStore().load();
    expect(wrapper.find('[data-testid="permission-hint"]').exists()).toBe(false);
  });

  it('grants everything missing in one consent', async () => {
    const accountId = await signedIn('gmail');
    const wrapper = mount(PermissionHint, { props: { accountId } });

    await button(wrapper, 'Grant').trigger('click');
    await vi.waitFor(() => expect(wrapper.find('[data-testid="permission-hint"]').exists()).toBe(false), { timeout: 4000 });
    expect(flows()).toHaveLength(1);
    expect(flows()[0]!.input).toMatchObject({
      account_id: accountId,
      purpose: null,
      purposes: ['calendar', 'calendar_write', 'contacts', 'contacts_write', 'rules'],
    });
    expect(sent.some((entry) => entry.command === 'dismiss_permission_hint')).toBe(false);
  });
});
