// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

interface Reason { kind: string; detail: string | null }
interface Placement {
  rule_id: string; server_account_ids: string[]; local_reason: Reason | null; pending: boolean;
  api_eligible: boolean; api_unsupported: Reason | null; api_inexact: boolean;
}
interface ApiAccount {
  account_id: string; provider: string; enabled: boolean; syncing: boolean; synced_rule_count: number;
  last_sync_at: string | null; last_error: string | null; cleanup_pending: boolean;
  gmail_matching_acknowledged: boolean;
  conflicts: Array<{ rule_id: string; kind: string }>;
}
interface Overview { api_accounts: ApiAccount[]; rules: Placement[] }
type Send = <T>(command: string, payload?: Record<string, unknown>) => Promise<T>;

// The cases the backend's mapping tests run too (crates/satchel-core/tests/fixtures).
const cases = JSON.parse(readFileSync('crates/satchel-core/tests/fixtures/server_rule_cases.json', 'utf8')) as {
  mapping: Array<{ name: string; provider: string; config: Record<string, unknown>; actions: string[];
    trigger_type?: string; expect: { kind: string; reason?: Reason; inexact?: boolean } }>;
  plans: Array<{ name: string; provider: string; rules: Array<{ id: string; config: Record<string, unknown>;
    actions: string[]; opted: boolean }>; expect: Record<string, unknown> }>;
};

let send: Send;
let accountOf: Record<string, string>;

beforeEach(async () => {
  vi.useFakeTimers();
  vi.resetModules();
  window.history.replaceState({}, '', '/?mockOutlookCalendar&mockServerSearch&mockApiRuleFolders&mockForwardingVerified=me@home.test');
  send = (await import('./mock')).sendCommand as Send;
  const overview = await send<Overview>('get_server_rules_overview');
  accountOf = {
    gmail: overview.api_accounts.find((account) => account.provider === 'gmail')!.account_id,
    outlook: 'acc-outlook',
  };
  await grant('gmail');
  await grant('outlook');
  await send('acknowledge_gmail_matching', { accountId: accountOf.gmail });
});

afterEach(() => vi.useRealTimers());

async function grant(provider: string) {
  const id = accountOf[provider]!;
  const { state } = await send<{ state: string }>('start_oauth_flow', {
    input: { account_id: id, provider: provider === 'gmail' ? 'google' : 'outlook', purpose: 'rules' },
  });
  await send('poll_oauth_flow', { input: { state } });
}

const settle = () => vi.advanceTimersByTimeAsync(100);
const overview = () => send<Overview>('get_server_rules_overview');

function token(value: string, account: string): string {
  const names: Record<string, string> = { '@bills': 'Bills', '@receipts': 'Receipts', '@inbox': 'INBOX', '@archive': 'Archive', '@missing': 'Nowhere' };
  return value.replace(/@(bills|receipts|inbox|archive|missing)$/, (match) => `${account}:${names[match]}`);
}

async function reset(provider: string) {
  for (const rule of await send<Array<{ id: string }>>('list_rules')) await send('delete_rule', { ruleId: rule.id });
  const id = accountOf[provider]!;
  const state = (await overview()).api_accounts.find((account) => account.account_id === id)!;
  if (!state.enabled) await send('enable_api_server_rules', { accountId: id });
  await settle();
}

async function save(provider: string, rule: {
  id: string; config: Record<string, unknown>; actions: string[]; opted: boolean; trigger?: string; priority: number;
}) {
  const account = accountOf[provider]!;
  await send('upsert_rule', { input: {
    id: rule.id, name: rule.id, description: null, trigger_type: rule.trigger ?? 'on_receive',
    trigger_config: rule.config, actions: rule.actions.map((action) => token(action, account)),
    is_active: true, priority: rule.priority, account_id: account, run_on_server: rule.opted,
  } });
}

/** The person confirmed that the rule's forward may run at the provider. */
async function confirmForward(ruleId: string, actions: string[]) {
  const forward = actions.find((action) => action.startsWith('forward'));
  if (forward) await send('confirm_server_forward', { ruleId, forward });
}

it('maps like the backend does', async () => {
  for (const entry of cases.mapping) {
    await reset(entry.provider);
    await save(entry.provider, {
      id: 'r1', config: entry.config, actions: entry.actions, opted: true, trigger: entry.trigger_type, priority: 1,
    });
    await confirmForward('r1', entry.actions);
    await settle();
    const placement = (await overview()).rules.find((rule) => rule.rule_id === 'r1')!;
    if (entry.expect.kind === 'server') {
      expect(placement.api_unsupported, entry.name).toBeNull();
      expect(placement.local_reason, entry.name).toBeNull();
      expect(placement.api_inexact, entry.name).toBe(entry.expect.inexact ?? false);
      expect(placement.server_account_ids, entry.name).toEqual([accountOf[entry.provider]]);
    } else {
      expect(placement.api_unsupported, entry.name).toEqual(entry.expect.reason);
      expect(placement.local_reason, entry.name).toEqual(entry.expect.reason);
      expect(placement.server_account_ids, entry.name).toEqual([]);
    }
  }
});

it('orders overlapping moves like the backend does', async () => {
  for (const entry of cases.plans) {
    await reset(entry.provider);
    let priority = 100;
    for (const rule of entry.rules) await save(entry.provider, { ...rule, priority: (priority -= 10) });
    await settle();
    const placements = new Map((await overview()).rules.map((rule) => [rule.rule_id, rule]));
    for (const rule of entry.rules) {
      const placement = placements.get(rule.id)!;
      const want = entry.expect[rule.id];
      const id = `${entry.name}: ${rule.id}`;
      if (typeof want === 'string') {
        expect(placement.local_reason, id).toBeNull();
        expect(placement.server_account_ids, id).toEqual([accountOf[entry.provider]]);
      } else if (want) {
        expect(placement.local_reason, id).toEqual(want);
        expect(placement.server_account_ids, id).toEqual([]);
      } else {
        expect(placement.server_account_ids, id).toEqual([]);
        expect(placement.local_reason, id).toBeNull();
      }
    }
  }
});

it('uploads nothing until a rule opts in', async () => {
  const id = accountOf.outlook!;
  await save('outlook', { id: 'r1', config: { from_contains: 'a@x.test' }, actions: ['mark_read'], opted: false, priority: 1 });
  const first = await send<Overview>('enable_api_server_rules', { accountId: id });
  // A queued sync is not a finished one.
  expect(first.api_accounts.find((account) => account.account_id === id)).toMatchObject({ enabled: true, syncing: true });
  await settle();
  let state = (await overview()).api_accounts.find((account) => account.account_id === id)!;
  expect(state).toMatchObject({ syncing: false, synced_rule_count: 0 });
  expect(state.last_sync_at).not.toBeNull();
  await save('outlook', { id: 'r1', config: { from_contains: 'a@x.test' }, actions: ['mark_read'], opted: true, priority: 1 });
  await settle();
  state = (await overview()).api_accounts.find((account) => account.account_id === id)!;
  expect(state.synced_rule_count).toBe(1);
});

it('reports a cleanup until the provider confirmed it', async () => {
  const id = accountOf.outlook!;
  await save('outlook', { id: 'r1', config: { from_contains: 'a@x.test' }, actions: ['mark_read'], opted: true, priority: 1 });
  await send('enable_api_server_rules', { accountId: id });
  await settle();
  const off = await send<Overview>('disable_api_server_rules', { accountId: id });
  expect(off.api_accounts.find((account) => account.account_id === id)).toMatchObject({
    enabled: false, cleanup_pending: true, syncing: true,
  });
  await settle();
  expect((await overview()).api_accounts.find((account) => account.account_id === id)).toMatchObject({
    enabled: false, cleanup_pending: false, synced_rule_count: 0,
  });
});

it('keeps a copy changed at the provider until the person decides', async () => {
  window.history.replaceState({}, '', '/?mockOutlookCalendar&mockServerSearch&mockApiRuleFolders&mockServerRulesDrift');
  vi.resetModules();
  send = (await import('./mock')).sendCommand as Send;
  const id = accountOf.outlook!;
  await grant('outlook');
  await save('outlook', { id: 'r1', config: { from_contains: 'a@x.test' }, actions: ['mark_read'], opted: true, priority: 1 });
  await send('enable_api_server_rules', { accountId: id });
  await settle();
  const drifted = await overview();
  expect(drifted.api_accounts.find((account) => account.account_id === id)?.conflicts)
    .toEqual([expect.objectContaining({ rule_id: 'r1', kind: 'drifted' })]);
  expect(drifted.rules.find((rule) => rule.rule_id === 'r1')?.server_account_ids).toEqual([]);
  await send('resolve_api_server_rule', { accountId: id, ruleId: 'r1', resolution: 'release' });
  await settle();
  // Released: the copy is no longer Satchel's, and the next sync makes a new one.
  const after = await overview();
  expect(after.api_accounts.find((account) => account.account_id === id)?.conflicts).toEqual([]);
  // And it is not uploaded again until the rule is chosen anew.
  expect(after.rules.find((rule) => rule.rule_id === 'r1')).toMatchObject({
    server_account_ids: [], local_reason: { kind: 'condition', detail: 'released' },
  });
  await save('outlook', { id: 'r1', config: { from_contains: 'a@x.test' }, actions: ['mark_read'], opted: false, priority: 1 });
  await save('outlook', { id: 'r1', config: { from_contains: 'a@x.test' }, actions: ['mark_read'], opted: true, priority: 1 });
  await settle();
  expect((await overview()).rules.find((rule) => rule.rule_id === 'r1')?.server_account_ids).toEqual([id]);
  await expect(send('resolve_api_server_rule', { accountId: id, ruleId: 'nope', resolution: 'restore' }))
    .rejects.toThrow('backend.errors.serverRules.noConflict');
});

async function freshWithoutConsent(search = '') {
  window.history.replaceState({}, '', `/?mockOutlookCalendar&mockServerSearch&mockApiRuleFolders${search}`);
  vi.resetModules();
  send = (await import('./mock')).sendCommand as Send;
  const first = await overview();
  accountOf = {
    gmail: first.api_accounts.find((account) => account.provider === 'gmail')!.account_id,
    outlook: 'acc-outlook',
  };
  await grant('gmail');
  await grant('outlook');
}

it('uploads nothing to Gmail before the person confirmed its matching', async () => {
  await freshWithoutConsent();
  const id = accountOf.gmail!;
  const rule = { id: 'r1', config: { from_contains: 'a@x.test' }, actions: ['mark_read'], opted: true, priority: 1 };
  await save('gmail', rule);
  // Turning the account on would upload the rule: refused until confirmed.
  await expect(send('enable_api_server_rules', { accountId: id }))
    .rejects.toThrow('backend.errors.serverRules.gmailMatchingUnconfirmed');
  expect((await overview()).api_accounts.find((account) => account.account_id === id))
    .toMatchObject({ enabled: false, gmail_matching_acknowledged: false });

  await send('acknowledge_gmail_matching', { accountId: id });
  await send('enable_api_server_rules', { accountId: id });
  await settle();
  expect((await overview()).rules.find((entry) => entry.rule_id === 'r1')?.server_account_ids).toEqual([id]);
});

it('does not upload an opted rule to a Gmail account that was turned on without rules', async () => {
  await freshWithoutConsent();
  const id = accountOf.gmail!;
  await send('enable_api_server_rules', { accountId: id });
  await settle();
  await save('gmail', { id: 'r1', config: { from_contains: 'a@x.test' }, actions: ['mark_read'], opted: true, priority: 1 });
  await settle();
  const before = await overview();
  expect(before.rules.find((entry) => entry.rule_id === 'r1')?.server_account_ids).toEqual([]);
  expect(before.api_accounts.find((account) => account.account_id === id)?.synced_rule_count).toBe(0);

  await send('acknowledge_gmail_matching', { accountId: id });
  await send('sync_api_server_rules', { accountId: id });
  await settle();
  expect((await overview()).rules.find((entry) => entry.rule_id === 'r1')?.server_account_ids).toEqual([id]);
});

it('consumes a restore on a disabled account like the backend: the copy goes and the cleanup ends', async () => {
  await freshWithoutConsent('&mockServerRulesDrift');
  const id = accountOf.outlook!;
  await save('outlook', { id: 'r1', config: { from_contains: 'a@x.test' }, actions: ['mark_read'], opted: true, priority: 1 });
  await send('enable_api_server_rules', { accountId: id });
  await settle();
  await send('disable_api_server_rules', { accountId: id });
  await settle();
  const held = (await overview()).api_accounts.find((account) => account.account_id === id)!;
  expect(held).toMatchObject({ enabled: false, cleanup_pending: true });
  expect(held.conflicts).toEqual([expect.objectContaining({ rule_id: 'r1', kind: 'drifted' })]);

  await send('resolve_api_server_rule', { accountId: id, ruleId: 'r1', resolution: 'restore' });
  await settle();
  const after = (await overview()).api_accounts.find((account) => account.account_id === id)!;
  expect(after).toMatchObject({ enabled: false, cleanup_pending: false, synced_rule_count: 0 });
  expect(after.conflicts).toEqual([]);
});

it('keeps a release through a change of the rule\'s scope and offers retry only for an unclear copy', async () => {
  await freshWithoutConsent('&mockServerRulesDrift');
  const id = accountOf.outlook!;
  const rule = { id: 'r1', config: { from_contains: 'a@x.test' }, actions: ['mark_read'], opted: true, priority: 1 };
  await save('outlook', rule);
  await send('enable_api_server_rules', { accountId: id });
  await settle();
  await expect(send('resolve_api_server_rule', { accountId: id, ruleId: 'r1', resolution: 'retry' }))
    .rejects.toThrow('backend.errors.serverRules.noConflict');
  await send('resolve_api_server_rule', { accountId: id, ruleId: 'r1', resolution: 'release' });
  await settle();
  // The rule moves to another account and back: still not uploaded.
  await save('gmail', rule);
  await settle();
  await save('outlook', rule);
  await settle();
  expect((await overview()).rules.find((entry) => entry.rule_id === 'r1')).toMatchObject({
    server_account_ids: [], local_reason: { kind: 'condition', detail: 'released' },
  });
});

it('uploads a forward only once the person confirmed that one', async () => {
  const id = accountOf.outlook!;
  await send('enable_api_server_rules', { accountId: id });
  const rule = { id: 'r1', config: { from_contains: 'a@x.test' }, actions: ['forward:me@home.test'], opted: true, priority: 1 };
  await save('outlook', rule);
  await settle();
  expect((await overview()).rules.find((entry) => entry.rule_id === 'r1')).toMatchObject({
    server_account_ids: [], local_reason: { kind: 'condition', detail: 'forwardUnconfirmed' },
  });
  await confirmForward('r1', rule.actions);
  await settle();
  expect((await overview()).rules.find((entry) => entry.rule_id === 'r1')?.server_account_ids).toEqual([id]);

  const changed = { ...rule, actions: ['forward:else@home.test'] };
  await save('outlook', changed);
  await settle();
  expect((await overview()).rules.find((entry) => entry.rule_id === 'r1')?.server_account_ids).toEqual([]);
  await expect(confirmForward('r1', rule.actions)).rejects.toThrow('backend.errors.serverRules.forwardChanged');
});

it('lists the provider rules read-only', async () => {
  const id = accountOf.outlook!;
  await send('enable_api_server_rules', { accountId: id });
  await settle();
  const account = (await overview()).api_accounts.find((entry) => entry.account_id === id) as unknown as {
    foreign_rules: Array<Record<string, unknown>>;
  };
  expect(account.foreign_rules.map((rule) => rule.remote_id)).toEqual(['rule-1', 'rule-2']);
  expect(account.foreign_rules.every((rule) => !('importable' in rule) && !('fingerprint' in rule))).toBe(true);
  await expect(send('import_api_server_rule', { accountId: id, remoteId: 'rule-2', fingerprint: 'x' })).rejects.toThrow();
});

it('keeps the forward of a rule for all accounts in Satchel', async () => {
  const id = accountOf.outlook!;
  await send('enable_api_server_rules', { accountId: id });
  await send('upsert_rule', { input: {
    id: 'r1', name: 'r1', description: null, trigger_type: 'on_receive', trigger_config: { from_contains: 'a@x.test' },
    actions: ['forward:me@home.test'], is_active: true, priority: 1, account_id: null, run_on_server: true,
  } });
  await confirmForward('r1', ['forward:me@home.test']);
  await settle();
  expect((await overview()).rules.find((entry) => entry.rule_id === 'r1')).toMatchObject({
    server_account_ids: [], local_reason: { kind: 'condition', detail: 'forwardAllAccounts' },
  });
});

it('adds no second forward while a rule it let go of may still run', async () => {
  await freshWithoutConsent('&mockServerRulesDrift');
  const id = accountOf.outlook!;
  const rule = { id: 'r1', config: { from_contains: 'a@x.test' }, actions: ['forward:me@home.test'], opted: true, priority: 1 };
  await save('outlook', rule);
  await confirmForward('r1', rule.actions);
  await send('enable_api_server_rules', { accountId: id });
  await settle();
  await send('resolve_api_server_rule', { accountId: id, ruleId: 'r1', resolution: 'release' });
  await settle();
  await save('outlook', { ...rule, opted: false });
  await save('outlook', rule);
  await confirmForward('r1', rule.actions);
  await settle();
  const after = await overview();
  expect(after.rules.find((entry) => entry.rule_id === 'r1')).toMatchObject({
    server_account_ids: [], forward_held: 'me@home.test',
  });
  expect(after.api_accounts.find((account) => account.account_id === id)?.last_error)
    .toBe('backend.errors.serverRules.forwardHeld');
});
