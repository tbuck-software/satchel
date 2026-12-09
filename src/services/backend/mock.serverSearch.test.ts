// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from 'vitest';
import type { FetchedServerHit } from './generated/app/commands/server_search/FetchedServerHit';
import type { BackendServerSearchResult, BackendMessageSearchResponse } from './messages';

let sendCommand: typeof import('./mock')['sendCommand'];

beforeEach(async () => {
  vi.resetModules();
  window.history.replaceState({}, '', '/?mockServerSearch=1');
  ({ sendCommand } = await import('./mock'));
}, 30_000);

it('keeps evicted-body hits openable, deduplicates cached matches and scopes provider IDs by account', async () => {
  const search = (account_id: string, query = 'needle') =>
    sendCommand<BackendServerSearchResult>('server_search', { input: { account_id, query, search_id: 's' } }).then(result => result.hits);
  expect(await search('acc-work')).toHaveLength(2);
  expect(await search('acc-server-other')).toHaveLength(2);
  const opened = await sendCommand<FetchedServerHit>('fetch_server_search_hit', { input: { account_id: 'acc-work', remote_id: 'shared-remote' } });
  expect(opened.message_id).toBe('m-server-acc-work-true');
  expect(opened.thread_id).toBe('th-server-acc-work-true');
  const local = await sendCommand<BackendMessageSearchResponse>('search_message_hits', { input: { query: 'needle', account_id: 'acc-work' } });
  expect(local.hits.map(hit => hit.id)).toContain(opened.message_id);
  expect((await search('acc-work')).map(hit => hit.remote_id)).toEqual(['server-only']);
  expect(await search('acc-server-other')).toHaveLength(2);
  await expect(search('missing-account')).rejects.toThrow('account not found');
  expect(await search('acc-work', 'no-match')).toEqual([]);
  const downloaded = await sendCommand<FetchedServerHit>('fetch_server_search_hit', { input: { account_id: 'acc-work', remote_id: 'server-only' } });
  expect(downloaded.message_id).toBe('m-server-acc-work-false');
  expect(await search('acc-work')).toEqual([]);
});

it('runs provider search through the same query language, per account', async () => {
  const search = (account_id: string, query: string) =>
    sendCommand<BackendServerSearchResult>('server_search', { input: { account_id, query, search_id: 's' } }).then(result => result.hits.length);
  // Words are matched one by one, not as one literal string.
  expect(await search('acc-work', 'needle server')).toBe(2);
  expect(await search('acc-work', 'server needle')).toBe(2);
  expect(await search('acc-work', 'needle OR nothing')).toBe(2);
  expect(await search('acc-work', 'nothing OR (needle subject:fixture)')).toBe(2);
  expect(await search('acc-work', 'needle -fixture')).toBe(0);
  expect(await search('acc-work', 'needle -is:read')).toBe(0);
  // `account:` decides which account is asked at all.
  expect(await search('acc-work', 'needle account:other@example')).toBe(0);
  expect(await search('acc-server-other', 'needle account:other@example')).toBe(2);
  expect(await search('acc-work', 'needle -account:other@example')).toBe(2);
  expect(await search('acc-server-other', 'needle (account:other OR from:nobody)')).toBe(2);
  // Unusable or empty queries ask nobody.
  expect(await search('acc-work', '')).toBe(0);
  expect(await search('acc-work', 'larger:big')).toBe(0);
});

it('asks no provider for what it cannot state or what dropped a condition', async () => {
  const search = (account_id: string, query: string) =>
    sendCommand<BackendServerSearchResult>('server_search', { input: { account_id, query, search_id: 's' } }).then(result => result.hits.length);
  // Graph cannot check read state: both alternatives drop, nothing is asked.
  expect(await search('acc-server-other', 'needle (is:read OR is:unread)')).toBe(0);
  // A negated group the expander drops must not widen into plain `needle`.
  expect(await search('acc-work', 'needle -(account:other OR (is:read from:ann))')).toBe(0);
  expect(await search('acc-server-other', 'needle -(account:other OR (is:read from:ann))')).toBe(0);
  // Two bounds on one day are not collapsed into an empty day for Graph.
  expect(await search('acc-server-other', 'needle after:2026-03-01T10:00:00Z before:2026-03-01T12:00:00Z')).toBe(0);
  expect(await search('acc-work', 'needle after:2000-01-01T10:00:00Z')).toBe(2);
});

it('names what the provider cannot check', async () => {
  const search = (account_id: string, query: string) =>
    sendCommand<BackendServerSearchResult>('server_search', { input: { account_id, query, search_id: 's' } });
  expect(await search('acc-server-other', 'needle is:read')).toEqual({ hits: [], unsupported: ['is:read'] });
  const partly = await search('acc-server-other', '(needle is:read) OR needle');
  expect(partly.hits).toHaveLength(2);
  expect(partly.unsupported).toEqual(['is:read']);
  expect((await search('acc-work', 'needle is:read')).unsupported).toEqual([]);
});

it('decides eligibility before the simulated network failure', async () => {
  window.history.replaceState({}, '', '/?mockServerSearch=1&mockServerSearchFailure=acc-server-other');
  const search = (query: string) =>
    sendCommand<BackendServerSearchResult>('server_search', { input: { account_id: 'acc-server-other', query, search_id: 's' } }).then(result => result.hits);
  expect(await search('needle account:nowhere')).toEqual([]);
  expect(await search('needle (is:read OR is:unread)')).toEqual([]);
  await expect(search('needle')).rejects.toThrow('network is unreachable');
});

it('can fail one provider account while the other still returns results', async () => {
  window.history.replaceState({}, '', '/?mockServerSearch=1&mockServerSearchFailure=acc-server-other');
  const responses = await Promise.allSettled(['acc-work', 'acc-server-other'].map(account_id =>
    sendCommand<BackendServerSearchResult>('server_search', { input: { account_id, query: 'needle', search_id: 's' } }),
  ));
  expect(responses[0]).toMatchObject({ status: 'fulfilled', value: { hits: expect.any(Array) } });
  expect(responses[1]).toMatchObject({ status: 'rejected' });
  window.history.replaceState({}, '', '/?mockServerSearch=1');
  expect(await sendCommand('server_search', { input: { account_id: 'acc-server-other', query: 'needle', search_id: 's' } }))
    .toMatchObject({ hits: { length: 2 } });
});


it('loads an evicted body through the normal body command and then keeps it cached', async () => {
  const message_id = 'm-server-acc-work-true';
  const before = await sendCommand<Array<{ body_loaded: boolean }>>('list_message_bodies', { input: { message_ids: [message_id] } });
  expect(before[0]!.body_loaded).toBe(false);
  const loaded = await sendCommand('load_message_body', { input: { message_id } });
  expect(loaded).toEqual({ body_text: 'Server search needle', body_html: null, fetched: true });
  expect(await sendCommand('load_message_body', { input: { message_id } })).toEqual({
    body_text: 'Server search needle', body_html: null, fetched: false,
  });
  const after = await sendCommand<Array<{ body_loaded: boolean }>>('list_message_bodies', { input: { message_ids: [message_id] } });
  expect(after[0]!.body_loaded).toBe(true);
});
