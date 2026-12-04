import { expect, it, vi } from 'vitest';
import { backendLoadDraft, backendSaveDraft, backendSendMessage } from './composer';

vi.mock('./transport', () => import('./mock'));

it('passes the optional Undo flag across the real wire contract without canceling a scheduled send', async () => {
  const accountId = 'acc-1';
  const to = ['test@example.com'];
  const draft = await backendSaveDraft({ accountId, to, subject: 'Scheduled', body: 'Keep my send' });
  const result = await backendSendMessage({
    accountId,
    to,
    subject: draft.subject,
    body: draft.body,
    draftId: draft.id,
    expectedRevision: draft.revision,
    scheduledFor: '2099-12-01T10:00:00Z',
  });
  expect(result.status).toBe('scheduled');
  await expect(backendLoadDraft(draft.id, true)).resolves.toBeNull();
  // The actual editor can still cancel the scheduled job. The read-only
  // snapshot must not have consumed it or changed the DTO shape.
  await expect(backendLoadDraft(draft.id)).resolves.toMatchObject({
    id: draft.id,
    body: 'Keep my send',
    send_cancelled: true,
  });
});
