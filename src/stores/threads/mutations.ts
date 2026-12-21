import type { Ref } from 'vue';
import {
  backendBlockSender,
  backendCommandsAvailable,
  backendDismissMobileNotifications,
  backendMarkThreadsNotSpam,
  backendMarkThreadsSpam,
  backendSetSenderPreference,
  backendSetThreadCategory,
  backendSetThreadPriority,
  backendSetThreadsMuted,
  backendSetThreadsRead,
  backendSetThreadsStarred,
  backendTrashThreads,
  backendUndoThreadsRead,
  backendUpdateThreadOrganization,
  type BackendBlockedSender,
  type BackendListThreadsInput,
  type BackendNotSpamReceipt,
  type BackendReadUndoReceipt,
  type BackendSmartInboxSummary,
  type BackendThreadReadResult,
  type BackendTrashReceipt,
} from '@/services/backend';
import type { Thread } from '@/types/mail';
import type { InboxSenderBucket } from '@/stores/settings';
import type { ThreadCollection } from '@/stores/threads/collection';
import type { ThreadFilterBuckets } from '@/stores/threads/filter-buckets';
import { primarySenderEmail } from '@/utils/threadList';

type MutationFilter = Pick<ThreadFilterBuckets, 'newSenderStack' | 'compareThreads'>;

export interface ThreadMutationsDependencies {
  collection: ThreadCollection;
  filter: MutationFilter;
  settings: {
    dismissedNewSenders(): Record<string, string>;
    setDismissedNewSender(email: string, throughDate: string | null): void;
    setSenderInboxBucket(email: string, bucket: InboxSenderBucket): void;
  };
  smartInboxSummary: Ref<BackendSmartInboxSummary | null>;
  buildBackendThreadListInput(): BackendListThreadsInput;
  threadListInputKey(input: BackendListThreadsInput): string;
  serializeMutation<T>(run: () => Promise<T>): Promise<T>;
  trackListWrite<T>(write: () => Promise<T>, threadIds: readonly string[]): Promise<T>;
  load(): Promise<void>;
  refreshHead(): Promise<void>;
  reloadMailboxes(): void | Promise<void>;
  adjustMailboxUnread(
    changes: Array<{ accountId: string; mailboxNames: string[]; workflowState: string; delta: number }>,
  ): void;
  trackMailboxUnreadWrite<T>(write: () => Promise<T>): Promise<T>;
}

/** One pass over the array instead of one per outcome. */
function partitionThreads(
  source: readonly Thread[],
  targetIds: ReadonlySet<string>,
): { removed: Thread[]; retained: Thread[] } {
  const removed: Thread[] = [];
  const retained: Thread[] = [];
  for (const thread of source) {
    if (targetIds.has(thread.id)) removed.push(thread);
    else retained.push(thread);
  }
  return { removed, retained };
}

/**
 * Optimistic thread mutations and read-reconcile batching, loaded on the first
 * write rather than at first paint.
 */
export function createThreadMutations({
  collection,
  filter,
  settings,
  smartInboxSummary,
  buildBackendThreadListInput,
  threadListInputKey,
  serializeMutation,
  trackListWrite,
  load,
  refreshHead,
  reloadMailboxes,
  adjustMailboxUnread,
  trackMailboxUnreadWrite,
}: ThreadMutationsDependencies) {
  const threads = collection.threads;

  /**
   * `alwaysRollBack` keeps the contract of writes that used to roll back and
   * rethrow even without a backend, instead of keeping the local echo.
   */
  async function writeOptimistically(
    patches: { id: string; values: Partial<Thread> }[],
    write: () => Promise<unknown>,
    { alwaysRollBack = false }: { alwaysRollBack?: boolean } = {},
  ) {
    return serializeMutation(async () => {
      const previous = patches.flatMap(({ id, values }) => {
        const thread = collection.find(id);
        if (!thread) return [];
        const before = Object.fromEntries(Object.keys(values).map((key) => [key, thread[key as keyof Thread]]));
        // Publish the whole optimistic batch after taking its snapshot.
        return [{ id, before }];
      });
      collection.patchRows(patches);
      try {
        await trackListWrite(write, patches.map(({ id }) => id));
      } catch (error) {
        if (!alwaysRollBack && !backendCommandsAvailable()) return;
        collection.patchRows(previous.map(({ id, before }) => ({ id, values: before })));
        throw error;
      }
    });
  }

  /**
   * Drop rows from the list before a remote move and return the rollback.
   * The rollback only reinserts into the list the rows were taken from: after
   * a scope change they belong to another projection, so the list is
   * refreshed instead.
   */
  function removeOptimistically(targets: ReadonlySet<string>): () => void {
    const scopeKey = threadListInputKey(buildBackendThreadListInput());
    const { removed, retained } = partitionThreads(threads.value, targets);
    collection.replaceAll(retained);
    collection.touch(targets, true);
    const takeBack = collection.noteRemoval(targets);
    return () => {
      takeBack();
      collection.touch(targets, false);
      if (scopeKey !== threadListInputKey(buildBackendThreadListInput())) {
        void refreshHead();
        return;
      }
      const present = new Set(threads.value.map((thread) => thread.id));
      collection.replaceAll([...threads.value, ...removed.filter((thread) => !present.has(thread.id))]
        .sort(filter.compareThreads));
    };
  }

  /**
   * A move a later batch stopped filed only `applied`: the rest goes back
   * into the list, as if the backend had refused it.
   */
  function keepRemoved(
    rollback: () => void,
    receipt: BackendTrashReceipt,
    requested: readonly string[],
  ) {
    const stopped = receipt.stopped_early;
    const queued = new Set(receipt.queued_deletions);
    if (!stopped && queued.size === 0) return;
    rollback();
    removeOptimistically(new Set((stopped?.applied ?? requested).filter((id) => !queued.has(id))));
  }

  async function setPriority(threadId: string, priority: Thread['priority']) {
    if (!collection.find(threadId)) return;
    await writeOptimistically([{ id: threadId, values: { priority } }],
      () => backendSetThreadPriority(threadId, priority), { alwaysRollBack: true });
  }

  async function setThreadsMuted(threadIds: string[], muted: boolean) {
    const normalized = Array.from(new Set(threadIds.map((id) => id.trim()).filter(Boolean)));
    if (normalized.length === 0) return;
    await writeOptimistically(
      normalized.map((id) => ({ id, values: { isMuted: muted, ...(muted ? { unreadCount: 0 } : {}) } })),
      () => backendSetThreadsMuted(normalized, muted),
    );
  }

  /**
   * Starring is a selection action, so the store owns the batch: one optimistic
   * write, one round trip, one rollback if the command refuses the batch.
   */
  async function setThreadsStarred(threadIds: string[], starred: boolean) {
    const normalized = Array.from(new Set(threadIds.map((id) => id.trim()).filter(Boolean)));
    if (normalized.length === 0) return;
    await writeOptimistically(
      normalized.map((id) => ({ id, values: { isStarred: starred } })),
      () => backendSetThreadsStarred(normalized, starred),
    );
  }

  async function setThreadCategory(threadId: string, category: Thread['category']) {
    await writeOptimistically([{ id: threadId, values: { category, smartBucket: undefined } }],
      () => backendSetThreadCategory(threadId, category ?? null));
  }

  /** A sender preference is about the person, so the list is read back rather than patched. */
  async function setSenderCategoryByEmail(
    accountId: string,
    senderEmail: string,
    category: NonNullable<Thread['category']>,
    bucket: InboxSenderBucket,
  ) {
    const normalized = senderEmail.trim().toLowerCase();
    if (!normalized) return;
    await backendSetSenderPreference({ accountId, senderEmail: normalized, category });
    settings.setSenderInboxBucket(normalized, bucket);
    await load();
  }

  async function setSenderPriorityByEmail(
    accountId: string,
    senderEmail: string,
    isPriority: boolean,
  ) {
    const normalized = senderEmail.trim().toLowerCase();
    if (!normalized) return;
    await backendSetSenderPreference({ accountId, senderEmail: normalized, isPriority });
    await load();
  }

  async function setSenderCategory(
    threadId: string,
    category: NonNullable<Thread['category']>,
    bucket: InboxSenderBucket,
  ) {
    const thread = collection.find(threadId);
    const senderEmail = thread ? primarySenderEmail(thread) : '';
    if (thread && senderEmail) {
      await setSenderCategoryByEmail(thread.accountId, senderEmail, category, bucket);
    } else {
      await setThreadCategory(threadId, category);
    }
  }

  async function markThreadsSpam(threadIds: string[]): Promise<BackendTrashReceipt> {
    const targets = new Set(threadIds.map((id) => id.trim()).filter(Boolean));
    const normalized = [...targets];
    const empty: BackendTrashReceipt = { undo_token: null, undo_thread_ids: [], permanently_deleted: [] };
    if (normalized.length === 0) return empty;
    const receipt = await serializeMutation(async () => {
      const rollback = removeOptimistically(targets);
      try {
        const filed = await trackListWrite(() => backendMarkThreadsSpam(normalized), normalized);
        keepRemoved(rollback, filed, normalized);
        return filed;
      } catch (error) {
        if (!backendCommandsAvailable()) return empty;
        rollback();
        throw error;
      }
    });
    // A refresh is not part of the receipt. Undo remains available even
    // if refreshing a projection never settles.
    void Promise.allSettled([refreshHead(), reloadMailboxes()]);
    return receipt;
  }

  /**
   * Not spam clears the mark at once; threads that were in Spam leave a Spam
   * list with the refresh, as they would after any move back to the Inbox.
   */
  async function markThreadsNotSpam(threadIds: string[]): Promise<BackendNotSpamReceipt> {
    const normalized = Array.from(new Set(threadIds.map((id) => id.trim()).filter(Boolean)));
    let receipt: BackendNotSpamReceipt = {
      thread_ids: [], moved_thread_ids: [], undo_token: null, move_receipts: [], restored_thread_ids: [],
    };
    if (normalized.length === 0) return receipt;
    await writeOptimistically(
      normalized.map((id) => ({ id, values: { likelySpam: false, spamMoved: false } })),
      async () => { receipt = await backendMarkThreadsNotSpam(normalized); },
    );
    void Promise.allSettled([refreshHead(), reloadMailboxes()]);
    return receipt;
  }

  /*
   * Reading costs one write per thread. The list, its summary, the sidebar
   * badges and the notification dismissal settle once the reader pauses,
   * not after every message: reading 200 mails was about 1,000 round trips.
   */
  const READ_RECONCILE_MS = 1_500;
  let readReconcileTimer: ReturnType<typeof setTimeout> | null = null;
  const readDismissals = new Set<string>();

  function scheduleReadReconcile() {
    if (readReconcileTimer) clearTimeout(readReconcileTimer);
    readReconcileTimer = setTimeout(() => {
      readReconcileTimer = null;
      const dismissed = [...readDismissals];
      readDismissals.clear();
      if (dismissed.length > 0) void backendDismissMobileNotifications(dismissed).catch(() => {});
      void Promise.allSettled([refreshHead(), reloadMailboxes()]);
    }, READ_RECONCILE_MS);
  }

  function unreadDelta(before: number, after: number): number {
    return (after > 0 ? 1 : 0) - (before > 0 ? 1 : 0);
  }

  type UnreadChange = { thread: Thread; before: number; after: number };

  /** Bucket badges in the Inbox summary count unread messages, not threads. */
  function adjustSummaryUnread(changes: UnreadChange[]) {
    const summary = smartInboxSummary.value;
    if (!summary) return;
    const byId = new Map(changes.map((change) => [change.thread.id, change]));
    smartInboxSummary.value = {
      ...summary,
      buckets: summary.buckets.map((bucket) => {
        let delta = 0;
        const previewItems = bucket.preview_items.map((item) => {
          const change = byId.get(item.id);
          return change ? { ...item, unread_count: change.after } : item;
        });
        for (const change of changes) {
          if (change.thread.smartBucket === bucket.key) delta += change.after - change.before;
        }
        return { ...bucket, unread_count: Math.max(0, bucket.unread_count + delta), preview_items: previewItems };
      }),
    };
  }

  function publishUnreadChanges(changes: UnreadChange[]) {
    if (!changes.length) return;
    collection.patchRows(changes.map(({ thread, after }) => ({
      id: thread.id, values: { unreadCount: after },
    })));
    adjustMailboxUnread(changes.flatMap(({ thread, before, after }) => {
      const delta = unreadDelta(before, after);
      return delta === 0 ? [] : [{
        accountId: thread.accountId,
        mailboxNames: thread.mailboxNames,
        workflowState: thread.workflowState,
        delta,
      }];
    }));
    adjustSummaryUnread(changes);
  }

  function unreadChanges(counts: ReadonlyMap<string, number>): UnreadChange[] {
    return [...counts].flatMap(([id, after]) => {
      const thread = collection.find(id);
      return thread && thread.unreadCount !== after
        ? [{ thread, before: thread.unreadCount, after }]
        : [];
    });
  }

  function publishCommittedRead(counts: ReadonlyMap<string, number>) {
    publishUnreadChanges(unreadChanges(counts));
    for (const [id, count] of counts) {
      if (count === 0) readDismissals.add(id);
      else readDismissals.delete(id);
    }
    scheduleReadReconcile();
  }

  function readCounts(rows: BackendThreadReadResult[]): Map<string, number> {
    return new Map(rows.map(({ thread_id, unread_count }) => [thread_id, unread_count]));
  }

  async function setThreadsRead(threadIds: string[], isRead: boolean) {
    const normalized = Array.from(new Set(threadIds.map((id) => id.trim()).filter(Boolean)));
    if (normalized.length === 0) return [];
    // Read the previous count inside the serialized mutation, after any earlier
    // mutation has either committed or rolled back.
    return serializeMutation(async () => {
      const changes = normalized.flatMap((id) => {
        const thread = collection.find(id);
        if (!thread) return [];
        const after = isRead ? 0 : Math.max(1, thread.unreadCount, thread.messageCount);
        return thread.unreadCount !== after ? [{ thread, before: thread.unreadCount, after }] : [];
      });
      publishUnreadChanges(changes);
      try {
        return await trackListWrite(() => trackMailboxUnreadWrite(async () => {
          const result = await backendSetThreadsRead(normalized, isRead);
          publishCommittedRead(readCounts(result));
          return result.flatMap(row => row.undo ? [row.undo] : []);
        }), normalized);
      } catch (error) {
        if (!backendCommandsAvailable()) {
          scheduleReadReconcile();
          return [];
        }
        publishUnreadChanges(changes.map(({ thread, before, after }) => ({ thread, before: after, after: before })));
        throw error;
      }
    });
  }

  async function undoThreadsRead(receipts: BackendReadUndoReceipt[]) {
    if (!receipts.length) return;
    const ids = [...new Set(receipts.map(receipt => receipt.thread_id))];
    await serializeMutation(() => trackListWrite(() => trackMailboxUnreadWrite(async () => {
      publishCommittedRead(readCounts(await backendUndoThreadsRead(receipts)));
    }), ids));
  }

  async function trashThreads(threadIds: string[]) {
    const targets = new Set(threadIds.map((threadId) => threadId.trim()).filter(Boolean));
    const normalized = [...targets];
    if (normalized.length === 0) {
      return { undo_token: null, undo_thread_ids: [], permanently_deleted: [] };
    }

    // Serialized like the other removals: a failed earlier write must not
    // restore rows this one has already taken out.
    const receipt = await serializeMutation(async () => {
      const dismissed = (filter.newSenderStack.value?.senders ?? [])
        .filter((sender) => sender.threadIds.some((threadId) => targets.has(threadId)))
        .map((sender) => ({
          email: sender.senderEmail,
          previous: settings.dismissedNewSenders()[sender.senderEmail],
          through: sender.lastMessageAt,
          threadIds: sender.threadIds,
        }));
      dismissed.forEach((sender) => settings.setDismissedNewSender(sender.email, sender.through));

      const rollback = removeOptimistically(targets);
      let filed: BackendTrashReceipt;
      try {
        filed = await trackListWrite(() => backendTrashThreads(normalized), normalized);
      } catch (error) {
        dismissed.forEach((sender) => settings.setDismissedNewSender(sender.email, sender.previous ?? null));
        rollback();
        throw error;
      }
      keepRemoved(rollback, filed, normalized);
      const stopped = filed.stopped_early;
      if (stopped) {
        // A sender none of whose mail moved stays in the new-sender stack.
        const applied = new Set(stopped.applied);
        dismissed
          .filter((sender) => !sender.threadIds.some((threadId) => applied.has(threadId)))
          .forEach((sender) => settings.setDismissedNewSender(sender.email, sender.previous ?? null));
      }
      return filed;
    });
    // Notification dismissal and projection reads must not delay Undo.
    void Promise.allSettled([backendDismissMobileNotifications(normalized), refreshHead(), reloadMailboxes()]);
    return receipt;
  }

  /**
   * Block a sender (`a@b.test` or `*@b.test`). The backend files every thread
   * with mail from it as Done and queues the move to Spam; the list drops the
   * rows it can tell are that sender's at once and puts them back if the
   * block is refused. The caller's ids cover rows the sender heuristic misses.
   */
  async function blockSender(input: {
    pattern: string;
    accountId?: string | null;
    threadIds?: readonly string[];
  }): Promise<BackendBlockedSender> {
    const pattern = input.pattern.trim().toLowerCase();
    const domain = pattern.startsWith('*@') ? pattern.slice(2) : '';
    const targets = new Set((input.threadIds ?? []).map((id) => id.trim()).filter(Boolean));
    for (const thread of threads.value) {
      if (input.accountId && thread.accountId !== input.accountId) continue;
      const sender = primarySenderEmail(thread);
      if (sender && (domain ? sender.endsWith(`@${domain}`) : sender === pattern)) targets.add(thread.id);
    }
    const ids = [...targets];
    return serializeMutation(async () => {
      const rollback = ids.length > 0 ? removeOptimistically(targets) : () => {};
      try {
        return await trackListWrite(
          () => backendBlockSender({ pattern: input.pattern, accountId: input.accountId }),
          ids,
        );
      } catch (error) {
        rollback();
        throw error;
      }
    });
  }

  /*
   * The organization command writes the whole row. Serialized, each write
   * reads the row only after the previous one committed or rolled back, so a
   * refusal cannot restore a value the backend has already replaced.
   */
  async function setAssignee(threadId: string, assignee?: string) {
    if (!collection.find(threadId)) return;
    const normalized = assignee?.trim();
    await writeOptimistically([{ id: threadId, values: { assignee: normalized ? normalized : undefined } }],
      () => persistThreadOrganization(threadId), { alwaysRollBack: true });
  }

  async function setSharedWith(threadId: string, sharedWith: string[]) {
    if (!collection.find(threadId)) return;
    const normalized = Array.from(
      new Set(
        sharedWith
          .map((value) => value.trim())
          .filter((value) => value.length > 0),
      ),
    );
    await writeOptimistically([{ id: threadId, values: { sharedWith: normalized } }],
      () => persistThreadOrganization(threadId), { alwaysRollBack: true });
  }

  function persistThreadOrganization(threadId: string) {
    const thread = collection.find(threadId);
    if (!thread) return Promise.resolve();
    return backendUpdateThreadOrganization({
      threadId: thread.id,
      boardPosition: thread.boardPosition ?? null,
      assignee: thread.assignee ?? null,
      sharedWith: thread.sharedWith ?? [],
    });
  }

  return {
    setPriority,
    setThreadsMuted,
    setThreadsStarred,
    setThreadCategory,
    setSenderCategoryByEmail,
    setSenderPriorityByEmail,
    setSenderCategory,
    markThreadsSpam,
    markThreadsNotSpam,
    setThreadsRead,
    undoThreadsRead,
    trashThreads,
    blockSender,
    setAssignee,
    setSharedWith,
  };
}

export type ThreadMutations = ReturnType<typeof createThreadMutations>;
