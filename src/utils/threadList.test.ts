import { reactive } from 'vue';
import { describe, expect, it } from 'vitest';
import type { Thread } from '@/types/mail';
import {
  toThreadModel,
  buildContactSummaries,
  buildNewSenderStack,
  buildTopContactSummaries,
  collectNewSenderThreadIds,
  buildPriorityCardEntry,
  buildSmartDateGroupedEntries,
  buildLaterSections,
  layoutPhoneInbox,
  PHONE_PRIORITY_CARD_MAX_THREADS,
  compareLaterThreads,
  isNewSenderThread,
  isVisibleInCurrentScope,
  matchesMailboxFilter,
  PRIORITY_CARD_MAX_THREADS,
  threadSentParticipants,
} from './threadList';
import type { SmartInboxBucketGroup, ThreadListEntry } from './threadList';

function thread(input: Partial<Thread> & Pick<Thread, 'id' | 'participants'>): Thread {
  return {
    id: input.id,
    accountId: 'acc-1',
    subject: input.subject ?? 'Betreff',
    participants: input.participants,
    sentParticipants: input.sentParticipants,
    snippet: input.snippet ?? 'Vorschau',
    lastMessageAt: input.lastMessageAt ?? '2026-08-24T15:08:00Z',
    lastMessageAtMs: Date.parse(input.lastMessageAt ?? '2026-08-24T15:08:00Z'),
    messageCount: input.messageCount ?? 1,
    unreadCount: input.unreadCount ?? 1,
    hasAttachments: input.hasAttachments ?? false,
    workflowState: input.workflowState ?? 'inbox',
    priority: input.priority ?? 0,
    isStarred: input.isStarred ?? false,
    hasInvite: input.hasInvite ?? false,
    mailboxNames: input.mailboxNames ?? ['INBOX'],
    category: input.category,
    senderKnown: input.senderKnown ?? false,
  };
}

const emptyRecords = {} as Record<string, never>;

function isNew(
  candidate: Thread,
  overrides: {
    acceptedSenders?: Record<string, true>;
    acceptedDomains?: Record<string, true>;
    dismissedNewSenders?: Record<string, string>;
  } = {},
): boolean {
  return isNewSenderThread(
    candidate,
    emptyRecords as never,
    overrides.acceptedSenders ?? {},
    overrides.acceptedDomains ?? {},
    null,
    overrides.dismissedNewSenders ?? {},
    new Set(['me@example.com']),
  );
}

describe('isNewSenderThread', () => {
  it('reviews an unknown promotions sender even though the mail is bulk-classified', () => {
    const phishing = thread({
      id: 'n26',
      participants: [{ name: 'N26', email: 'kundensicherheitscenter@hashtagmediapoint.com' }],
      category: 'promotions',
    });

    expect(isNew(phishing)).toBe(true);
  });

  it('reviews unknown updates and social senders as well', () => {
    const updates = thread({
      id: 'updates',
      participants: [{ name: 'Shop', email: 'kundenservice@lookalike-shop.example' }],
      category: 'updates',
    });
    const social = thread({
      id: 'social',
      participants: [{ name: 'Netz', email: 'community@netzw.example' }],
      category: 'social',
    });

    expect(isNew(updates)).toBe(true);
    expect(isNew(social)).toBe(true);
  });

  it('still reviews an unknown personal sender', () => {
    const personal = thread({
      id: 'personal',
      participants: [{ name: 'Neue Person', email: 'person@example.com' }],
      category: 'personal',
    });

    expect(isNew(personal)).toBe(true);
  });

  it('keeps machine-shaped bulk senders out of the review', () => {
    const newsletter = thread({
      id: 'newsletter',
      participants: [{ name: 'Weekly Deals', email: 'newsletter@shop.example' }],
      category: 'promotions',
    });

    expect(isNew(newsletter)).toBe(false);
  });

  it('skips accepted senders and domains', () => {
    const candidate = thread({
      id: 'accepted',
      participants: [{ name: 'N26', email: 'kundensicherheitscenter@hashtagmediapoint.com' }],
      category: 'promotions',
    });

    expect(isNew(candidate, { acceptedSenders: { 'kundensicherheitscenter@hashtagmediapoint.com': true } })).toBe(false);
    expect(isNew(candidate, { acceptedDomains: { 'hashtagmediapoint.com': true } })).toBe(false);
  });

  it('skips senders dismissed through the message date', () => {
    const candidate = thread({
      id: 'dismissed',
      participants: [{ name: 'N26', email: 'kundensicherheitscenter@hashtagmediapoint.com' }],
      category: 'promotions',
    });

    expect(
      isNew(candidate, { dismissedNewSenders: { 'kundensicherheitscenter@hashtagmediapoint.com': '2026-08-25T00:00:00Z' } }),
    ).toBe(false);
  });
});

function newSenderIds(threads: Thread[]): Set<string> {
  return collectNewSenderThreadIds(threads, {
    senderBuckets: emptyRecords as never,
    acceptedSenders: {},
    acceptedDomains: {},
    senderReviewStartedAt: null,
    dismissedNewSenders: {},
    ownEmails: new Set(['me@example.com']),
  });
}

describe('buildNewSenderStack', () => {
  it('pulls an unknown promotions sender into the review stack', () => {
    const phishing = thread({
      id: 'n26',
      participants: [{ name: 'N26', email: 'kundensicherheitscenter@hashtagmediapoint.com' }],
      category: 'promotions',
      subject: 'Sicherheitswarnung',
    });

    const stack = buildNewSenderStack([phishing], newSenderIds([phishing]));

    expect(stack?.senders.map((sender) => sender.senderEmail)).toEqual([
      'kundensicherheitscenter@hashtagmediapoint.com',
    ]);
  });

  it('keeps the raw display name for the spoofing check', () => {
    const phishing = thread({
      id: 'n26',
      participants: [{ name: 'N26', email: 'kundensicherheitscenter@hashtagmediapoint.com' }],
      category: 'promotions',
    });
    const honest = thread({
      id: 'honest',
      participants: [{ name: 'Neue Person', email: 'person@example.com' }],
    });

    const stack = buildNewSenderStack([phishing, honest], newSenderIds([phishing, honest]));

    const byEmail = new Map(stack?.senders.map((sender) => [sender.senderEmail, sender]));
    expect(byEmail.get('kundensicherheitscenter@hashtagmediapoint.com')?.displayName).toBe('N26');
    expect(byEmail.get('person@example.com')?.displayName).toBe('Neue Person');
  });
});

describe('collectNewSenderThreadIds', () => {
  it('matches the per-thread test, review start and dismissals included', () => {
    const candidates = [
      thread({ id: 'old', participants: [{ name: 'Alt', email: 'alt@example.com' }], lastMessageAt: '2026-08-01T10:00:00Z' }),
      thread({ id: 'new', participants: [{ name: 'Neu', email: 'neu@example.com' }], lastMessageAt: '2026-08-20T10:00:00Z' }),
      thread({ id: 'dismissed', participants: [{ name: 'Weg', email: 'weg@example.com' }], lastMessageAt: '2026-08-20T10:00:00Z' }),
      thread({ id: 'again', participants: [{ name: 'Weg', email: 'weg@example.com' }], lastMessageAt: '2026-08-24T10:00:00Z' }),
      thread({ id: 'starred', participants: [{ name: 'Stern', email: 'stern@example.com' }], isStarred: true }),
    ];
    const inputs = {
      senderBuckets: emptyRecords as never,
      acceptedSenders: {},
      acceptedDomains: {},
      senderReviewStartedAt: '2026-08-10T00:00:00Z',
      dismissedNewSenders: { 'weg@example.com': '2026-08-21T00:00:00Z' },
      ownEmails: new Set(['me@example.com']),
    };

    const ids = collectNewSenderThreadIds(candidates, inputs);

    expect([...ids]).toEqual(candidates
      .filter((entry) => isNewSenderThread(
        entry,
        inputs.senderBuckets,
        inputs.acceptedSenders,
        inputs.acceptedDomains,
        inputs.senderReviewStartedAt,
        inputs.dismissedNewSenders,
        inputs.ownEmails,
      ))
      .map((entry) => entry.id));
    expect([...ids]).toEqual(['new', 'again']);
  });
});

describe('buildTopContactSummaries', () => {
  const ownEmails = new Set(['me@example.com']);

  it('returns the head of the full projection without the excluded addresses', () => {
    const threads: Thread[] = [];
    for (let index = 0; index < 400; index += 1) {
      // Uneven counts with ties, so the order rests on every tie-breaker.
      const contact = (index * 7) % 23;
      threads.push(thread({
        id: `t-${index}`,
        participants: [{ name: `Person ${contact % 5}`, email: `p${contact}@example.com` }],
        sentParticipants: [{ name: `Person ${contact % 5}`, email: `p${contact}@example.com` }],
        messageCount: 1 + (index % 3),
        lastMessageAt: new Date(1_700_000_000_000 + (index % 9) * 60_000).toISOString(),
      }));
    }
    const full = buildContactSummaries(threads, ownEmails);
    const excluded = new Set([full[0]!.email, full[3]!.email]);

    expect(buildTopContactSummaries(threads, ownEmails, 5, excluded))
      .toEqual(full.filter((contact) => !excluded.has(contact.email)).slice(0, 5));
    expect(buildTopContactSummaries(threads, ownEmails, 5)).toEqual(full.slice(0, 5));
    expect(buildTopContactSummaries(threads, ownEmails, 0)).toEqual([]);
  });
});

describe('buildContactSummaries', () => {
  const ownEmails = new Set(['me@example.com']);

  /** Wrap threads so every `threadSentParticipants` call is observable. */
  function countSentParticipantReads(source: Thread[]): { threads: Thread[]; reads: () => number } {
    let reads = 0;
    const threads = source.map((entry) => {
      const sent = entry.sentParticipants;
      const copy = { ...entry } as Thread;
      Object.defineProperty(copy, 'sentParticipants', {
        get() {
          reads += 1;
          return sent;
        },
        enumerable: true,
      });
      return copy;
    });
    return { threads, reads: () => reads };
  }

  function syntheticThreads(count: number, contactCount: number): Thread[] {
    const threads: Thread[] = [];
    for (let index = 0; index < count; index += 1) {
      const contact = index % contactCount;
      threads.push(thread({
        id: `t-${index}`,
        subject: `Betreff ${index}`,
        participants: [
          { name: `Person ${contact}`, email: `person${contact}@example.com` },
          { name: 'Ich', email: 'me@example.com' },
        ],
        sentParticipants: [{ name: `Person ${contact}`, email: `person${contact}@example.com` }],
        messageCount: 1 + (index % 4),
        lastMessageAt: new Date(1_700_000_000_000 + index * 60_000).toISOString(),
        lastMessageAtMs: Date.parse(new Date(1_700_000_000_000 + index * 60_000).toISOString()),
      }));
    }
    return threads;
  }

  it('reads the sent participants of every thread exactly once', () => {
    const { threads, reads } = countSentParticipantReads(syntheticThreads(3000, 300));

    buildContactSummaries(threads, ownEmails);

    // Was 2N: once via collectConversationContactEmails, once in the main loop.
    expect(reads()).toBe(3000);
  });

  it('costs less than the projection with its second participant pass', () => {
    const threads = reactive(syntheticThreads(3000, 300)) as Thread[];
    // What the projection used to do on top of its own pass: collect every
    // conversation address first, walking `threadSentParticipants` a second
    // time for every thread.
    const withSecondPass = () => {
      const emails = new Set<string>();
      for (const entry of threads) {
        for (const participant of threadSentParticipants(entry, ownEmails)) {
          if (participant.email.includes('@')) emails.add(participant.email);
        }
      }
      return buildContactSummaries(threads, ownEmails);
    };

    const singlePass: number[] = [];
    const doublePass: number[] = [];
    // Interleaved so a busy machine skews both series, not the comparison.
    for (let run = 0; run < 51; run += 1) {
      const startedSingle = performance.now();
      buildContactSummaries(threads, ownEmails);
      const elapsedSingle = performance.now() - startedSingle;

      const startedDouble = performance.now();
      withSecondPass();
      const elapsedDouble = performance.now() - startedDouble;

      if (run >= 20) {
        singlePass.push(elapsedSingle);
        doublePass.push(elapsedDouble);
      }
    }

    const median = (samples: number[]) => {
      const sorted = [...samples].sort((a, b) => a - b);
      return sorted[Math.floor(sorted.length / 2)]!;
    };
    const now = median(singlePass);
    const before = median(doublePass);

    // Absolute medians on an idle machine, N = 3000 behind reactive():
    // 18.7 ms before the rewrite, 7.5 ms after (issue baseline: 21.9 ms,
    // budget 17 ms). Under a parallel test run both grow by the same factor,
    // so only the ratio is asserted here.
    console.info(`buildContactSummaries median: ${now.toFixed(2)} ms, second pass: ${before.toFixed(2)} ms`);
    expect(now).toBeLessThan(before * 0.8);
  }, 30_000);
});

function priorityBucket(threads: Thread[], serverCount: number): SmartInboxBucketGroup {
  return {
    id: 'bucket-priority',
    key: 'priority',
    label: 'Priorität',
    tone: 'priority',
    count: serverCount,
    unreadCount: serverCount,
    threadIds: threads.map((entry) => entry.id),
    previewText: '',
    previewItems: [],
    threads,
  };
}

describe('buildPriorityCardEntry', () => {
  it('folds only what it is actually holding back', () => {
    const threads = Array.from({ length: 9 }, (_, index) =>
      thread({ id: `t-${index}`, participants: [{ name: 'A', email: 'a@example.test' }] }));

    const card = buildPriorityCardEntry(priorityBucket(threads, 9));

    expect(card.threads).toHaveLength(PRIORITY_CARD_MAX_THREADS);
    expect(card.hiddenCount).toBe(9 - PRIORITY_CARD_MAX_THREADS);
  });

  /**
   * The count is the server's answer, the rows come from the loaded window.
   * When the SQL classifier sees threads the local one does not, the card used
   * to render a header and "+9 more" with nothing between them — a fold over
   * an empty card.
   */
  it('promises no hidden rows when it has none to show', () => {
    const card = buildPriorityCardEntry(priorityBucket([], 9));

    expect(card.threads).toHaveLength(0);
    expect(card.hiddenCount).toBe(0);
  });
});

describe('layoutPhoneInbox', () => {
  const priorityThreads = Array.from({ length: 6 }, (_, index) =>
    thread({ id: `prio-${index}`, priority: 3, participants: [{ name: 'A', email: 'a@example.test' }] }));
  const review = { kind: 'new-sender-stack', id: 'new-sender-stack' } as ThreadListEntry;
  const today = { kind: 'date-header', id: 'date-today', label: 'Today', count: 0, threadIds: [] } as ThreadListEntry;

  it('folds Priority to two rows and one row to the rest', () => {
    const entries = [review, buildPriorityCardEntry(priorityBucket(priorityThreads, 6)), today];

    const laidOut = layoutPhoneInbox(entries);

    const card = laidOut[0] as Extract<ThreadListEntry, { kind: 'priority-card' }>;
    expect(PHONE_PRIORITY_CARD_MAX_THREADS).toBe(2);
    expect(card.threads.map((entry) => entry.id)).toEqual(['prio-0', 'prio-1']);
    // The fold counts from the bucket, as the desktop card does.
    expect(card.hiddenCount).toBe(4);
    expect(laidOut.map((entry) => entry.kind)).toEqual(['priority-card', 'new-sender-stack', 'date-header']);
    // The store's entries stay the desktop's.
    expect((entries[1] as typeof card).threads).toHaveLength(PRIORITY_CARD_MAX_THREADS);
  });

  it('leaves a short card and the other entries as they are', () => {
    const short = buildPriorityCardEntry(priorityBucket(priorityThreads.slice(0, 2), 2));

    const laidOut = layoutPhoneInbox([short, today]);

    expect(laidOut[0]).toBe(short);
    expect(laidOut[1]).toBe(today);
  });

  it('moves New senders below the priority block, before the first day', () => {
    const card = buildPriorityCardEntry(priorityBucket(priorityThreads, 6));

    expect(layoutPhoneInbox([review, card, today]).map((entry) => entry.kind))
      .toEqual(['priority-card', 'new-sender-stack', 'date-header']);
    // Without Priority the review keeps the top.
    expect(layoutPhoneInbox([review, today])).toEqual([review, today]);
  });
});

describe('buildSmartDateGroupedEntries', () => {
  /** Mail of a day first, that day's bundles after it, then the next day. */
  it('lists the day\'s own mail before its bundles', () => {
    const startOfToday = new Date();
    startOfToday.setHours(0, 0, 0, 0);
    const at = (ms: number) => new Date(ms).toISOString();
    const person = (name: string) => [{ name, email: `${name.toLowerCase()}@example.test` }];
    const threads = [
      thread({ id: 'today-1', participants: person('Lena'), lastMessageAt: at(startOfToday.getTime() + 60_000) }),
      thread({ id: 'today-2', participants: person('Marco'), lastMessageAt: at(startOfToday.getTime() + 30_000) }),
      thread({ id: 'yesterday-1', participants: person('Ana'), lastMessageAt: at(startOfToday.getTime() - 6 * 3_600_000) }),
    ];
    const folderRow = { kind: 'folder-row' as const, id: 'smart-folders', folders: [] };

    const entries = buildSmartDateGroupedEntries(threads, folderRow);

    expect(entries.map((entry) => entry.id)).toEqual([
      'date-today',
      'thread-today-1',
      'thread-today-2',
      'smart-folders',
      'date-yesterday',
      'thread-yesterday-1',
    ]);
  });
});

describe('backend-normalized subject', () => {
  it('preserves the wire subject and consumes the normalized display field verbatim', () => {
    const model = toThreadModel({
      id: 'localized', account_id: 'acc-1', subject: 'SV: Odp: Quarterly Plan',
      normalized_subject: 'Quarterly Plan', snippet: '', last_message_date: '2026-10-13T10:00:00Z',
      message_count: 1, workflow_state: 'inbox', unread_count: 0, has_attachments: false,
      priority: 0, participants: '[]', mailbox_names: '[]',
    }, []);
    expect(model.subject).toBe('SV: Odp: Quarterly Plan');
    expect(model.normalizedSubject).toBe('Quarterly Plan');
  });
});

describe('Later', () => {
  const person = [{ name: 'Ada', email: 'ada@example.com' }];
  const later = (id: string, values: Partial<Thread>) => Object.assign(thread({ id, participants: person }), values);

  it('lists the next snoozed mail to return first, then the longest wait', () => {
    const rows = [
      later('waiting-new', { workflowState: 'waiting', workflowChangedAt: '2026-10-26T09:00:00Z' }),
      later('snoozed-late', { workflowState: 'snoozed', snoozeUntil: '2026-11-02T08:00:00Z' }),
      later('waiting-old', { workflowState: 'waiting', workflowChangedAt: '2026-10-20T09:00:00Z' }),
      later('snoozed-soon', { workflowState: 'snoozed', snoozeUntil: '2026-10-28T08:00:00Z' }),
    ].sort(compareLaterThreads);

    expect(rows.map((row) => row.id)).toEqual(['snoozed-soon', 'snoozed-late', 'waiting-old', 'waiting-new']);
    expect(buildLaterSections(rows).map((section) => [section.key, section.threads.length])).toEqual([
      ['later-snoozed', 2],
      ['later-waiting', 2],
    ]);
  });

  it('leaves out a section with nothing in it', () => {
    const rows = [later('waiting', { workflowState: 'waiting' })];

    expect(buildLaterSections(rows).map((section) => section.key)).toEqual(['later-waiting']);
  });
});

describe('the Feeds list', () => {
  it('keeps a feed article that sits in a Feed folder and drops a finished one', () => {
    const feeds = { kind: 'section', value: 'feeds' } as const;
    const article = thread({ id: 'a', participants: [], mailboxNames: ['Feed'] });

    expect(matchesMailboxFilter(article, feeds)).toBe(true);
    expect(matchesMailboxFilter({ ...article, workflowState: 'done' }, feeds)).toBe(false);
  });
});

describe('the folder-only sections', () => {
  const states = ['inbox', 'todo', 'done', 'snoozed', 'aside', 'waiting'] as const;

  it.each([
    ['drafts', 'Drafts'],
    ['sent', 'Sent'],
    ['trash', 'Trash'],
    ['spam', 'Spam'],
  ] as const)('list every thread in %s, whatever its workflow state', (section, folder) => {
    const filter = { kind: 'section', value: section } as const;
    for (const workflowState of states) {
      const row = thread({ id: workflowState, participants: [], mailboxNames: ['INBOX', folder], workflowState });
      expect(matchesMailboxFilter(row, filter), workflowState).toBe(true);
      expect(isVisibleInCurrentScope(row, 'all', filter), workflowState).toBe(true);
    }
    expect(matchesMailboxFilter(thread({ id: 'elsewhere', participants: [], mailboxNames: ['INBOX'] }), filter)).toBe(false);
  });

  it('keep finished and deferred conversations out of the Inbox and other folders', () => {
    const inbox = { kind: 'section', value: 'inbox' } as const;
    const notifications = { kind: 'section', value: 'notifications' } as const;
    const folder = { kind: 'folder', value: 'Projects' } as const;
    for (const workflowState of ['done', 'snoozed', 'aside'] as const) {
      const row = thread({ id: workflowState, participants: [], mailboxNames: ['INBOX', 'Updates', 'Projects'], workflowState });
      expect(isVisibleInCurrentScope(row, 'all', inbox), workflowState).toBe(false);
      expect(matchesMailboxFilter(row, notifications), workflowState).toBe(false);
      expect(isVisibleInCurrentScope(row, 'all', folder), workflowState).toBe(false);
    }
  });
});
