import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  backendCreateTask,
  backendDeleteTaskList,
  backendListTaskLists,
  backendListTasks,
  backendSetTaskCompleted,
  backendSyncTasks,
  type BackendTask,
  type BackendTaskList,
} from '@/services/backend/tasks';
import { ALL_LISTS, SYNC_ON_OPEN_MS, fieldsOf, useTasksStore } from './tasks';

vi.mock('@/services/backend/core', () => ({ backendCommandsAvailable: vi.fn(() => true) }));
vi.mock('@/services/backend/tasks', () => ({
  backendCreateTask: vi.fn(),
  backendCreateTaskList: vi.fn(),
  backendDeleteTask: vi.fn(),
  backendDeleteTaskList: vi.fn(),
  backendListTaskLists: vi.fn(),
  backendListTasks: vi.fn(),
  backendRenameTaskList: vi.fn(),
  backendRestoreTask: vi.fn(),
  backendSetTaskCompleted: vi.fn(),
  backendSyncTasks: vi.fn(),
  backendUndoTaskAdvance: vi.fn(),
  backendUpdateTask: vi.fn(),
}));

function list(id: string, over: Partial<BackendTaskList> = {}): BackendTaskList {
  return { id, name: id, provider: 'caldav', read_only: false, ...over } as BackendTaskList;
}

function task(id: string, over: Partial<BackendTask> = {}): BackendTask {
  return {
    id, title: id, notes: '', due_at: null, reminder_at: null, priority: 0, completed_at: null,
    recurrence: null, updated_at: '2026-12-01T00:00:00Z', ...over,
  } as BackendTask;
}

describe('tasks store', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.resetAllMocks();
    vi.mocked(backendListTaskLists).mockResolvedValue([]);
    vi.mocked(backendListTasks).mockResolvedValue([]);
  });

  it('files new tasks in the local default list unless the active list is writable', async () => {
    vi.mocked(backendListTaskLists).mockResolvedValue([
      list('remote', { read_only: true }),
      list('open'),
      list('local', { provider: 'local', name: '' }),
    ]);
    const store = useTasksStore();
    await store.load();

    expect(store.defaultListId).toBe('local');
    expect(store.targetListId).toBe('local');
    store.activeListId = 'open';
    expect(store.targetListId).toBe('open');
    store.activeListId = 'remote';
    expect(store.targetListId).toBe('local');
  });

  it('falls back to all lists when the active list disappears on reload', async () => {
    vi.mocked(backendListTaskLists).mockResolvedValue([list('a')]);
    const store = useTasksStore();
    store.activeListId = 'gone';
    await store.load();
    expect(store.activeListId).toBe(ALL_LISTS);
  });

  it('refuses to create a task without any writable list', async () => {
    const store = useTasksStore();
    await expect(store.create({ title: 'x' } as never)).rejects.toThrow('backend.errors.taskListNotFound');
    expect(backendCreateTask).not.toHaveBeenCalled();
  });

  it('shows a completed task at once and puts it back when the backend refuses', async () => {
    const open = task('t1');
    const store = useTasksStore();
    store.tasks = [open];
    let fail!: (error: Error) => void;
    vi.mocked(backendSetTaskCompleted).mockReturnValue(new Promise((_, reject) => { fail = reject; }));

    const pending = store.setCompleted(open, true);
    expect(store.find('t1')?.completed_at).not.toBeNull();
    fail(new Error('nope'));
    await expect(pending).rejects.toThrow('nope');
    expect(store.find('t1')?.completed_at).toBeNull();
  });

  it('does not flash a repeating task as completed while it moves to its next date', async () => {
    const repeating = task('r1', { recurrence: 'simple' });
    const store = useTasksStore();
    store.tasks = [repeating];
    const next = task('r1', { recurrence: 'simple', due_at: '2026-12-08T09:00:00Z' });
    let finish!: (value: BackendTask) => void;
    vi.mocked(backendSetTaskCompleted).mockReturnValue(new Promise((resolve) => { finish = resolve; }));

    const pending = store.setCompleted(repeating, true);
    expect(store.find('r1')?.completed_at).toBeNull();
    finish(next);
    await pending;
    expect(store.find('r1')?.due_at).toBe('2026-12-08T09:00:00Z');
  });

  it('syncs when opened only if the last sync is older than the interval', async () => {
    vi.useFakeTimers();
    try {
      vi.setSystemTime(new Date('2026-12-01T10:00:00Z'));
      vi.mocked(backendSyncTasks).mockResolvedValue({ errors: ['e'] } as never);
      const store = useTasksStore();

      expect(await store.syncIfStale()).toEqual(['e']);
      expect(await store.syncIfStale()).toEqual([]);
      vi.setSystemTime(Date.now() + SYNC_ON_OPEN_MS + 1);
      await store.syncIfStale();
      expect(backendSyncTasks).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('resets the active list when it is deleted', async () => {
    vi.mocked(backendDeleteTaskList).mockResolvedValue(undefined as never);
    const store = useTasksStore();
    store.activeListId = 'a';
    await store.deleteList('a');
    expect(store.activeListId).toBe(ALL_LISTS);
  });

  it('exposes exactly the editable fields of a task', () => {
    expect(Object.keys(fieldsOf(task('t')))).toEqual(['title', 'notes', 'due_at', 'reminder_at', 'priority', 'completed_at']);
  });
});
