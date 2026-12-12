import { computed, ref, type Ref } from 'vue';
import {
  backendCommandsAvailable,
  backendDismissMobileNotifications,
  backendGetSenderPreference,
  backendGetThread,
  backendGetThreads,
  backendListCachedThreads,
  backendListSmartInboxSummary,
  backendListThreads,
  backendMarkThreadsSpam,
  backendMarkThreadsNotSpam,
  backendSetSenderPreference,
  backendSetThreadCategory,
  backendSetThreadsMuted,
  backendSetThreadPriority,
  backendSetThreadsStarred,
  backendSetThreadsRead,
  backendTrashThreads,
  backendUndoThreadsRead,
  backendUpdateThreadOrganization,
  type BackendListThreadsInput,
  type BackendSenderPreference,
  type BackendThread,
  type BackendThreadCursor,
  type BackendThreadPage,
  type BackendTrashReceipt,
  type BackendNotSpamReceipt,
  type BackendReadUndoReceipt,
  type BackendThreadReadResult,
} from '@/services/backend';
import type { Account, Thread } from '@/types/mail';
import type { InboxSenderBucket } from '@/stores/settings';
import { MAX_LOADED_THREADS, type ThreadCollection, type ThreadWatch } from '@/stores/threads/collection';
import type { ThreadFilterBuckets } from '@/stores/threads/filter-buckets';
import {
  smartInboxSummaryScopeKey,
  threadListInput,
  type ThreadListScope,
  type ThreadLoadState,
} from '@/stores/threads/load-state';
import {
  mergeOrdered,
  primarySenderEmail,
  toThreadModel,
} from '@/utils/threadList';
import { backendErrorKey } from '@/utils/backendErrors';

/** The filter state and projections Persistence reads. Built before it. */
type PersistenceFilter = Pick<
  ThreadFilterBuckets,
  | 'activeContactEmail'
  | 'workflowFilter'
  | 'mailboxFilter'
  | 'activeSmartBucketId'
  | 'visibleThreads'
  | 'newSenderStack'
  | 'compareThreads'
  | 'heldThreadId'
>;

interface PersistenceSelectionBridge {
  getActiveThreadId(): string;
  setActiveThreadId(threadId: string): void;
  getSelectedThreadIds(): readonly string[];
}

interface PersistenceSettingsBridge {
  dismissedNewSenders(): Record<string, string>;
  setDismissedNewSender(email: string, throughDate: string | null): void;
  setSenderInboxBucket(email: string, bucket: InboxSenderBucket): void;
}

interface PersistenceConnectionBridge {
  clearBackendError(source: string): void;
  reportBackendError(source: string, error: unknown): void;
}

interface ThreadPersistenceDependencies {
  collection: ThreadCollection;
  accounts: () => readonly Account[];
  activeAccountId: () => string;
  filter: PersistenceFilter;
  loadState: ThreadLoadState;
  selection: PersistenceSelectionBridge;
  settings: PersistenceSettingsBridge;
  connection: PersistenceConnectionBridge;
  reloadMailboxes(): void | Promise<void>;
  /** Optimistic sidebar badges; `delta` is per thread that flipped. */
  adjustMailboxUnread(
    changes: Array<{ accountId: string; mailboxNames: string[]; workflowState: string; delta: number }>,
  ): void;
  /** Lets a mailbox reload wait for an unread write instead of reverting its badge. */
  trackMailboxUnreadWrite<T>(write: () => Promise<T>): Promise<T>;
  discardThread(threadId: string): void;
}

interface EnsureThreadLoadedOptions {
  /** Keep a directly opened detail row when an Inbox load replaces its page. */
  retainAcrossListLoads?: boolean;
}

/**
 * Whether the row is in the store now. `missing` is the backend's answer that
 * the thread does not exist; `unavailable` is any other failure, which a later
 * attempt may get past.
 */
export type ThreadLoadResult = 'loaded' | 'missing' | 'unavailable';

/** What the threads store exposes of Persistence. */
export interface ThreadPersistenceSurface {
  threadLoadInFlight: Ref<boolean>;
  hasMoreThreads: Ref<boolean>;
  loadingMoreThreads: Ref<boolean>;
  /** The next page failed; the list is not complete, and says so. */
  loadMoreFailed: Ref<boolean>;
  loadPreviousFailed: Ref<boolean>;
  hasPreviousThreads: Ref<boolean>;
  ensureThreadLoaded(threadId: string, options?: EnsureThreadLoadedOptions): Promise<ThreadLoadResult>;
  /** Bring back rows an earlier move or trim took out of the list: one fetch, one publication. */
  /** One fetch for the ids the list lacks; `refreshLoaded` re-reads the loaded ones in the same call. */
  /** False when the rows could not be read: writes kept overlapping, or the request failed. */
  ensureThreadsLoaded(threadIds: readonly string[], options?: { refreshLoaded?: boolean }): Promise<boolean>;
  whenListWritesQuiet(): Promise<void>;
  releaseRetainedThread(threadId: string): void;
  setPriority(threadId: string, priority: Thread['priority']): Promise<void>;
  setThreadsMuted(threadIds: string[], muted: boolean): Promise<void>;
  setThreadsStarred(threadIds: string[], starred: boolean): Promise<void>;
  setThreadCategory(threadId: string, category: Thread['category']): Promise<void>;
  setSenderCategoryByEmail(
    accountId: string,
    senderEmail: string,
    category: NonNullable<Thread['category']>,
    bucket: InboxSenderBucket,
  ): Promise<void>;
  getSenderPreference(senderEmail: string): Promise<BackendSenderPreference>;
  setSenderPriorityByEmail(
    accountId: string,
    senderEmail: string,
    isPriority: boolean,
  ): Promise<void>;
  setSenderCategory(
    threadId: string,
    category: NonNullable<Thread['category']>,
    bucket: InboxSenderBucket,
  ): Promise<void>;
  markThreadsSpam(threadIds: string[]): Promise<BackendTrashReceipt>;
  markThreadsNotSpam(threadIds: string[]): Promise<BackendNotSpamReceipt>;
  setThreadsRead(threadIds: string[], isRead: boolean): Promise<BackendReadUndoReceipt[]>;
  undoThreadsRead(receipts: BackendReadUndoReceipt[]): Promise<void>;
  /** Run a write that moves or removes rows; list reads wait for it and re-read if one overlapped. */
  trackListWrite<T>(write: () => Promise<T>, threadIds: readonly string[]): Promise<T>;
  trashThreads(threadIds: string[]): Promise<BackendTrashReceipt>;
  setAssignee(threadId: string, assignee?: string): Promise<void>;
  setSharedWith(threadId: string, sharedWith: string[]): Promise<void>;
  load(): Promise<void>;
  /** Merge the head without moving the tail cursor. During load, schedule one catch-up and return. */
  refreshHead(options?: { revalidateCachedRows?: boolean }): Promise<void>;
  refreshThreads(threadIds: string[]): Promise<void>;
  loadMore(): Promise<void>;
  loadPrevious(): Promise<void>;
  retryLoadMore(): Promise<void>;
}

export interface ThreadPersistence {
  surface: ThreadPersistenceSurface;
}

// Enough for several phone viewports. Remaining rows use the existing keyset
// pagination and arrive as the user approaches the end of the loaded list.
const THREAD_PAGE_SIZE = 40;

/** The backend's keyset order, `(last_message_date, id)` descending, compared as its strings. */
const cursorOf = (thread: Thread) => ({ id: thread.id, last_message_date: thread.sortDate ?? thread.lastMessageAt });

function sortsAheadOf(thread: Thread, edge: Thread): boolean {
  const date = thread.sortDate ?? thread.lastMessageAt;
  const edgeDate = edge.sortDate ?? edge.lastMessageAt;
  return date > edgeDate || (date === edgeDate && thread.id > edge.id);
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
 * Own backend-backed thread state, pagination, cache publication, and remote
 * mutations. The factory receives narrow bridges instead of Pinia stores so
 * the persistence seam remains usable behind the threads façade.
 */
export function createThreadPersistence({
  collection,
  accounts,
  activeAccountId,
  filter,
  loadState,
  selection,
  settings,
  connection,
  reloadMailboxes,
  adjustMailboxUnread,
  trackMailboxUnreadWrite,
  discardThread,
}: ThreadPersistenceDependencies): ThreadPersistence {
  const threads = collection.threads;
  const { threadLoadInFlight, smartInboxSummary, smartInboxSummaryInputKey } = loadState;
  const threadPageCursor = ref<BackendThreadCursor | null>(null);
  const hasMoreThreads = ref(false);
  const loadingMoreThreads = ref(false);
  const loadMoreFailed = ref(false);
  let windowStartCursor: BackendThreadCursor | null = null;
  const hasPreviousThreads = ref(false);
  const failedPageDirection = ref<'forward' | 'backward'>('forward');
  const loadPreviousFailed = computed(() => loadMoreFailed.value && failedPageDirection.value === 'backward');
  let loadRequestId = 0;
  let refreshRequestId = 0;
  let pendingHeadRefresh = false;
  // Owed until a current refresh publishes with it, however many get overtaken.
  let rowRevalidationOwed = false;
  let cursorInputKey = '';
  let activeThreadLoadCount = 0;
  let idlePrefetchHandle: number | null = null;
  let idlePrefetchUsesBrowserIdleCallback = false;
  let retainedDetailThreadId = '';

  function currentScope(): ThreadListScope {
    return {
      accountId: activeAccountId(),
      activeContactEmail: filter.activeContactEmail.value,
      workflowFilter: filter.workflowFilter.value,
      mailboxFilter: filter.mailboxFilter.value,
      activeSmartBucketId: filter.activeSmartBucketId.value,
    };
  }

  /** The exact backend scope used by list, cache, and keyset requests. */
  function buildBackendThreadListInput(): BackendListThreadsInput {
    return threadListInput(currentScope(), THREAD_PAGE_SIZE);
  }

  function threadListInputKey(input: BackendListThreadsInput): string {
    return JSON.stringify({
      account_id: input.account_id ?? '',
      contact_email: input.contact_email ?? '',
      workflow_state: input.workflow_state ?? '',
      mailbox_kind: input.mailbox_kind ?? '',
      mailbox_value: input.mailbox_value ?? '',
      smart_bucket: input.smart_bucket ?? '',
    });
  }

  /**
   * Make sure a thread exists in the store — search hits often point at
   * conversations outside the loaded page; without the row the detail pane
   * has nothing to render.
   */
  async function ensureThreadLoaded(
    threadId: string,
    options: EnsureThreadLoadedOptions = {},
  ): Promise<ThreadLoadResult> {
    if (options.retainAcrossListLoads) {
      retainedDetailThreadId = threadId;
    }
    if (!threadId) return 'missing';
    if (collection.find(threadId)) return 'loaded';
    if (!backendCommandsAvailable()) return 'unavailable';
    try {
      const dto = await backendGetThread(threadId);
      // appendUnique skips a row that arrived while the request was in flight.
      collection.appendUnique([toThreadModel(dto, accounts())]);
      return 'loaded';
    } catch (error) {
      // The hit may point at a thread deleted meanwhile; the pane shows its
      // own fallback in that case.
      return backendErrorKey(error) === 'backend.errors.threadNotFound' ? 'missing' : 'unavailable';
    }
  }

  async function ensureThreadsLoaded(
    threadIds: readonly string[],
    { refreshLoaded = false }: { refreshLoaded?: boolean } = {},
  ): Promise<boolean> {
    const wanted = [...new Set(threadIds)].filter(Boolean);
    if (!backendCommandsAvailable()) return true;
    try {
      const loadedAtStart = new Set(wanted.filter((id) => collection.find(id)));
      const missing = refreshLoaded ? wanted : wanted.filter((id) => !loadedAtStart.has(id));
      if (missing.length === 0) return true;
      // Asking for a row again undoes an earlier removal of it. A write that touches the
      // rows meanwhile makes the read repeat; a removal keeps them out.
      collection.touch(missing, false);
      const guard = collection.removalGuard(missing);
      const options = {
        watched: missing,
        strict: true,
        publish: (fetched: BackendThread[], usable: ThreadWatch['usable']) => {
          // A row that left the list while the request ran stays gone.
          const ok = usable();
          const models = fetched
            .filter((row) => ok.has(row.id) && !guard.removed(row.id))
            .map((row) => toThreadModel(row, accounts()))
            .filter((row) => !loadedAtStart.has(row.id) || collection.find(row.id));
          if (refreshLoaded) {
            // A loaded row may carry the state from before the action (its folder, for one).
            const fresh = new Map(models.map((row) => [row.id, row]));
            collection.replaceAll(threads.value.map((row) => fresh.get(row.id) ?? row));
          }
          collection.appendUnique(models);
          // Same cap as paging; the rows asked for are pinned so the trim cannot drop them again.
          const pinned = [selection.getActiveThreadId(), ...selection.getSelectedThreadIds(), ...missing];
          const boundary = collection.enforceWindow(pinned);
          if (boundary) {
            windowStartCursor = cursorOf(boundary);
            hasPreviousThreads.value = true;
          }
          // At the top of a full window nothing can leave at the front: shed the tail, anchor or not.
          if (threads.value.length > MAX_LOADED_THREADS) {
            const tail = collection.enforceWindow(pinned, 'backward', { anchorless: true });
            if (tail) {
              threadPageCursor.value = cursorOf(tail);
              hasMoreThreads.value = true;
            }
          }
        },
      };
      // One more attempt, each with its own deadline. Waiting longer is the caller's to arrange.
      const fetch = () => listReader().read(() => backendGetThreads(missing), options);
      try {
        return Boolean((await fetch()) ?? (await fetch()));
      } finally {
        guard.release();
      }
    } catch {
      // A row that cannot be fetched is the caller's fallback to handle.
      return false;
    }
  }

  function releaseRetainedThread(threadId: string) {
    if (retainedDetailThreadId === threadId) {
      retainedDetailThreadId = '';
    }
  }

  // Serialize optimistic mutations so two failed writes cannot restore each
  // other's uncommitted values. Reads and list loading remain independent.
  let mutationTail: Promise<unknown> = Promise.resolve();
  function serializeMutation<T>(run: () => Promise<T>): Promise<T> {
    const result = mutationTail.then(run);
    mutationTail = result.catch(() => {});
    return result;
  }

  /*
   * A list read that overlapped a write that moves rows reports the state
   * from before it: published, it puts trashed or filed rows back. Each
   * request waits for writes in flight, repeats a read a write overlapped,
   * and checks again at publication. One deadline covers the whole request.
   */
  let listWrites = 0;
  let listRevision = 0;
  let listWriteWaiters: Array<() => void> = [];
  let revalidation: 'load' | 'head' | null = null;
  const MAX_LIST_WRITE_WAIT_MS = 5_000;

  async function trackListWrite<T>(write: () => Promise<T>, threadIds: readonly string[]): Promise<T> {
    listWrites += 1;
    listRevision += 1;
    collection.touch(threadIds);
    try {
      return await write();
    } finally {
      listRevision += 1;
      listWrites -= 1;
      collection.touch(threadIds);
      if (listWrites === 0) {
        listWriteWaiters.splice(0).forEach((wake) => wake());
        const pending = revalidation;
        revalidation = null;
        if (pending) runRevalidation(pending);
      }
    }
  }

  /** False once the deadline passed with writes still in flight. */
  function waitForListWrites(ms: number): Promise<boolean> {
    if (ms <= 0) return Promise.resolve(false);
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        listWriteWaiters = listWriteWaiters.filter((wake) => wake !== settle);
        resolve(false);
      }, ms);
      const settle = () => { clearTimeout(timer); resolve(true); };
      listWriteWaiters.push(settle);
    });
  }

  /** Resolves once no list write has run for a full second. */
  async function whenListWritesQuiet(): Promise<void> {
    for (;;) {
      if (listWrites > 0) await waitForListWrites(2 ** 31 - 1);
      const version = listRevision;
      await new Promise((resolve) => setTimeout(resolve, 1_000));
      if (version === listRevision && listWrites === 0) return;
    }
  }

  function listReader() {
    const deadline = Date.now() + MAX_LIST_WRITE_WAIT_MS;
    const isCurrent = (version: number) => version === listRevision && listWrites === 0;
    return {
      isCurrent,
      /**
       * Null when no stable result arrived in time: the caller keeps what it shows.
       * `publish` runs with the watch still held and no await between `usable()` and
       * the caller's mutation, so a write cannot slip in between. A strict read
       * repeats when a write touched a watched row.
       */
      async read<T>(
        read: () => Promise<T>,
        { watched = [], strict = false, publish }: {
          watched?: Iterable<string>;
          strict?: boolean;
          publish?: (value: T, usable: ThreadWatch['usable']) => void;
        } = {},
      ): Promise<{ value: T; version: number } | null> {
        // One watch for all attempts: a removal stays marked while the read repeats.
        const seen = collection.watch(watched);
        try {
          for (;;) {
            if (listWrites > 0 && !(await waitForListWrites(deadline - Date.now()))) return null;
            const version = listRevision;
            seen.restart();
            const value = await read();
            if (isCurrent(version) && !(strict && seen.stale().length)) {
              publish?.(value, seen.usable);
              return { value, version };
            }
            if (Date.now() >= deadline) return null;
          }
        } finally {
          seen.release();
        }
      },
    };
  }

  /** The first-paint cache predates the writes that forced this read, so a retry skips it. */
  function runRevalidation(kind: 'load' | 'head') {
    if (kind === 'load') void loadList(true);
    else void refreshHead();
  }

  /** Read again once the writes in flight settle, or at once if they already have. */
  function revalidateAfterWrites(kind: 'load' | 'head') {
    if (listWrites === 0) runRevalidation(kind);
    else if (kind === 'load' || !revalidation) revalidation = kind;
  }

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

  async function getSenderPreference(senderEmail: string): Promise<BackendSenderPreference> {
    const normalized = senderEmail.trim().toLowerCase();
    return backendGetSenderPreference(normalized);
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

  function publishThreadPage(
    page: BackendThreadPage,
    input: BackendListThreadsInput,
  ) {
    const fresh = page.threads.map((row) => toThreadModel(row, accounts()));
    const retainedDetail = retainedDetailThreadId
      ? collection.find(retainedDetailThreadId)
      : undefined;
    const nextThreads = input.account_id
      ? [...fresh, ...threads.value.filter((thread) => thread.accountId !== input.account_id)]
      : fresh;
    // A notification may open an archived/done conversation while this Inbox
    // request is already in flight. Its row is intentionally absent from the
    // Inbox response, but the routed detail must remain readable. Keeping only
    // the explicitly retained detail avoids leaking stale rows into the list.
    if (retainedDetail && !nextThreads.some((thread) => thread.id === retainedDetail.id)) {
      nextThreads.push(retainedDetail);
    }
    // The open reader's row stays too, or a reload right after a send would
    // drop the thread it just filed from under the reader (ADR 0022).
    const heldId = filter.heldThreadId();
    const held = heldId ? collection.find(heldId) : undefined;
    if (held && !nextThreads.some((thread) => thread.id === held.id)) {
      nextThreads.push(held);
    }
    collection.replaceAll(nextThreads);
    cursorInputKey = threadListInputKey(input);
    threadPageCursor.value = page.next_cursor;
    windowStartCursor = null;
    hasPreviousThreads.value = false;
    hasMoreThreads.value = page.has_more;
    loadMoreFailed.value = false;
    const visible = filter.visibleThreads.value;
    if (!visible.some((thread) => thread.id === selection.getActiveThreadId())) {
      selection.setActiveThreadId(visible[0]?.id ?? '');
    }
  }

  function cancelIdlePrefetch() {
    if (idlePrefetchHandle === null || typeof window === 'undefined') return;
    const idleWindow = window as unknown as {
      cancelIdleCallback?: (handle: number) => void;
    };
    if (idlePrefetchUsesBrowserIdleCallback && idleWindow.cancelIdleCallback) {
      idleWindow.cancelIdleCallback(idlePrefetchHandle);
    } else {
      window.clearTimeout(idlePrefetchHandle);
    }
    idlePrefetchHandle = null;
  }

  function scheduleIdlePrefetch(requestId: number) {
    cancelIdlePrefetch();
    if (
      typeof window === 'undefined'
      || !backendCommandsAvailable()
      || !hasMoreThreads.value
      || !threadPageCursor.value
    ) {
      return;
    }

    const inputKey = threadListInputKey(buildBackendThreadListInput());
    const run = () => {
      idlePrefetchHandle = null;
      if (
        requestId !== loadRequestId
        || inputKey !== threadListInputKey(buildBackendThreadListInput())
      ) {
        return;
      }
      void loadMore();
    };

    const idleWindow = window as unknown as {
      requestIdleCallback?: (callback: () => void, options: { timeout: number }) => number;
    };
    if (idleWindow.requestIdleCallback) {
      idlePrefetchUsesBrowserIdleCallback = true;
      idlePrefetchHandle = idleWindow.requestIdleCallback(run, { timeout: 1_500 });
    } else {
      idlePrefetchUsesBrowserIdleCallback = false;
      idlePrefetchHandle = globalThis.setTimeout(run, 750) as unknown as number;
    }
  }

  /**
   * The bucket counts in the smart folder row come from the server summary.
   * Every refresh that changes thread state has to renew it, or the counts
   * freeze on the pre-action numbers.
   */
  async function refreshSmartInboxSummary(isCurrent: () => boolean) {
    const inputKey = smartInboxSummaryScopeKey(currentScope());
    const activeContactEmail = filter.activeContactEmail.value;
    const mailboxFilter = filter.mailboxFilter.value;
    if (
      !activeContactEmail
      && mailboxFilter.kind === 'section'
      && mailboxFilter.value === 'inbox'
    ) {
      try {
        const summary = await backendListSmartInboxSummary(activeAccountId() || null);
        if (!isCurrent()) return;
        smartInboxSummary.value = summary;
        smartInboxSummaryInputKey.value = inputKey;
      } catch {
        // Keep the last summary for this scope on a transient failure.
      }
    } else {
      smartInboxSummary.value = null;
      smartInboxSummaryInputKey.value = '';
    }
  }

  const load = () => loadList(false);

  async function loadList(skipCache: boolean) {
    const requestId = ++loadRequestId;
    loadingMoreThreads.value = false;
    ++refreshRequestId;
    const input = buildBackendThreadListInput();
    cancelIdlePrefetch();
    activeThreadLoadCount += 1;
    threadLoadInFlight.value = true;
    try {
      // Revalidation begins immediately. Wrapping its rejection keeps it
      // handled while the tiny cached projection is read in parallel.
      const reader = listReader();
      const fresh = () => reader.read(() => backendListThreads(input));
      const freshPage = fresh().then(
        (result) => ({ result, error: null }),
        (error: unknown) => ({ result: null, error }),
      );
      if (backendCommandsAvailable() && !skipCache) {
        try {
          const cacheVersion = listRevision;
          const cacheClean = listWrites === 0;
          const cachedPage = await backendListCachedThreads(input);
          if (requestId !== loadRequestId) return;
          // A cached projection that overlapped a write predates it.
          if (cachedPage && cacheClean && reader.isCurrent(cacheVersion)) {
            publishThreadPage(cachedPage, input);
          }
        } catch (error) {
          console.warn('Failed to load cached threads', error);
        }
      }

      const freshResult = await freshPage;
      if (freshResult.error) throw freshResult.error;
      let stable = freshResult.result;
      // A write began between the read and its publication: read again, and
      // check once more right before publishing, whatever the retry took.
      while (stable && !reader.isCurrent(stable.version)) {
        stable = await fresh();
        if (requestId !== loadRequestId) return;
      }
      // Any newer load supersedes this one, even with identical filters:
      // archiving a selection fires one reload per thread, and an early
      // response landing last would put the just-archived threads back on
      // screen until the next refresh.
      if (requestId !== loadRequestId) {
        return;
      }
      if (!stable) {
        // Writes outlasted the deadline: keep what is shown and read again when they settle.
        revalidateAfterWrites('load');
        return;
      }
      const page = stable.value;
      // Backend reachable → its result is the truth, including "no threads".
      // Keeping the mock seed on an empty result would show fake mail in a
      // freshly set-up (or fully archived) real account.
      // Threads of OTHER accounts stay cached: switching accounts then shows
      // the last known list instantly (visibleThreads filters client-side)
      // while this load refreshes the switched-to account in the background.
      publishThreadPage(page, input);
      connection.clearBackendError('threads');
      // Bucket counts are secondary metadata. Publish the actual mail rows
      // before running their three aggregate queries so first paint does not
      // wait behind Smart Inbox bookkeeping.
      await refreshSmartInboxSummary(() => requestId === loadRequestId);
      if (requestId === loadRequestId) {
        scheduleIdlePrefetch(requestId);
      }
    } catch (err) {
      if (requestId !== loadRequestId) {
        return;
      }
      console.error('Failed to load threads', err);
      if (backendCommandsAvailable()) {
        connection.reportBackendError('threads', err);
      }
    } finally {
      activeThreadLoadCount = Math.max(0, activeThreadLoadCount - 1);
      threadLoadInFlight.value = activeThreadLoadCount > 0;
      if (!threadLoadInFlight.value && pendingHeadRefresh) {
        pendingHeadRefresh = false;
        void refreshHead();
      }
    }
  }

  /**
   * Re-read the newest page and merge it into what is already loaded.
   *
   * This is the refresh for *incoming* mail, as opposed to `load()`, which is
   * the refresh for a changed filter. `load()` replaces the array with page one
   * and resets the cursor — so firing it on every `mail:incoming` threw anyone
   * who had scrolled past the first page back to the newest 200 threads and
   * dropped `hasMoreThreads`, undoing exactly what `loadMore()` is careful to
   * preserve. Merging keeps the loaded tail, the scroll position and the
   * selection intact.
   *
   * Sync, resume and lag recovery can revalidate cached rows outside the head.
   * Ordinary incoming-mail refreshes rely on the thread update feed for them.
   *
   * Falls back to `load()` when nothing is loaded yet, so the first refresh
   * after a failed initial load still establishes a cursor.
   */
  async function refreshHead(options: { revalidateCachedRows?: boolean } = {}) {
    // A load owns page one and its cursor; catch up once that load settles.
    if (threadLoadInFlight.value) {
      pendingHeadRefresh = true;
      rowRevalidationOwed ||= options.revalidateCachedRows === true;
      return;
    }
    if (!backendCommandsAvailable()) {
      return load();
    }
    if (threads.value.length === 0) {
      // After a write the disk snapshot may still list what it removed.
      return loadList(listRevision > 0);
    }

    const withRows = rowRevalidationOwed = options.revalidateCachedRows === true || rowRevalidationOwed;
    const requestId = ++refreshRequestId;
    const loadGeneration = loadRequestId;
    const isCurrent = () => requestId === refreshRequestId && loadGeneration === loadRequestId;
    const input = buildBackendThreadListInput();
    const inputKey = threadListInputKey(input);
    try {
      const snapshot = new Map(threads.value.map(thread => [thread.id, thread]));
      let published = false;
      const stable = await listReader().read(async () => {
        const head = await backendListThreads(input);
        const headIds = new Set(head.threads.map(thread => thread.id));
        const ids = withRows
          ? [...snapshot.values()]
            .filter(thread => (!input.account_id || thread.accountId === input.account_id) && !headIds.has(thread.id))
            .map(thread => thread.id)
          : [];
        return { page: head, tailIds: ids, tailRows: ids.length ? await backendGetThreads(ids) : [] };
      }, {
        watched: snapshot.keys(),
        publish: ({ page, tailIds, tailRows }, usable) => {
          // A filter change (or a full load) started while we were fetching — that
          // one owns the array now.
          if (!isCurrent() || inputKey !== threadListInputKey(buildBackendThreadListInput())) return;
          // A row a local write touched, a newer fetch replaced, or that left the list, since the
          // read began stays as it is.
          const ok = usable([...page.threads.map((row) => row.id), ...tailIds]);
          const unchanged = (id: string) => ok.has(id) && !!collection.find(id);

          const compare = filter.compareThreads;
          const fresh = page.threads.flatMap(row => {
            const current = collection.find(row.id);
            if (snapshot.has(row.id) && !unchanged(row.id)) return current ? [current] : [];
            return [toThreadModel(row, accounts())];
          }).sort(compare);
          const refreshed = new Set(fresh.map((thread) => thread.id));
          // Revalidate the tail too: a resumed mobile webview can miss moves and deletions.
          const revalidated = new Map(tailRows.map(row => [row.id, toThreadModel(row, accounts())]));
          const queried = new Set(tailIds);
          // A row the head page covers but does not list has left the list: it was
          // moved or deleted elsewhere. The row the reader holds, checked rows and
          // rows changed since the snapshot stay.
          // Checked rows (search results included) stay while the selection owns them.
          const keepIds = new Set([filter.heldThreadId(), retainedDetailThreadId, ...selection.getSelectedThreadIds()]);
          const lastHeadRow = page.has_more ? page.threads.at(-1) : undefined;
          const headEdge = lastHeadRow && toThreadModel(lastHeadRow, accounts());
          const leftHead = (thread: Thread) => !keepIds.has(thread.id)
            && (!input.account_id || thread.accountId === input.account_id)
            && (!headEdge || sortsAheadOf(thread, headEdge));
          const retained = threads.value.flatMap(thread => {
            if (refreshed.has(thread.id)) return [];
            if (!unchanged(thread.id)) return [thread];
            if (!queried.has(thread.id)) return leftHead(thread) ? [] : [thread];
            const updated = revalidated.get(thread.id);
            return updated ? [updated] : [];
          }).sort(compare);
          // Merge the refreshed head with the revalidated tail without resetting its cursor.
          collection.replaceAll(mergeOrdered(fresh, retained, compare));
          // Published: the tail was revalidated, nothing is owed any more.
          rowRevalidationOwed = false;
          published = true;
        },
      });
      if (!isCurrent() || inputKey !== threadListInputKey(buildBackendThreadListInput())) {
        return;
      }
      if (!stable) {
        // Never publish a read a write overlapped; read again when they settle.
        revalidateAfterWrites('head');
        return;
      }
      if (!published) return;
      connection.clearBackendError('threads');
      await refreshSmartInboxSummary(isCurrent);

      // Deliberately NOT touching threadPageCursor/hasMoreThreads: they describe
      // how far the tail has been paged, which this refresh does not change.
      const visible = filter.visibleThreads.value;
      if (!visible.some((thread) => thread.id === selection.getActiveThreadId())) {
        selection.setActiveThreadId(visible[0]?.id ?? '');
      }
    } catch (err) {
      if (!isCurrent()) {
        return;
      }
      // Transient failures keep the last successful projection visible.
      console.error('Failed to refresh threads', err);
      connection.reportBackendError('threads', err);
    }
  }

  /** Revalidate a burst of cached rows with one IPC and one publication. */
  async function refreshThreads(threadIds: string[]) {
    const ids = [...new Set(threadIds)].filter((id) => collection.find(id));
    if (!ids.length) return;
    const generation = loadRequestId;
    try {
      const read = await listReader().read(() => backendGetThreads(ids), {
        watched: ids,
        publish: (rows, usable) => {
          if (generation !== loadRequestId) return;
          const ok = usable();
          const updated = new Map(rows.map(row => [row.id, toThreadModel(row, accounts())]));
          const removed: string[] = [];
          const next = threads.value.flatMap(thread => {
            if (!ok.has(thread.id)) return [thread];
            const row = updated.get(thread.id);
            if (!row) removed.push(thread.id);
            return row ? [row] : [];
          });
          collection.replaceAll(next.sort(filter.compareThreads));
          removed.forEach(id => discardThread(id));
        },
      });
      if (!read || generation !== loadRequestId) return;
      connection.clearBackendError('threads');
    } catch (error) {
      connection.reportBackendError('threads', error);
    }
  }

  /**
   * Fetch the next keyset page and append it.
   *
   * Deliberately additive: replacing the array would drop the user's scroll
   * position and any selection made in earlier pages. Additive but capped —
   * `enforceWindow` trims the far front once the array passes
   * `MAX_LOADED_THREADS`.
   */
  async function loadMore() {
    // A cursor only exists once a real backend answered, so no extra
    // native-mode guard is needed here.
    // After a failure only the explicit retry pages again; scrolling would
    // otherwise hammer the same failing cursor.
    if (
      threadLoadInFlight.value
      || cursorInputKey !== threadListInputKey(buildBackendThreadListInput())
      || !hasMoreThreads.value
      || loadingMoreThreads.value
      || loadMoreFailed.value
      || !threadPageCursor.value
    ) {
      return;
    }

    const requestId = loadRequestId;
    const input = { ...buildBackendThreadListInput(), cursor: threadPageCursor.value };
    const inputKey = threadListInputKey(input);
    loadingMoreThreads.value = true;
    try {
      const page = await backendListThreads(input);
      // A filter change or a full reload happened while we were fetching.
      if (requestId !== loadRequestId
        || inputKey !== threadListInputKey(buildBackendThreadListInput())) {
        return;
      }

      const known = new Set(threads.value.map((thread) => thread.id));
      const appended = page.threads
        .map((row) => toThreadModel(row, accounts()))
        .filter((thread) => !known.has(thread.id));

      collection.appendUnique(appended);
      // Trimming happens after the append, so the cursor keeps describing how
      // far the tail has been paged — the trim only touches the front.
      const boundary = collection.enforceWindow([
        selection.getActiveThreadId(),
        ...selection.getSelectedThreadIds(),
      ]);
      if (boundary) {
        windowStartCursor = cursorOf(boundary);
        hasPreviousThreads.value = true;
      }
      threadPageCursor.value = page.next_cursor;
      hasMoreThreads.value = page.has_more;
    } catch (err) {
      if (requestId !== loadRequestId || inputKey !== threadListInputKey(buildBackendThreadListInput())) return;
      console.error('Failed to load more threads', err);
      // The cursor and hasMoreThreads stay: the list is incomplete, not done.
      failedPageDirection.value = 'forward';
      loadMoreFailed.value = true;
    } finally {
      if (requestId === loadRequestId) loadingMoreThreads.value = false;
    }
  }

  async function loadPrevious() {
    if (!hasPreviousThreads.value || !windowStartCursor || loadingMoreThreads.value || loadMoreFailed.value || threadLoadInFlight.value
      || cursorInputKey !== threadListInputKey(buildBackendThreadListInput())) return;
    const requestId = loadRequestId;
    const input = { ...buildBackendThreadListInput(), before_cursor: windowStartCursor };
    const inputKey = threadListInputKey(input);
    loadingMoreThreads.value = true;
    try {
      const page = await backendListThreads(input);
      if (requestId !== loadRequestId || inputKey !== threadListInputKey(buildBackendThreadListInput())) return;
      const fresh = page.threads.map(row => toThreadModel(row, accounts()));
      const ids = new Set(fresh.map(row => row.id));
      // Parse each sort date once; parsing in the comparator cost two
      // `Date.parse` per comparison over the whole loaded window.
      const keyed = [...fresh, ...threads.value.filter(row => !ids.has(row.id))]
        .map(row => ({ row, at: Date.parse(row.sortDate ?? row.lastMessageAt) }));
      keyed.sort((a, b) => b.at - a.at || b.row.id.localeCompare(a.row.id));
      collection.replaceAll(keyed.map(entry => entry.row));
      const boundary = collection.enforceWindow([
        selection.getActiveThreadId(), ...selection.getSelectedThreadIds(),
      ], 'backward');
      if (boundary) {
        threadPageCursor.value = cursorOf(boundary);
        hasMoreThreads.value = true;
      }
      if (fresh[0]) windowStartCursor = cursorOf(fresh[0]);
      hasPreviousThreads.value = page.has_more;
    } catch (err) {
      if (requestId !== loadRequestId || inputKey !== threadListInputKey(buildBackendThreadListInput())) return;
      console.error('Failed to load previous threads', err);
      failedPageDirection.value = 'backward';
      loadMoreFailed.value = true;
    } finally {
      if (requestId === loadRequestId) loadingMoreThreads.value = false;
    }
  }

  async function retryLoadMore() {
    const direction = failedPageDirection.value;
    loadMoreFailed.value = false;
    if (direction === 'backward') await loadPrevious();
    else await loadMore();
  }

  return {
    surface: {
      threadLoadInFlight,
      hasMoreThreads,
      loadingMoreThreads,
      loadMoreFailed,
      loadPreviousFailed,
      hasPreviousThreads,
      ensureThreadLoaded,
      ensureThreadsLoaded,
      whenListWritesQuiet,
      releaseRetainedThread,
      setPriority,
      setThreadsMuted,
      setThreadsStarred,
      setThreadCategory,
      setSenderCategoryByEmail,
      getSenderPreference,
      setSenderPriorityByEmail,
      setSenderCategory,
      markThreadsSpam,
      markThreadsNotSpam,
      setThreadsRead,
      undoThreadsRead,
      trackListWrite,
      trashThreads,
      setAssignee,
      setSharedWith,
      load,
      refreshHead,
      refreshThreads,
      loadMore,
      loadPrevious,
      retryLoadMore,
    },
  };
}
