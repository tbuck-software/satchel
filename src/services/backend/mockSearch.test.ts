import { describe, expect, it } from 'vitest';
import { matchesMockSearch, planIsEmpty, planMockSearch } from './mockSearch';
import type { Message, Thread } from '@/types/mail';

function message(over: Partial<Message> = {}): Message {
  return {
    id: 'm', threadId: 't', from: { name: 'Ann', email: 'ann@example.com' }, to: [], subject: 'Invoice March',
    bodyText: 'please pay', timestamp: '2026-03-01T00:00:00Z', isRead: false, attachments: [], ...over,
  } as Message;
}
const thread = { id: 't', accountId: 'a', workflowState: 'inbox', isStarred: false, hasAttachments: false, mailboxNames: ['Inbox'] } as Thread;
const hit = (query: string, msg: Message = message(), th: Thread = thread) => matchesMockSearch(planMockSearch(query), {
  message: msg, thread: th, accountText: 'me@example.com work desk', inWorkflowFilter: (state, filter) => state === filter,
});

describe('mock search language', () => {
  it('binds AND tighter than OR and distributes groups', () => {
    expect(planMockSearch('a b OR c d').branches).toHaveLength(2);
    expect(hit('pizza OR invoice')).toBe(true);
    expect(hit('from:bob OR from:ann')).toBe(true);
    expect(hit('invoice from:bob OR pizza')).toBe(false);
    expect(hit('(from:bob OR from:ann) invoice')).toBe(true);
  });

  it('negates inside alternatives and groups', () => {
    expect(hit('pizza OR -march')).toBe(false);
    expect(hit('pizza OR -april')).toBe(true);
    expect(hit('invoice -(april OR pay)')).toBe(false);
  });

  it('degrades malformed input', () => {
    expect(hit('invoice OR')).toBe(true);
    expect(hit('(invoice')).toBe(true);
    expect(planIsEmpty(planMockSearch('( ) OR ()'))).toBe(true);
    expect(planIsEmpty(planMockSearch('-march'))).toBe(true);
  });

  it('knows the extended operators', () => {
    const withFile = message({ attachments: [{ id: 'x', filename: 'Report.PDF', contentType: 'a/b', size: 3_000_000 }] });
    expect(hit('filename:*.pdf', withFile)).toBe(true);
    expect(hit('filename:*.jpg', withFile)).toBe(false);
    expect(hit('larger:1M', withFile)).toBe(true);
    expect(hit('smaller:1M', withFile)).toBe(false);
    expect(hit('account:"work desk"')).toBe(true);
    expect(hit('account:corp')).toBe(false);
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
});
