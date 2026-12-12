import { expect, it } from 'vitest';
import { sendCommand } from './mock';
import type { ThreadReadResult } from './generated/core/mail_actions/ThreadReadResult';

const threadId = 'th-1';
const flags = async () => (await sendCommand<{ is_read: boolean }[]>('list_messages_preview', { threadId }))
  .map((row) => row.is_read);
const mark = (is_read: boolean) => sendCommand<ThreadReadResult[]>('set_threads_read', {
  input: { thread_ids: [threadId], is_read },
});

it('undoes only changed messages and cannot reuse a superseded receipt', async () => {
  const before = await flags();
  expect(before).toContain(false);
  expect(before).toContain(true);
  const first = await mark(true);
  await sendCommand('undo_threads_read', { receipts: [first[0]!.undo] });
  expect(await flags()).toEqual(before);
  const second = await mark(true);
  await mark(false);
  await mark(true);
  await sendCommand('undo_threads_read', { receipts: [second[0]!.undo] });
  expect((await flags()).every(Boolean)).toBe(true);
});

it('rechecks pins before sweeping and restores unread mail with the archive receipt', async () => {
  const id = 'th-6';
  const selection = {
    input: { account_id: 'acc-work', sender_email: 'billing-noreply@cloud.google.com', keep_latest: false },
    threadIds: [id, 'th-1'],
  };
  expect(await sendCommand('trash_sender_sweep_batch', selection))
    .toMatchObject({ undo_token: null, undo_thread_ids: [], permanently_deleted: [] });
  await sendCommand('set_threads_starred', { input: { thread_ids: [id], starred: false } });
  const result = await sendCommand<{ applied: string[]; read: ThreadReadResult[] }>('archive_sender_sweep_batch', selection);
  expect(result.applied).toEqual([id]);
  expect(result.read[0]).toMatchObject({ thread_id: id, unread_count: 0, undo: { is_read: true } });
  const undone = await sendCommand('transition_threads', {
    input: { threads: [{ thread_id: id, from: 'done' }], to: 'inbox', snooze_until: null },
    readUndo: [result.read[0]!.undo],
  });
  expect(undone).toMatchObject({ applied: [id], read: [{ thread_id: id, unread_count: 1, undo: null }] });
});

it('supersedes an older read receipt when the same flag is requested again', async () => {
  await mark(false);
  const first = await mark(true);
  expect(first[0]!.undo).not.toBeNull();
  const repeated = await mark(true);
  expect(repeated[0]!.undo).toBeNull();
  await sendCommand('undo_threads_read', { receipts: [first[0]!.undo] });
  expect((await flags()).every(Boolean)).toBe(true);
});
