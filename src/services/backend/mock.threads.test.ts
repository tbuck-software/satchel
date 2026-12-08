// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendThreadCursor, BackendThreadPage, BackendTrashReceipt } from './threads';

describe('mock thread pagination', () => {
  beforeEach(() => {
    vi.resetModules();
    window.history.replaceState({}, '', '/?mockExtraThreads=2400');
  });

  it('pages over more than 2000 rows in both directions using the requested scope', async () => {
    const { sendCommand } = await import('./mock');
    const scope = { account_id: 'acc-work', workflow_state: 'done', limit: 400 };
    const defaultPage = await sendCommand<BackendThreadPage>('list_threads', { input: {
      account_id: 'acc-work', workflow_state: 'done',
    } });
    expect(defaultPage.threads).toHaveLength(200);
    const cappedPage = await sendCommand<BackendThreadPage>('list_threads', { input: { ...scope, limit: 5000 } });
    expect(cappedPage.threads).toHaveLength(1000);
    const minimumPage = await sendCommand<BackendThreadPage>('list_threads', { input: { ...scope, limit: 0 } });
    expect(minimumPage.threads).toHaveLength(1);
    const pages: BackendThreadPage[] = [];
    let cursor: BackendThreadCursor | null = null;
    do {
      const page: BackendThreadPage = await sendCommand<BackendThreadPage>('list_threads', { input: { ...scope, cursor } });
      pages.push(page);
      cursor = page.next_cursor;
      expect(pages.length).toBeLessThan(10);
    } while (cursor);
    const rows = pages.flatMap(page => page.threads);
    expect(rows.length).toBeGreaterThanOrEqual(2400);
    expect(new Set(rows.map(row => row.id)).size).toBe(rows.length);
    expect(pages[0]!.has_more).toBe(true);
    expect(rows.every(row => row.account_id === 'acc-work' && row.workflow_state === 'done')).toBe(true);
    const anchor = pages[3]!.threads[0]!;
    const previous = await sendCommand<BackendThreadPage>('list_threads', { input: {
      ...scope, before_cursor: { id: anchor.id, last_message_date: anchor.last_message_date },
    } });
    expect(previous.threads.map(row => row.id)).toEqual(pages[2]!.threads.map(row => row.id));
    const inbox = await sendCommand<BackendThreadPage>('list_threads', { input: {
      mailbox_kind: 'section', mailbox_value: 'inbox', limit: 1000,
    } });
    expect(inbox.threads.every(row => ['inbox', 'todo'].includes(row.workflow_state))).toBe(true);
    expect(inbox.threads.some(row => row.id.startsWith('th-extra-'))).toBe(false);
    const other = await sendCommand<BackendThreadPage>('list_threads', { input: {
      account_id: 'does-not-exist', limit: 2,
    } });
    expect(other).toEqual({ threads: [], next_cursor: null, has_more: false });
  }, 20000);
});

describe('mock thread seed', () => {
  beforeEach(() => {
    vi.resetModules();
    window.history.replaceState({}, '', '/?mockExtraThreads=0');
  });

  it('counts exactly the messages the reader will load', async () => {
    const { sendCommand } = await import('./mock');
    const page = await sendCommand<BackendThreadPage>('list_threads', { input: { limit: 1000 } });
    expect(page.threads.length).toBeGreaterThan(0);
    const mismatches: string[] = [];
    for (const thread of page.threads) {
      const messages = await sendCommand<unknown[]>('list_messages_preview', { threadId: thread.id });
      if (messages.length !== thread.message_count) {
        mismatches.push(`${thread.id}: ${thread.message_count} listed, ${messages.length} seeded`);
      }
    }
    expect(mismatches).toEqual([]);
  });
});

describe('mock spam receipt', () => {
  beforeEach(() => {
    vi.resetModules();
    window.history.replaceState({}, '', '/');
  });

  it('answers like the backend: a receipt that undo_trash reverses', async () => {
    const { sendCommand } = await import('./mock');
    const listed = await sendCommand<BackendThreadPage>('list_threads', { input: { limit: 1 } });
    const id = listed.threads[0]!.id;

    const receipt = await sendCommand<BackendTrashReceipt>('mark_threads_spam', { input: { thread_ids: [id] } });
    expect(receipt.undo_thread_ids).toEqual([id]);
    expect(receipt.undo_token).toBeTruthy();
    await expect(sendCommand('get_thread', { threadId: id })).rejects.toBeTruthy();

    await sendCommand('undo_trash', { receiptId: receipt.undo_token });
    await expect(sendCommand<{ id: string }>('get_thread', { threadId: id })).resolves.toMatchObject({ id });
  });
});

describe('mock workflow and folder moves', () => {
  beforeEach(() => {
    vi.resetModules();
    window.history.replaceState({}, '', '/?mockExtraThreads=0');
  });

  it('refuses the transitions the core refuses, with a key instead of a sentence', async () => {
    const { sendCommand } = await import('./mock');
    const page = await sendCommand<BackendThreadPage>('list_threads', { input: { workflow_state: 'done', limit: 1 } });
    const done = page.threads[0]!;

    const result = await sendCommand<{ applied: string[]; failed: Array<{ thread_id: string; code: string; error: string }> }>(
      'transition_threads',
      { input: { threads: [{ thread_id: done.id, from: 'done' }], to: 'waiting' } },
    );

    expect(result.applied).toEqual([]);
    expect(result.failed).toEqual([{
      thread_id: done.id, code: 'invalid_transition', found: null, error: 'backend.errors.workflowInvalidTransition',
    }]);
    const after = await sendCommand<BackendThreadPage>('list_threads', { input: { workflow_state: 'done', limit: 1000 } });
    expect(after.threads.some((row) => row.id === done.id)).toBe(true);
  });

  it('moves the thread between folders and Undo puts it back', async () => {
    const { sendCommand } = await import('./mock');
    const inbox = await sendCommand<BackendThreadPage>('list_threads', { input: {
      mailbox_kind: 'section', mailbox_value: 'inbox', limit: 1000,
    } });
    const moved = inbox.threads[0]!;
    const folder = async (name: string) => (await sendCommand<BackendThreadPage>('list_threads', { input: {
      mailbox_kind: 'folder', mailbox_value: name, limit: 1000,
    } })).threads.map((row) => row.id);

    const receipt = await sendCommand<BackendTrashReceipt>('move_threads_to_folder', { input: {
      thread_ids: [moved.id], target_folder_id: 'acc-work:Projects',
    } });

    expect(receipt.undo_thread_ids).toEqual([moved.id]);
    expect(await folder('Projects')).toEqual([moved.id]);
    const left = await sendCommand<BackendThreadPage>('list_threads', { input: {
      mailbox_kind: 'section', mailbox_value: 'inbox', limit: 1000,
    } });
    expect(left.threads.some((row) => row.id === moved.id)).toBe(false);

    await sendCommand('undo_trash', { receiptId: receipt.undo_token });

    expect(await folder('Projects')).toEqual([]);
    const back = await sendCommand<BackendThreadPage>('list_threads', { input: {
      mailbox_kind: 'section', mailbox_value: 'inbox', limit: 1000,
    } });
    expect(back.threads.some((row) => row.id === moved.id)).toBe(true);
  });

  it('invalidates a folder receipt once the thread moved again', async () => {
    const { sendCommand } = await import('./mock');
    const inbox = await sendCommand<BackendThreadPage>('list_threads', { input: {
      mailbox_kind: 'section', mailbox_value: 'inbox', limit: 1000,
    } });
    const moved = inbox.threads[0]!;
    const move = (folder: string) => sendCommand<BackendTrashReceipt>('move_threads_to_folder', { input: {
      thread_ids: [moved.id], target_folder_id: `acc-work:${folder}`,
    } });
    const names = async (folder: string) => (await sendCommand<BackendThreadPage>('list_threads', { input: {
      mailbox_kind: 'folder', mailbox_value: folder, limit: 1000,
    } })).threads.map((row) => row.id);

    const first = await move('Projects');
    await move('Receipts');

    await expect(sendCommand('undo_trash', { receiptId: first.undo_token })).rejects.toThrow('mailUndoUnavailable');
    expect(await names('Receipts')).toEqual([moved.id]);
    expect(await names('Projects')).toEqual([]);
  });

  it('reports a lost compare-and-swap and a missing thread as keys with structured states', async () => {
    const { sendCommand } = await import('./mock');
    const page = await sendCommand<BackendThreadPage>('list_threads', { input: { workflow_state: 'done', limit: 1 } });
    const done = page.threads[0]!;

    const result = await sendCommand<{ failed: Array<{ thread_id: string; code: string; found: string | null; error: string }> }>(
      'transition_threads',
      { input: { threads: [{ thread_id: done.id, from: 'inbox' }, { thread_id: 'gone', from: 'inbox' }], to: 'done' } },
    );

    expect(result.failed.map((failure) => [failure.code, failure.found])).toEqual([['state_changed', 'done'], ['not_found', null]]);
    expect(JSON.parse(result.failed[0]!.error)).toEqual({
      key: 'backend.errors.workflowStateChanged', params: { expected: 'inbox', found: 'done' },
    });
    expect(result.failed[1]!.error).toBe('backend.errors.threadNotFound');
  });

  it('ends the Undo of a folder move once the thread changed its workflow state', async () => {
    const { sendCommand } = await import('./mock');
    const inbox = await sendCommand<BackendThreadPage>('list_threads', { input: {
      mailbox_kind: 'section', mailbox_value: 'inbox', limit: 1000,
    } });
    const moved = inbox.threads[0]!;
    const receipt = await sendCommand<BackendTrashReceipt>('move_threads_to_folder', { input: {
      thread_ids: [moved.id], target_folder_id: 'acc-work:Projects',
    } });

    await sendCommand('transition_threads', { input: {
      threads: [{ thread_id: moved.id, from: moved.workflow_state }], to: 'done',
    } });

    await expect(sendCommand('undo_trash', { receiptId: receipt.undo_token })).rejects.toThrow('mailUndoUnavailable');
  });
});
