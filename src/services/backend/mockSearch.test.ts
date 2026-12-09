import { describe, expect, it } from 'vitest';
import { matchesMockSearch, planIsEmpty, planMockRemoteSearch, planMockSearch, type MockRemoteAccount } from './mockSearch';
import type { Message, Thread } from '@/types/mail';

function message(over: Partial<Message> = {}): Message {
  return {
    id: 'm', threadId: 't', from: { name: 'Ann', email: 'ann@example.com' }, to: [], subject: 'Invoice March',
    bodyText: 'please pay', timestamp: '2026-03-01T00:00:00Z', isRead: false, attachments: [], ...over,
  } as Message;
}
const thread = { id: 't', accountId: 'a', workflowState: 'inbox', isStarred: false, hasAttachments: false, mailboxNames: ['Inbox'] } as Thread;
const hit = (query: string, msg: Message = message(), th: Thread = thread, listId?: string) => matchesMockSearch(planMockSearch(query), {
  message: msg, thread: th, accountText: 'me@example.com work desk studio mail', listId, inWorkflowFilter: (state, filter) => state === filter,
});
const file = (filename: string, size: number) => ({ id: filename, filename, contentType: 'a/b', size });

describe('mock search language', () => {
  it('binds AND tighter than OR and distributes groups', () => {
    expect(planMockSearch('a b OR c d').branches).toHaveLength(2);
    expect(hit('pizza OR invoice')).toBe(true);
    expect(hit('from:bob OR from:ann')).toBe(true);
    expect(hit('invoice from:bob OR pizza')).toBe(false);
    expect(hit('(from:bob OR from:ann) invoice')).toBe(true);
  });

  it('negates operators as predicates, words as exclusions', () => {
    expect(hit('pizza OR -march')).toBe(false);
    expect(hit('pizza OR -april')).toBe(true);
    expect(hit('invoice -(april OR pay)')).toBe(false);
    expect(hit('-(is:read OR is:done)')).toBe(true);
    expect(hit('-(is:unread OR is:done)')).toBe(false);
    expect(hit('-from:ann')).toBe(false);
    expect(hit('-from:bob')).toBe(true);
    expect(hit('-has:attachment')).toBe(true);
    expect(hit('-larger:1k')).toBe(true);
    expect(hit('invoice -is:read')).toBe(true);
    expect(hit('invoice -is:unread')).toBe(false);
    // The spelling is never searched as a word.
    expect(planMockSearch('-is:read').branches[0]!.excluded).toEqual([]);
  });

  it('keeps every repeated condition', () => {
    const big = message({ attachments: [file('a.txt', 10 << 20), file('b.pdf', 1)] });
    expect(hit('larger:5M (larger:1k OR is:done)', big)).toBe(true);
    expect(hit('larger:50M (larger:1k OR is:done)', big)).toBe(false);
    expect(hit('larger:5M larger:50M', big)).toBe(false);
    expect(hit('filename:a.txt filename:b.pdf', big)).toBe(true);
    expect(hit('filename:a.txt filename:c.pdf', big)).toBe(false);
    expect(hit('account:work account:desk')).toBe(true);
    expect(hit('account:work account:nobody')).toBe(false);
    expect(hit('after:2026-03-01 after:2026-03-02')).toBe(false);
    expect(hit('before:2026-03-09 before:2026-03-01')).toBe(false);
  });

  it('closes a group after a quoted value and falls back on unclosed groups', () => {
    expect(planMockSearch('(from:ann OR subject:"Board meeting") is:unread').branches).toHaveLength(2);
    expect(hit('(from:bob OR subject:"invoice march") is:unread')).toBe(true);
    expect(hit('(subject:"a)" OR invoice)')).toBe(true);
    const plan = planMockSearch('(invoice OR nothing');
    expect(plan.branches).toHaveLength(1);
    expect(plan.branches[0]!.text).toEqual(['invoice', 'nothing']);
    expect(plan.warnings).toEqual([{ operator: 'or', value: 'unbalanced' }]);
    expect(hit('(invoice OR nothing')).toBe(false);
  });

  it('degrades malformed input', () => {
    expect(hit('invoice OR')).toBe(true);
    expect(hit('OR OR invoice')).toBe(true);
    expect(planIsEmpty(planMockSearch('( ) OR ()'))).toBe(true);
    expect(planIsEmpty(planMockSearch('-march'))).toBe(true);
  });

  it('bounds nesting depth and alternatives', () => {
    const depth = 50_000;
    const plan = planMockSearch(`${'( '.repeat(depth)}invoice${' )'.repeat(depth)}`);
    expect(plan.branches).toHaveLength(1);
    expect(plan.warnings).toEqual([{ operator: 'or', value: 'too_complex' }]);
    const wide = planMockSearch(Array.from({ length: 3000 }, (_, i) => `w${i}`).join(' OR '));
    expect(wide.branches).toHaveLength(16);
    expect(wide.warnings).toEqual([{ operator: 'or', value: 'too_complex' }]);
  });

  it('turns an age beyond the calendar into a warning, not an exception', () => {
    for (const age of ['999999999999d', '9223372036854775807y', '99999999999999999999w']) {
      const plan = planMockSearch(`invoice older_than:${age} newer_than:${age}`);
      expect(plan.warnings.map((w) => w.operator)).toEqual(['older_than', 'newer_than']);
      expect(plan.branches[0]!.ops).toEqual([]);
    }
  });

  it('knows the extended operators', () => {
    const withFile = message({ attachments: [file('Report.PDF', 3_000_000)] });
    expect(hit('filename:*.pdf', withFile)).toBe(true);
    expect(hit('filename:*.jpg', withFile)).toBe(false);
    expect(hit('larger:1M', withFile)).toBe(true);
    expect(hit('smaller:1M', withFile)).toBe(false);
    // No attachments, no stored size: matches neither bound, as in the store.
    expect(hit('larger:1')).toBe(false);
    expect(hit('smaller:1g')).toBe(false);
    expect(hit('account:"work desk"')).toBe(true);
    expect(hit('account:studio')).toBe(true);
    expect(hit('account:corp')).toBe(false);
    expect(hit('list:news', message(), thread, 'news.example.com')).toBe(true);
    expect(hit('list:news')).toBe(false);
    expect(hit('is:read')).toBe(false);
    expect(hit('is:unread')).toBe(true);
    expect(hit('is:done', message(), { ...thread, workflowState: 'done' })).toBe(true);
    expect(hit('older_than:1d')).toBe(true);
    expect(hit('newer_than:1d')).toBe(false);
  });

  it('warns about unusable values and keeps the rest', () => {
    const plan = planMockSearch('larger:big newer_than:2026-01-01 invoice');
    expect(plan.warnings.map((w) => w.operator)).toEqual(['larger', 'newer_than']);
    expect(plan.branches[0]!.text).toEqual(['invoice']);
  });

  it('reports a stray closing bracket but keeps f(x) a word', () => {
    expect(planMockSearch('(pizza OR lunch))').warnings).toEqual([{ operator: 'or', value: 'unbalanced' }]);
    expect(planMockSearch('(pizza OR lunch))').branches[0]!.text).toEqual(['pizza', 'lunch']);
    expect(planMockSearch('f(x) pizza').warnings).toEqual([]);
    expect(planMockSearch('f(x) pizza').branches[0]!.text).toEqual(['f(x)', 'pizza']);
    expect(planMockSearch('(f(x) OR pizza)').warnings).toEqual([]);
    expect(planMockSearch('pizza :)').warnings).toEqual([]);
  });

  it('keeps the time of day on a date bound', () => {
    const ops = planMockSearch('after:2026-03-01T10:00:00Z before:2026-03-01T12:00:00Z').branches[0]!.ops;
    expect(ops.map((op) => op.value)).toEqual(['2026-03-01T10:00:00Z', '2026-03-01T12:00:00Z']);
    expect(hit('after:2026-03-01T10:00:00Z before:2026-03-01T12:00:00Z', message({ timestamp: '2026-03-01T11:00:00Z' }))).toBe(true);
    expect(hit('after:2026-03-01T10:00:00Z before:2026-03-01T12:00:00Z', message({ timestamp: '2026-03-01T13:00:00Z' }))).toBe(false);
  });

  it('plans provider search like the backend', () => {
    const gmail: MockRemoteAccount = { accountText: 'me@corp.test work', provider: 'gmail', workflowLabels: false };
    const graph: MockRemoteAccount = { ...gmail, provider: 'outlook' };
    const remote = (q: string, account = gmail) => planMockRemoteSearch(planMockSearch(q), account).plan;
    expect(remote('a -(account:work OR (is:read from:ann))')).toBeNull();
    expect(remote('a (is:read OR is:unread)', graph)).toBeNull();
    expect(remote('a is:read OR b', graph)!.branches).toHaveLength(1);
    expect(remote('a account:other')).toBeNull();
    expect(remote('-a')).toBeNull();
    expect(remote('a is:done')).toBeNull();
    expect(remote('a is:done', { ...gmail, workflowLabels: true })).not.toBeNull();
    expect(remote('a after:2026-03-01T10:00:00Z', graph)).toBeNull();
    expect(remote('a after:2026-03-01T10:00:00Z')).not.toBeNull();
    expect(remote('a after:2026-03-01', graph)).not.toBeNull();
    expect(remote('-is:read')).not.toBeNull();
    const refused = (q: string, account = graph) => planMockRemoteSearch(planMockSearch(q), account).unsupported;
    expect(refused('is:flagged list:dev in:inbox a')).toEqual(['is:starred', 'list:', 'in:inbox']);
    expect(refused('is:read account:elsewhere')).toEqual([]);
    expect(refused('a is:done', gmail)).toEqual(['is:done']);
  });
});
