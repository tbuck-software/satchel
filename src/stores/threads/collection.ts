import { shallowRef, type Ref } from 'vue';
import type { Thread } from '@/types/mail';
import type { WorkflowState } from '@/types/workflow';

export interface WorkflowRowMutation {
  threadId: string;
  state: WorkflowState;
  snoozeUntil?: string | null;
  /** Left untouched when omitted; a rollback restores the value it had. */
  unreadCount?: number;
}

/** `loadMore` is additive, so a long session grew the array — and every
 *  projection over it — without bound. */
export const MAX_LOADED_THREADS = 2000;

/** Three screens of context kept in front of the viewport, so a trim never
 *  removes what the user is about to scroll back to. */
const WINDOW_KEEP_AHEAD_ROWS = 120;

/** What the threads store exposes of the Collection. */
export type ThreadCollectionSurface = Pick<
  ThreadCollection,
  'threads' | 'find' | 'setViewportStart' | 'applyWorkflowStates' | 'removalGuard'
>;

/** What a read asks of the local writes that ran while it was in flight. */
export interface ThreadWatch {
  /** Measure from now on, e.g. before a repeated read. */
  restart(): void;
  /**
   * Ids no write touched since the watch began, no removal took out and no newer
   * fetch has published. Call it right before publishing: it claims `fetched`
   * (default: every watched id) for this fetch.
   */
  usable(fetched?: Iterable<string>): Set<string>;
  /** Ids a write other than a removal touched since: their read is out of date. */
  stale(): string[];
  release(): void;
}

export interface RemovalGuard {
  removed(threadId: string): boolean;
  release(): void;
}

export interface ThreadCollection {
  /** The store-facing subset; the rest is for Persistence and tests. */
  surface: ThreadCollectionSurface;
  threads: Ref<Thread[]>;
  find(threadId: string): Thread | undefined;
  /** Row the virtualizer currently starts at; the trim measures against it. */
  setViewportStart(threadId: string): void;
  /** `anchorless` trims the tail even when no viewport was reported (a restore must keep the cap). */
  enforceWindow(
    pinnedThreadIds: readonly string[],
    direction?: 'forward' | 'backward',
    options?: { anchorless?: boolean },
  ): Thread | undefined;
  /** Rebuild count of the id index. Observability for the O(1) lookup guard. */
  indexBuilds(): number;
  replaceAll(nextThreads: Thread[]): void;
  appendUnique(nextThreads: Thread[]): void;
  patchRows(patches: { id: string; values: Partial<Thread> }[]): void;
  replaceRow(threadId: string, nextThread: Thread): boolean;
  remove(threadId: string): Thread | undefined;
  applyWorkflowStates(mutations: WorkflowRowMutation[]): void;
  /** Records rows as taken out; the returned function takes that back, for a refused move. */
  noteRemoval(threadIds: Iterable<string>): () => void;
  /** Watches these rows for removal until released, with or without a read in flight. */
  removalGuard(threadIds: Iterable<string>): RemovalGuard;
  /** A local write touches these rows; `gone` marks them removed, `false` brings them back; no flag keeps the mark. */
  touch(threadIds: Iterable<string>, gone?: boolean): void;
  watch(threadIds: Iterable<string>): ThreadWatch;
}

/** Thread rows contain only scalars, arrays and participant records. */
function sameValue(left: unknown, right: unknown): boolean {
  if (left === right) return true;
  if (Array.isArray(left) && Array.isArray(right)) {
    return left.length === right.length && left.every((value, i) => sameValue(value, right[i]));
  }
  if (!left || !right || typeof left !== 'object' || typeof right !== 'object') return false;
  const a = left as Record<string, unknown>;
  const b = right as Record<string, unknown>;
  const keys = new Set([...Object.keys(a), ...Object.keys(b)]);
  return [...keys].every(key => sameValue(a[key], b[key]));
}

function sameRow(left: Thread, right: Thread): boolean {
  return sameValue(left, right);
}

/**
 * Own the source thread projection and its synchronous row mutations.
 *
 * Consumers that publish a page or merge a refresh must replace the outer
 * array. This is observable by the virtualized list, whose callers do not
 * deep-watch their item arrays.
 */
export function createThreadCollection(
  initialThreads: Thread[] = [],
): ThreadCollection {
  const threads = shallowRef<Thread[]>(initialThreads);

  // Keyed on array identity rather than a dirty flag, so a caller assigning
  // `store.threads` straight through the ref cannot leave the index stale.
  const positions = new Map<string, number>();
  let indexedArray: Thread[] | null = null;
  let indexBuildCount = 0;

  function index(): Map<string, number> {
    if (indexedArray === threads.value) return positions;
    positions.clear();
    threads.value.forEach((thread, position) => positions.set(thread.id, position));
    indexedArray = threads.value;
    indexBuildCount += 1;
    return positions;
  }

  function indexBuilds(): number {
    return indexBuildCount;
  }

  function find(threadId: string): Thread | undefined {
    const position = index().get(threadId);
    return position === undefined ? undefined : threads.value[position];
  }

  function replaceAll(nextThreads: Thread[]) {
    const previous = threads.value;
    const known = index();
    const reused = nextThreads.map((thread) => {
      const position = known.get(thread.id);
      const prior = position === undefined ? undefined : previous[position];
      return prior && sameRow(prior, thread) ? prior : thread;
    });
    if (reused.length === previous.length && reused.every((row, i) => row === previous[i])) return;
    threads.value = reused;
  }

  let viewportStartId = '';
  function setViewportStart(threadId: string) {
    viewportStartId = threadId;
  }

  /**
   * Trim the front of the array back to `MAX_LOADED_THREADS`.
   *
   * Only rows far behind the viewport go; the active thread and the current
   * selection are kept in their original order and do not count as dropped,
   * so the cut walks further to still shed `overflow` rows.
   */
  function enforceWindow(
    pinnedThreadIds: readonly string[],
    direction: 'forward' | 'backward' = 'forward',
    { anchorless = false }: { anchorless?: boolean } = {},
  ): Thread | undefined {
    const overflow = threads.value.length - MAX_LOADED_THREADS;
    if (overflow <= 0) return;
    // Without a known viewport a trim would be a guess about what is on screen.
    const viewportIndex = viewportStartId ? index().get(viewportStartId) : undefined;
    if (viewportIndex === undefined && !(anchorless && direction === 'backward')) return;
    if (direction === 'backward') {
      const floor = viewportIndex === undefined ? 0 : viewportIndex + WINDOW_KEEP_AHEAD_ROWS;
      const pinned = new Set(pinnedThreadIds);
      let dropped = 0;
      let cut = threads.value.length;
      const kept: Thread[] = [];
      while (cut > floor && dropped < overflow) {
        const thread = threads.value[--cut]!;
        if (pinned.has(thread.id)) kept.unshift(thread);
        else dropped += 1;
      }
      if (!dropped) return;
      const boundary = threads.value[cut - 1];
      replaceAll([...threads.value.slice(0, cut), ...kept]);
      return boundary;
    }
    const limit = viewportIndex! - WINDOW_KEEP_AHEAD_ROWS;
    if (limit <= 0) return;

    const pinned = new Set(pinnedThreadIds);
    const kept: Thread[] = [];
    let dropped = 0;
    let cut = 0;
    while (cut < limit && dropped < overflow) {
      const thread = threads.value[cut]!;
      if (pinned.has(thread.id)) kept.push(thread);
      else dropped += 1;
      cut += 1;
    }
    if (dropped === 0) return;
    const boundary = threads.value[cut];
    replaceAll([...kept, ...threads.value.slice(cut)]);
    return boundary;
  }

  function appendUnique(nextThreads: Thread[]) {
    const known = index();
    const appended = nextThreads.filter((thread) => !known.has(thread.id));
    replaceAll([...threads.value, ...appended]);
  }

  function replaceRow(threadId: string, nextThread: Thread): boolean {
    const position = index().get(threadId);
    if (position === undefined) return false;
    const nextThreads = [...threads.value];
    nextThreads[position] = nextThread;
    replaceAll(nextThreads);
    return true;
  }

  function remove(threadId: string): Thread | undefined {
    const removed = find(threadId);
    noteRemoval([threadId]);
    touch([threadId], true);
    replaceAll(threads.value.filter((thread) => thread.id !== threadId));
    return removed;
  }

  /**
   * Apply a whole batch as one publication.
   *
   * Writing the rows one by one made the list and contact projections rerun
   * per thread; a bulk transition over a date section published hundreds of
   * times for a single user action.
   */
  function applyWorkflowStates(mutations: WorkflowRowMutation[]) {
    if (mutations.length === 0) return;
    const byId = new Map(mutations.map((mutation) => [mutation.threadId, mutation]));
    patchRows([...byId.values()].map((mutation) => ({
      id: mutation.threadId,
      values: {
        workflowState: mutation.state,
        workflowChangedAt: new Date().toISOString(),
        snoozeUntil: mutation.state === 'snoozed'
          ? mutation.snoozeUntil || new Date(Date.now() + 2 * 60 * 60_000).toISOString()
          : undefined,
        ...(mutation.unreadCount === undefined ? {} : { unreadCount: mutation.unreadCount }),
      },
    })));
  }

  /**
   * Replace the patched rows in place of a copy.
   *
   * Row positions do not move, so the id index carries over to the new array
   * instead of being rebuilt, and unpatched rows are not compared at all.
   */
  function patchRows(patches: { id: string; values: Partial<Thread> }[]) {
    touch(patches.map(({ id }) => id));
    const known = index();
    let nextThreads: Thread[] | null = null;
    for (const { id, values } of patches) {
      const position = known.get(id);
      if (position === undefined) continue;
      const source = nextThreads ?? threads.value;
      const prior = source[position]!;
      const patched = { ...prior, ...values };
      if (sameRow(prior, patched)) continue;
      nextThreads ??= [...threads.value];
      nextThreads[position] = patched;
    }
    if (!nextThreads) return;
    threads.value = nextThreads;
    indexedArray = nextThreads;
  }

  // One generation per row, kept only while a read watches: a read publishes
  // the rows no local write touched since it began. Negative means removed.
  // `published` holds the fetch each row last took data from: an older fetch
  // must not overwrite a newer one.
  const gens = new Map<string, number>();
  const published = new Map<string, number>();
  let watching = 0;
  let fetches = 0;
  const gen = (id: string) => gens.get(id) ?? 0;

  function touch(ids: Iterable<string>, gone?: boolean) {
    if (!watching) return;
    for (const id of ids) gens.set(id, ((gone ?? gen(id) < 0) ? -1 : 1) * (Math.abs(gen(id)) + 1));
  }

  // Unlike `gens`, held across the gaps between reads, and only while someone asks.
  const guards = new Set<{ watched: Set<string>; gone: Set<string> }>();

  function noteRemoval(ids: Iterable<string>): () => void {
    const added: Array<() => void> = [];
    for (const id of ids) {
      for (const { watched, gone } of guards) {
        if (!watched.has(id) || gone.has(id)) continue;
        gone.add(id);
        added.push(() => gone.delete(id));
      }
    }
    return () => added.forEach((undo) => undo());
  }

  function removalGuard(ids: Iterable<string>): RemovalGuard {
    const guard = { watched: new Set(ids), gone: new Set<string>() };
    guards.add(guard);
    return {
      removed: (threadId) => guard.gone.has(threadId),
      release: () => { guards.delete(guard); },
    };
  }

  function watch(ids: Iterable<string>): ThreadWatch {
    watching += 1;
    const watched = [...ids];
    let at: Array<readonly [string, number]> = [];
    let fetch = 0;
    const keep = (include: (now: number, then: number) => boolean) => at.filter(([id, then]) => include(gen(id), then)).map(([id]) => id);
    return {
      restart() {
        fetch = ++fetches;
        at = watched.map((id) => [id, gen(id)] as const);
      },
      usable(fetched) {
        const read = fetched && new Set(fetched);
        const ok = new Set(keep((now, then) => now === then && now >= 0));
        for (const id of ok) {
          if (read && !read.has(id)) continue;
          if ((published.get(id) ?? 0) > fetch) ok.delete(id);
          else published.set(id, fetch);
        }
        return ok;
      },
      stale: () => keep((now, then) => now !== then && now >= 0),
      release() {
        if (--watching === 0) { gens.clear(); published.clear(); }
      },
    };
  }

  return {
    touch,
    watch,
    noteRemoval,
    removalGuard,
    surface: { threads, find, setViewportStart, applyWorkflowStates, removalGuard },
    threads,
    find,
    indexBuilds,
    setViewportStart,
    enforceWindow,
    replaceAll,
    appendUnique,
    patchRows,
    replaceRow,
    remove,
    applyWorkflowStates,
  };
}
