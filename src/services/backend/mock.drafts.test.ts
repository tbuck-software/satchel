// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendDraft } from '@/types/composer';

function draftInput(overrides: Record<string, unknown> = {}) {
  return {
    id: null, account_id: 'acc-work', thread_id: null, to: ['anna@example.net'], cc: [], bcc: [],
    subject: 'Offer', body: 'First line\nSecond line', body_html: null, from_address: null, from_name: null,
    reply_to: null, scheduled_for: null, attachments: [], signature_id: null, signature_variant: null,
    signature_override_text: null, signature_override_html: null, send_options: null, expected_revision: null,
    ...overrides,
  };
}

describe('mock drafts', () => {
  beforeEach(() => { vi.resetModules(); window.history.replaceState({}, '', '/'); });

  // As the core files a new mail's draft in a thread of its own on save.
  it('lists a new mail\'s draft under Drafts from its first save until it is discarded', async () => {
    const { sendCommand } = await import('./mock');
    const listedDrafts = async () => (await sendCommand<{ threads: Array<{ id: string }> }>('list_threads', {
      input: { mailbox_kind: 'section', mailbox_value: 'drafts', limit: 1000 },
    })).threads.map((thread) => thread.id);
    const before = await listedDrafts();

    const saved = await sendCommand<BackendDraft>('save_draft', { input: draftInput() });
    expect(saved.thread_id).toBeTruthy();
    expect(await listedDrafts()).toEqual([saved.thread_id, ...before]);

    const again = await sendCommand<BackendDraft>('save_draft', {
      input: draftInput({ id: saved.id, subject: 'Offer, revised', expected_revision: saved.revision }),
    });
    expect(again.thread_id).toBe(saved.thread_id);
    expect(await listedDrafts()).toEqual([saved.thread_id, ...before]);

    await sendCommand('delete_draft', { id: saved.id });
    expect(await listedDrafts()).toEqual(before);
  });
});
