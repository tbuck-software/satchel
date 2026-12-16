import { createPinia, setActivePinia } from 'pinia';
import { watch } from 'vue';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  backendGetThreads,
  backendListCachedThreads,
  backendListSmartInboxSummary,
  backendListThreads,
  backendSetThreadsMuted,
  backendSetThreadsRead,
  backendTrashThreads,
} from '@/services/backend';
import { MAX_LOADED_THREADS } from '@/stores/threads/collection';
import { useThreadsStore } from './threads';

vi.mock('@/services/backend', () => ({
  backendCommandsAvailable: vi.fn(() => true),
  backendSupportsNativeCommands: vi.fn(() => true),
  backendListCachedThreads: vi.fn(),
  backendListThreads: vi.fn(),
  backendListSmartInboxSummary: vi.fn(),
  backendGetThread: vi.fn(),
  backendGetThreads: vi.fn(),
  backendTrashThreads: vi.fn(),
  backendSetThreadsMuted: vi.fn(),
  backendSetThreadsRead: vi.fn(),
  backendDismissMobileNotifications: vi.fn().mockResolvedValue(undefined),
}));

const listThreads = vi.mocked(backendListThreads);
const listCached = vi.mocked(backendListCachedThreads);
const trash = vi.mocked(backendTrashThreads);

function row(id: string, date: string) {
  return {
    id,
    account_id: 'acc',
    subject: `Betreff ${id}`,
    snippet: '',
    participants: [],
    last_message_date: date,
    message_count: 1,
    unread_count: 0,
    is_starred: false,
    is_muted: false,
    workflow_state: 'todo',
    mailbox_names: JSON.stringify(['INBOX']),
    folder_type: 'inbox',
  };
}

function page(rows: ReturnType<typeof row>[], cursor: unknown, hasMore: boolean) {
  return { threads: rows, next_cursor: cursor, has_more: hasMore };
}

const A = '2026-08-10T00:00:00Z';
const B = '2026-08-09T00:00:00Z';
const ids = (threads: ReturnType<typeof useThreadsStore>) => threads.threads.map((thread) => thread.id);

/** A trash the test settles by hand. */
function pendingTrash() {
  let commit!: () => void;
  trash.mockReturnValueOnce(new Promise((resolve) => {
    commit = () => resolve({ undo_token: 't', undo_thread_ids: ['a'], permanently_deleted: [] } as never);
  }));
  return () => commit();
}

describe('list reads and writes in flight', () => {
  beforeAll(() => import('@/stores/threads/mutations'));
  beforeEach(() => {
    setActivePinia(createPinia());
    listThreads.mockReset();
    listCached.mockReset().mockResolvedValue(null);
    vi.mocked(backendListSmartInboxSummary).mockReset();
    trash.mockReset();
    vi.mocked(backendGetThreads).mockReset().mockResolvedValue([]);
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  async function loadedWithTrashInFlight() {
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('b', B)], null, false) as never);
    await threads.load();
    const commit = pendingTrash();
    const trashing = threads.trashThreads(['a']);
    await Promise.resolve();
    listThreads.mockClear();
    return { threads, commit, trashing };
  }

  it('skips a cached page that arrives while a trash is in flight', async () => {
    const { threads, commit, trashing } = await loadedWithTrashInFlight();
    let resolveCache!: (value: unknown) => void;
    listCached.mockReturnValueOnce(new Promise((resolve) => { resolveCache = resolve; }) as never);
    listThreads.mockResolvedValue(page([row('b', B)], null, false) as never);

    const loading = threads.load();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(ids(threads)).toEqual(['b']);
    resolveCache(page([row('a', A), row('b', B)], null, false));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(ids(threads)).toEqual(['b']);

    commit();
    await trashing;
    await loading;
    expect(ids(threads)).toEqual(['b']);
  });

  it('skips a cached page that was read before the trash settled, however late it lands', async () => {
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('b', B)], null, false) as never);
    await threads.load();
    let resolveCache!: (value: unknown) => void;
    listCached.mockReturnValueOnce(new Promise((resolve) => { resolveCache = resolve; }) as never);
    listThreads.mockResolvedValue(page([row('b', B)], null, false) as never);

    const loading = threads.load();
    await Promise.resolve();
    // The trash starts and settles while the cache read is outstanding.
    const commit = pendingTrash();
    const trashing = threads.trashThreads(['a']);
    await Promise.resolve();
    commit();
    await trashing;
    resolveCache(page([row('a', A), row('b', B)], null, false));
    await loading;

    expect(ids(threads)).toEqual(['b']);
  });

  it('reads again when a write begins while the read is in flight', async () => {
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('b', B)], null, false) as never);
    await threads.load();
    let resolveStale!: (value: unknown) => void;
    listThreads.mockReturnValueOnce(new Promise((resolve) => { resolveStale = resolve; }) as never);
    listThreads.mockResolvedValue(page([row('b', B)], null, false) as never);

    const loading = threads.load();
    await Promise.resolve();
    const commit = pendingTrash();
    const trashing = threads.trashThreads(['a']);
    await Promise.resolve();
    resolveStale(page([row('a', A), row('b', B)], null, false));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(ids(threads)).toEqual(['b']);

    commit();
    await trashing;
    await loading;
    expect(ids(threads)).toEqual(['b']);
    expect(listThreads.mock.calls.length).toBeGreaterThanOrEqual(2);
  });

  it('gives up after one deadline, keeps the projection and reads when the write settles', async () => {
    vi.useFakeTimers();
    const { threads, commit, trashing } = await loadedWithTrashInFlight();
    listThreads.mockResolvedValue(page([row('b', B)], null, false) as never);

    const loading = threads.load();
    await vi.advanceTimersByTimeAsync(4_999);
    expect(listThreads).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(2);
    await loading;
    // No stale page was published and none was read behind the write's back.
    expect(listThreads).not.toHaveBeenCalled();
    expect(ids(threads)).toEqual(['b']);

    commit();
    await trashing;
    await vi.advanceTimersByTimeAsync(0);
    // The trash's own refresh and the load that gave up both read now.
    expect(listThreads).toHaveBeenCalled();
    expect(ids(threads)).toEqual(['b']);
  });

  it('keeps checked rows through a head refresh that no longer lists them', async () => {
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('b', B)], null, false) as never);
    await threads.load();
    threads.selectedThreadIds = ['a'];
    listThreads.mockResolvedValueOnce(page([row('b', B)], null, false) as never);

    await threads.refreshHead();

    expect(ids(threads)).toEqual(['a', 'b']);
  });

  it('prunes with the backend key: equal dates fall back to the id', async () => {
    const threads = useThreadsStore();
    const same = '2026-08-09T00:00:00Z';
    listThreads.mockResolvedValueOnce(
      page([row('z', same), row('m', same), row('a', same)], { id: 'a' }, true) as never,
    );
    await threads.load();
    // The head page ends at m: z sorts ahead of it and is gone, a lies behind it.
    listThreads.mockResolvedValueOnce(page([row('m', same)], { id: 'm' }, true) as never);

    await threads.refreshHead();

    expect(ids(threads).sort()).toEqual(['a', 'm']);
  });

  it('keeps a restore inside the window at the top of a full one', async () => {
    const threads = useThreadsStore();
    const rows = Array.from({ length: MAX_LOADED_THREADS }, (_, index) =>
      row(`t${String(index).padStart(5, '0')}`, new Date(Date.UTC(2026, 0, 1) - index * 60_000).toISOString()));
    listThreads.mockResolvedValueOnce(page(rows, { id: rows.at(-1)!.id }, true) as never);
    await threads.load();
    threads.setViewportStart(rows[0]!.id);
    vi.mocked(backendGetThreads).mockResolvedValueOnce([row('x', '2025-01-01T00:00:00Z')] as never);

    await threads.ensureThreadsLoaded(['x']);

    expect(threads.threads).toHaveLength(MAX_LOADED_THREADS);
    expect(threads.find('x')).toBeDefined();
    expect(threads.hasMoreThreads).toBe(true);
  });

  it('refreshes loaded rows together with the missing ones when asked', async () => {
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('b', B)], null, false) as never);
    await threads.load();
    vi.mocked(backendGetThreads).mockResolvedValueOnce([
      { ...row('a', A), mailbox_names: JSON.stringify(['Projects']) }, row('x', '2026-08-01T00:00:00Z'),
    ] as never);

    await threads.ensureThreadsLoaded(['a', 'x'], { refreshLoaded: true });

    expect(backendGetThreads).toHaveBeenCalledTimes(1);
    expect(threads.find('a')?.mailboxNames).toEqual(['Projects']);
    expect(threads.find('x')).toBeDefined();
  });

  it('never publishes a retried page once a write has begun, whatever the timing', async () => {
    // The second write begins k microtasks after the replacement read resolved.
    for (let hops = 0; hops <= 10; hops += 1) {
      setActivePinia(createPinia());
      listThreads.mockReset();
      listCached.mockReset().mockResolvedValue(null);
      trash.mockReset();
      const threads = useThreadsStore();
      listThreads.mockResolvedValueOnce(page([row('a', A), row('b', B)], null, false) as never);
      await threads.load();

      let resolveFirst!: (value: unknown) => void;
      let resolveSecond!: (value: unknown) => void;
      let secondRead = false;
      listThreads
        .mockReturnValueOnce(new Promise((resolve) => { resolveFirst = resolve; }) as never)
        .mockImplementationOnce((() => {
          secondRead = true;
          return new Promise((resolve) => { resolveSecond = resolve; });
        }) as never)
        .mockResolvedValue(page([], null, false) as never);
      const loading = threads.load();
      await Promise.resolve();

      // The first trash overlaps the first read, so that page is obsolete.
      const commitFirst = pendingTrash();
      const first = threads.trashThreads(['a']);
      await new Promise((resolve) => setTimeout(resolve, 0));
      resolveFirst(page([row('a', A), row('b', B)], null, false));
      commitFirst();
      await first;
      await vi.waitFor(() => expect(secondRead).toBe(true));

      // The replacement read shows the world after the first trash; a second
      // trash begins right after it resolved and before load() resumed.
      let commitSecond!: () => void;
      const second = new Promise<void>((resolve) => { commitSecond = resolve; });
      const duringWrite: string[][] = [];
      let stop = () => {};
      resolveSecond(page([row('b', B), row('c', '2026-08-08T00:00:00Z')], null, false));
      for (let hop = 0; hop < hops; hop += 1) await Promise.resolve();
      const writing = threads.trackListWrite(() => second, []);
      stop = watch(() => ids(threads), (value) => duringWrite.push(value), { flush: 'sync' });
      await new Promise((resolve) => setTimeout(resolve, 0));
      stop();
      commitSecond();
      await writing;
      await loading;

      expect(duringWrite, `hops=${hops}`).toEqual([]);
    }
  });

  it('reloads at once when the writes settled while the cache read still held the load', async () => {
    vi.useFakeTimers();
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('b', B)], null, false) as never);
    await threads.load();
    let commitMute!: () => void;
    vi.mocked(backendSetThreadsMuted).mockReturnValueOnce(new Promise<void>((resolve) => { commitMute = resolve; }));
    const muting = threads.setThreadsMuted(['a'], true);
    await vi.advanceTimersByTimeAsync(0);
    let releaseCache!: (value: unknown) => void;
    listCached.mockReturnValueOnce(new Promise((resolve) => { releaseCache = resolve; }) as never);
    listThreads.mockClear().mockResolvedValue(page([row('a', A), row('b', B)], { id: 'b' }, true) as never);

    const loading = threads.load();
    // The fresh read times out while the cache IPC is still outstanding.
    await vi.advanceTimersByTimeAsync(5_001);
    commitMute();
    await muting;
    expect(listThreads).not.toHaveBeenCalled();
    releaseCache(null);
    await loading;
    await vi.advanceTimersByTimeAsync(0);

    expect(listThreads).toHaveBeenCalled();
    expect(ids(threads)).toEqual(['a', 'b']);
    expect(threads.hasMoreThreads).toBe(true);
  });

  it('does not take the disk cache for a reload that follows a write', async () => {
    vi.useFakeTimers();
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('b', B)], null, false) as never);
    await threads.load();
    const commit = pendingTrash();
    const trashing = threads.trashThreads(['a']);
    await vi.advanceTimersByTimeAsync(0);
    const loading = threads.load();
    await vi.advanceTimersByTimeAsync(5_001);
    await loading;
    // The snapshot on disk was saved before the trash.
    listCached.mockClear().mockResolvedValue(page([row('a', A), row('b', B)], null, false) as never);
    listThreads.mockClear().mockResolvedValue(page([row('b', B)], null, false) as never);
    const seen: string[][] = [];
    const stop = watch(() => ids(threads), (value) => seen.push(value), { flush: 'sync' });

    commit();
    await trashing;
    await vi.advanceTimersByTimeAsync(0);
    stop();

    expect(listCached).not.toHaveBeenCalled();
    expect(seen.flat()).not.toContain('a');
    expect(ids(threads)).toEqual(['b']);
  });

  it('carries a stronger head refresh forward until one publishes with it', async () => {
    vi.useFakeTimers();
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(
      page([row('a', A), row('b', B), row('c', '2026-08-08T00:00:00Z')], { id: 'c' }, true) as never,
    );
    await threads.load();
    const commit = pendingTrash();
    const trashing = threads.trashThreads(['b']);
    await vi.advanceTimersByTimeAsync(0);
    const refreshing = threads.refreshHead({ revalidateCachedRows: true });
    await vi.advanceTimersByTimeAsync(5_001);
    await refreshing;
    listThreads.mockReset().mockResolvedValue(page([row('a', A)], { id: 'a' }, true) as never);
    // The retry's tail read stays out until the ordinary refresh is done; the
    // backend no longer has c.
    let releaseRetry!: (rows: unknown) => void;
    vi.mocked(backendGetThreads).mockReset()
      .mockReturnValueOnce(new Promise((resolve) => { releaseRetry = resolve; }) as never)
      .mockResolvedValue([] as never);

    commit();
    await trashing;
    await vi.advanceTimersByTimeAsync(50);
    releaseRetry([]);
    await vi.advanceTimersByTimeAsync(50);

    expect(ids(threads)).toEqual(['a']);
  });

  it('does not take the disk snapshot when a retried head refresh finds the list empty', async () => {
    vi.useFakeTimers();
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A)], null, false) as never);
    await threads.load();
    let resolveOld!: (value: unknown) => void;
    listThreads.mockReturnValueOnce(new Promise((resolve) => { resolveOld = resolve; }) as never);
    const refreshing = threads.refreshHead();
    await vi.advanceTimersByTimeAsync(0);
    const commit = pendingTrash();
    const trashing = threads.trashThreads(['a']);
    await vi.advanceTimersByTimeAsync(5_001);
    resolveOld(page([row('a', A)], null, false));
    await refreshing;
    // The snapshot on disk predates the trash; the fresh page is slow.
    listCached.mockClear().mockResolvedValue(page([row('a', A)], null, false) as never);
    listThreads.mockReset().mockImplementation((() => new Promise((resolve) => {
      setTimeout(() => resolve(page([], null, false)), 100);
    })) as never);
    const seen: string[][] = [];
    const stop = watch(() => ids(threads), (value) => seen.push(value), { flush: 'sync' });

    commit();
    await trashing;
    await vi.advanceTimersByTimeAsync(500);
    stop();

    expect(listCached).not.toHaveBeenCalled();
    expect(seen.flat()).not.toContain('a');
    expect(ids(threads)).toEqual([]);
  });

  it('does not let a late undo read overwrite a later mute', async () => {
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('b', B)], null, false) as never);
    await threads.load();
    let releaseStale!: (rows: unknown) => void;
    vi.mocked(backendGetThreads).mockReset()
      .mockReturnValueOnce(new Promise((resolve) => { releaseStale = resolve; }) as never)
      .mockResolvedValue([{ ...row('a', A), is_muted: true }] as never);

    const restoring = threads.ensureThreadsLoaded(['a'], { refreshLoaded: true });
    await Promise.resolve();
    vi.mocked(backendSetThreadsMuted).mockResolvedValueOnce(undefined);
    await threads.setThreadsMuted(['a'], true);
    releaseStale([row('a', A)]);
    await restoring;

    expect(threads.find('a')?.isMuted).toBe(true);
  });

  it('does not bring back a row that left the list while the undo read ran', async () => {
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('b', B)], null, false) as never);
    await threads.load();
    let releaseStale!: (rows: unknown) => void;
    vi.mocked(backendGetThreads).mockReset()
      .mockReturnValueOnce(new Promise((resolve) => { releaseStale = resolve; }) as never)
      .mockResolvedValue([row('a', A)] as never);

    const restoring = threads.ensureThreadsLoaded(['a'], { refreshLoaded: true });
    await Promise.resolve();
    const commit = pendingTrash();
    const trashing = threads.trashThreads(['a']);
    await Promise.resolve();
    commit();
    await trashing;
    releaseStale([row('a', A)]);
    await restoring;

    expect(threads.find('a')).toBeUndefined();
  });

  it('keeps a restore inside the window with no viewport anchor', async () => {
    const threads = useThreadsStore();
    const rows = Array.from({ length: MAX_LOADED_THREADS }, (_, index) =>
      row(`t${String(index).padStart(5, '0')}`, new Date(Date.UTC(2026, 0, 1) - index * 60_000).toISOString()));
    listThreads.mockResolvedValueOnce(page(rows, { id: rows.at(-1)!.id }, true) as never);
    await threads.load();
    // No viewport was ever reported.
    vi.mocked(backendGetThreads).mockResolvedValueOnce([row('x', '2025-01-01T00:00:00Z')] as never);

    await threads.ensureThreadsLoaded(['x']);

    expect(threads.threads).toHaveLength(MAX_LOADED_THREADS);
    expect(threads.find('x')).toBeDefined();
    expect(threads.hasMoreThreads).toBe(true);
  });

  it('asks again in one batch for a row beyond page one when a write overtook the restore', async () => {
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('m', B)], { id: 'm' }, true) as never);
    await threads.load();
    // The page-2 row was trashed and is back out of the list.
    let releaseFirst!: (rows: unknown) => void;
    vi.mocked(backendGetThreads).mockReset()
      .mockReturnValueOnce(new Promise((resolve) => { releaseFirst = resolve; }) as never)
      .mockResolvedValue([row('p', '2026-08-01T00:00:00Z')] as never);

    const restoring = threads.ensureThreadsLoaded(['p'], { refreshLoaded: true });
    await Promise.resolve();
    // An unrelated write commits while the restore read is out.
    vi.mocked(backendSetThreadsMuted).mockResolvedValueOnce(undefined);
    await threads.setThreadsMuted(['m'], true);
    releaseFirst([]);
    // The call resolves with the row in place: whoever reveals it can pick the focus.
    await restoring;

    expect(threads.find('p')).toBeDefined();
    expect(vi.mocked(backendGetThreads).mock.calls.map(([requested]) => requested)).toEqual([['p'], ['p']]);
  });

  it('keeps a later removal of the row a restore is owed for', async () => {
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('p', B)], null, false) as never);
    await threads.load();
    let releaseFirst!: (rows: unknown) => void;
    vi.mocked(backendGetThreads).mockReset()
      .mockReturnValueOnce(new Promise((resolve) => { releaseFirst = resolve; }) as never)
      .mockResolvedValue([row('p', B)] as never);
    const restoring = threads.ensureThreadsLoaded(['p'], { refreshLoaded: true });
    await Promise.resolve();

    // p is trashed again while the restore read is still out.
    const commit = pendingTrash();
    const trashing = threads.trashThreads(['p']);
    await Promise.resolve();
    commit();
    await trashing;
    releaseFirst([row('p', B)]);
    await restoring;
    await new Promise((resolve) => setTimeout(resolve, 0));

    expect(threads.find('p')).toBeUndefined();
  });

  describe('a restore read racing a second removal of the same row', () => {
    async function restoreOfPageTwoRow(secondTrash: 'fails' | 'succeeds') {
      const threads = useThreadsStore();
      listThreads.mockResolvedValueOnce(page([row('a', A)], { id: 'a' }, true) as never);
      await threads.load();
      let releaseRestore!: (rows: unknown) => void;
      vi.mocked(backendGetThreads).mockReset()
        .mockReturnValueOnce(new Promise((resolve) => { releaseRestore = resolve; }) as never)
        .mockResolvedValue([row('p', B)] as never);
      const restoring = threads.ensureThreadsLoaded(['p'], { refreshLoaded: true });
      await Promise.resolve();
      // A sweep trashes p again while the restore read is out.
      let settle!: () => void;
      trash.mockReturnValueOnce(new Promise((resolve, reject) => {
        settle = secondTrash === 'fails'
          ? () => reject(new Error('offline'))
          : () => resolve({ undo_token: 't', undo_thread_ids: ['p'], permanently_deleted: [] } as never);
      }) as never);
      const trashing = threads.trashThreads(['p']).catch(() => undefined);
      await Promise.resolve();
      return { threads, restoring, releaseRestore: () => releaseRestore([row('p', B)]), settle, trashing };
    }

    it('shows the row when the second trash fails after the restore read returned', async () => {
      const { threads, restoring, releaseRestore, settle, trashing } = await restoreOfPageTwoRow('fails');
      releaseRestore();
      settle();
      await trashing;
      await restoring;
      expect(threads.find('p')).toBeDefined();
    });

    it('shows the row when the second trash fails before the restore read returned', async () => {
      const { threads, restoring, releaseRestore, settle, trashing } = await restoreOfPageTwoRow('fails');
      settle();
      await trashing;
      releaseRestore();
      await restoring;
      expect(threads.find('p')).toBeDefined();
    });

    it('keeps the row out when the second trash succeeds, whatever restore started meanwhile', async () => {
      const { threads, restoring, releaseRestore, settle, trashing } = await restoreOfPageTwoRow('succeeds');
      settle();
      await trashing;
      // An unrelated restore starting and finishing must not make the removal forgettable.
      vi.mocked(backendGetThreads).mockResolvedValueOnce([row('q', B)] as never);
      await threads.ensureThreadsLoaded(['q']);
      releaseRestore();
      await restoring;
      expect(threads.find('p')).toBeUndefined();
      expect(threads.find('q')).toBeDefined();
    });
  });

  it('publishes the read made after a second folder move although another read replaced the row meanwhile', async () => {
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('r', B)], { id: 'r' }, true) as never);
    await threads.load();
    listThreads.mockResolvedValue(page([row('a', A)], { id: 'a' }, true) as never);
    let releaseTail!: (rows: unknown) => void;
    vi.mocked(backendGetThreads).mockReset()
      .mockReturnValueOnce(new Promise((resolve) => { releaseTail = resolve; }) as never)
      .mockResolvedValueOnce([{ ...row('r', B), subject: 'in B' }] as never)
      .mockResolvedValue([{ ...row('r', B), subject: 'back in A' }] as never);

    // A head refresh holds its snapshot while two moves, A to B and back, run.
    const refreshing = threads.refreshHead({ revalidateCachedRows: true });
    await new Promise((resolve) => setTimeout(resolve, 0));
    await threads.trackListWrite(async () => {}, ['r']);
    await threads.ensureThreadsLoaded(['r'], { refreshLoaded: true });
    expect(threads.find('r')?.subject).toBe('in B');
    await threads.trackListWrite(async () => {}, ['r']);
    releaseTail([{ ...row('r', B), subject: 'stale' }]);
    await refreshing;

    expect(threads.find('r')?.subject).toBe('back in A');
  });

  it('does not append the restored row after a trash that starts in the turn the read resolves', async () => {
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A)], { id: 'a' }, true) as never);
    await threads.load();
    let release!: (rows: unknown) => void;
    vi.mocked(backendGetThreads).mockReset()
      .mockReturnValueOnce(new Promise((resolve) => { release = resolve; }) as never)
      .mockResolvedValue([row('p', B)] as never);
    const restoring = threads.ensureThreadsLoaded(['p']);
    await Promise.resolve();
    trash.mockResolvedValueOnce({ undo_token: 't', undo_thread_ids: ['p'], permanently_deleted: [] } as never);

    release([row('p', B)]);
    const trashing = threads.trashThreads(['p']);
    await Promise.all([restoring, trashing]);

    expect(threads.find('p')).toBeUndefined();
  });

  it('asks again when writes outlast the deadline, so the restored row is still revealed', async () => {
    vi.useFakeTimers();
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A)], { id: 'a' }, true) as never);
    await threads.load();
    vi.mocked(backendGetThreads).mockReset().mockResolvedValue([row('p', B)] as never);
    // An unrelated write stays pending for longer than one deadline.
    let settle!: () => void;
    vi.mocked(backendSetThreadsMuted).mockReturnValueOnce(new Promise<void>((resolve) => { settle = resolve; }));
    const muting = threads.setThreadsMuted(['a'], true);
    await vi.advanceTimersByTimeAsync(0);

    const restoring = threads.ensureThreadsLoaded(['p']);
    await vi.advanceTimersByTimeAsync(6_000);
    expect(threads.find('p')).toBeUndefined();
    settle();
    await muting;
    await restoring;

    expect(threads.find('p')).toBeDefined();
  });

  it('gives up after two deadlines while overlapping writes never let the count reach zero', async () => {
    vi.useFakeTimers();
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A)], { id: 'a' }, true) as never);
    await threads.load();
    vi.mocked(backendGetThreads).mockReset().mockResolvedValue([row('p', B)] as never);
    const hold = () => {
      let done!: () => void;
      void threads.trackListWrite(() => new Promise<void>((resolve) => { done = resolve; }), ['a']);
      return done;
    };
    let finish = hold();
    let result: boolean | undefined;
    void threads.ensureThreadsLoaded(['p']).then((loaded) => { result = loaded; });
    for (let second = 0; second < 11; second += 1) {
      await vi.advanceTimersByTimeAsync(1_000);
      const next = hold();
      finish();
      finish = next;
    }

    expect(result).toBe(false);
    finish();
  });

  it('reports that it gave up while writes keep arriving, and when they go quiet', async () => {
    vi.useFakeTimers();
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A)], { id: 'a' }, true) as never);
    await threads.load();
    // Every read is overtaken by another write until the writes stop.
    let busy = true;
    vi.mocked(backendGetThreads).mockReset().mockImplementation(async () => {
      if (busy) {
        await new Promise((resolve) => setTimeout(resolve, 1_000));
        await threads.trackListWrite(async () => {}, ['a']);
      }
      return [row('p', B)] as never;
    });

    const restoring = threads.ensureThreadsLoaded(['p']);
    let quiet = false;
    void threads.whenListWritesQuiet().then(() => { quiet = true; });
    await vi.advanceTimersByTimeAsync(500);
    await threads.trackListWrite(async () => {}, ['a']);
    await vi.advanceTimersByTimeAsync(999);
    expect(quiet).toBe(false);
    await vi.advanceTimersByTimeAsync(11_000);

    await expect(restoring).resolves.toBe(false);
    expect(threads.find('p')).toBeUndefined();
    busy = false;
    await vi.advanceTimersByTimeAsync(2_000);
    expect(quiet).toBe(true);
    await expect(threads.ensureThreadsLoaded(['p'])).resolves.toBe(true);
    expect(threads.find('p')).toBeDefined();
  });

  it('does not let an older targeted fetch overwrite a newer one', async () => {
    const threads = useThreadsStore();
    listThreads.mockResolvedValueOnce(page([row('a', A), row('r', B)], { id: 'r' }, true) as never);
    await threads.load();
    let releaseOld!: (rows: unknown) => void;
    vi.mocked(backendGetThreads).mockReset()
      .mockReturnValueOnce(new Promise((resolve) => { releaseOld = resolve; }) as never)
      .mockResolvedValue([{ ...row('r', B), subject: 'newer' }] as never);

    const older = threads.refreshThreads(['r']);
    await Promise.resolve();
    await threads.refreshThreads(['r']);
    expect(threads.find('r')?.subject).toBe('newer');
    releaseOld([{ ...row('r', B), subject: 'older' }]);
    await older;

    expect(threads.find('r')?.subject).toBe('newer');
  });

  it('waits for a pending mark-read before a targeted read publishes', async () => {
    const threads = useThreadsStore();
    const unread = { ...row('a', A), unread_count: 1 };
    listThreads.mockResolvedValueOnce(page([unread], null, false) as never);
    await threads.load();
    let committed = false;
    vi.mocked(backendGetThreads).mockReset()
      .mockImplementation(async () => [{ ...row('a', A), unread_count: committed ? 0 : 1 }] as never);
    let finish!: () => void;
    vi.mocked(backendSetThreadsRead).mockReturnValueOnce(new Promise((resolve) => {
      finish = () => { committed = true; resolve([{ thread_id: 'a', unread_count: 0, undo: null }]); };
    }));

    const marking = threads.setThreadsRead(['a'], true);
    await Promise.resolve();
    const reading = threads.ensureThreadsLoaded(['a'], { refreshLoaded: true });
    await new Promise((resolve) => setTimeout(resolve, 0));
    finish();
    await Promise.all([marking, reading]);

    expect(threads.find('a')?.unreadCount).toBe(0);
  });
});
