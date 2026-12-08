import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendSharedContent } from '@/services/backend';
import type { ComposerRequest } from '@/stores/composer';

const backend = vi.hoisted(() => ({ backendTakePendingShare: vi.fn() }));
const events = vi.hoisted(() => ({ handler: null as null | (() => void), unlisten: vi.fn() }));
vi.mock('@/services/backend', () => backend);
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (_name: string, handler: () => void) => {
    events.handler = handler;
    return events.unlisten;
  }),
}));
vi.mock('@/i18n/runtime', () => ({
  currentLocale: () => 'en',
  t: (key: string, params?: Record<string, unknown>) => `${key}:${JSON.stringify(params ?? {})}`,
}));

import { installShareTarget, rejectedShareMessage, shareToComposerRequest } from './shareTarget';

const share = (overrides: Partial<BackendSharedContent> = {}): BackendSharedContent => ({
  subject: null,
  text: null,
  to: [],
  cc: [],
  bcc: [],
  attachments: [],
  rejected: [],
  ...overrides,
});

/** Dependencies that run the startup task at once. */
const after = (open: (request: ComposerRequest) => Promise<unknown>) => ({
  open,
  afterStartup: (task: () => Promise<void>) => void task(),
});

const file = { filename: 'a.pdf', mime_type: 'application/pdf', content_base64: 'QQ==', content_id: null, inline: false };

describe('share to composer draft', () => {
  it('turns a shared link and title into body and subject', () => {
    const request = shareToComposerRequest(share({ subject: 'Page', text: 'https://example.org/a\r\n' }));
    expect(request).toMatchObject({ mode: 'new', subject: 'Page', body: 'https://example.org/a', unsavedBody: true });
    expect(request.attachments).toEqual([]);
  });

  it('keeps files as attachments and guards them as unsaved content', () => {
    const request = shareToComposerRequest(share({ attachments: [file], to: ['a@example.org'] }));
    expect(request.attachments).toEqual([file]);
    expect(request.to).toEqual(['a@example.org']);
    expect(request.unsavedBody).toBe(true);
  });

  it('names the composer limits in rejection messages', () => {
    expect(rejectedShareMessage({ name: 'big.zip', reason: 'tooLarge', usedBytes: 0 })).toContain('mail.attachment.tooLarge');
    expect(rejectedShareMessage({ name: 'b', reason: 'totalExceeded', usedBytes: 19_000_000 })).toContain('mail.attachment.totalExceeded');
    expect(rejectedShareMessage({ name: 'c', reason: 'readFailed', usedBytes: 0 })).toContain('mail.attachment.readFailed');
  });
});

describe('installShareTarget', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    events.handler = null;
  });

  it('opens the share that was waiting at cold start', async () => {
    backend.backendTakePendingShare.mockResolvedValueOnce(share({ text: 'hi' })).mockResolvedValue(null);
    const openComposer = vi.fn(async (_request: ComposerRequest) => undefined);
    await installShareTarget({ ...after(openComposer), warn: vi.fn(), adoptDisposer: vi.fn() });
    expect(openComposer).toHaveBeenCalledOnce();
    expect(openComposer).toHaveBeenCalledWith(expect.objectContaining({ body: 'hi' }));
  });

  it('opens a share that arrives while running, and each queued one in turn', async () => {
    backend.backendTakePendingShare.mockResolvedValue(null);
    const openComposer = vi.fn(async (_request: ComposerRequest) => undefined);
    const adoptDisposer = vi.fn();
    await installShareTarget({ ...after(openComposer), warn: vi.fn(), adoptDisposer });
    expect(adoptDisposer).toHaveBeenCalledWith(events.unlisten);
    expect(openComposer).not.toHaveBeenCalled();

    backend.backendTakePendingShare
      .mockResolvedValueOnce(share({ text: 'one' }))
      .mockResolvedValueOnce(share({ text: 'two' }))
      .mockResolvedValue(null);
    events.handler!();
    await vi.waitFor(() => expect(openComposer).toHaveBeenCalledTimes(2));
    expect(openComposer.mock.calls.map(([request]) => request.body)).toEqual(['one', 'two']);
  });

  it('holds the composer back until startup has loaded the stores', async () => {
    backend.backendTakePendingShare.mockResolvedValueOnce(share({ text: 'hi' })).mockResolvedValue(null);
    const open = vi.fn(async (_request: ComposerRequest) => undefined);
    const queued: Array<() => Promise<void>> = [];
    const installed = installShareTarget({ open, afterStartup: (task) => void queued.push(task), warn: vi.fn(), adoptDisposer: vi.fn() });
    await vi.waitFor(() => expect(queued).toHaveLength(1));
    expect(open).not.toHaveBeenCalled();
    await queued[0]!();
    await installed;
    expect(open).toHaveBeenCalledOnce();
  });

  it('warns about rejected files and skips a share that carried nothing else', async () => {
    backend.backendTakePendingShare
      .mockResolvedValueOnce(share({ rejected: [{ name: 'big.zip', reason: 'tooLarge', usedBytes: 0 }] }))
      .mockResolvedValue(null);
    const openComposer = vi.fn(async (_request: ComposerRequest) => undefined);
    const warn = vi.fn();
    await installShareTarget({ ...after(openComposer), warn, adoptDisposer: vi.fn() });
    expect(warn).toHaveBeenCalledOnce();
    expect(openComposer).not.toHaveBeenCalled();
  });
});
