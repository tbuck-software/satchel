import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import type { BackendSharedContent } from '@/services/backend';
import { useComposerStore, type ComposerReplaceOutcome, type ComposerRequest } from '@/stores/composer';

const backend = vi.hoisted(() => ({ backendTakePendingShare: vi.fn(), backendFocusDraftEditor: vi.fn(), backendCommandsAvailable: vi.fn(() => false) }));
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
  omittedFiles: 0,
  droppedShares: 0,
  ...overrides,
});

const file = { filename: 'a.pdf', mime_type: 'application/pdf', content_base64: 'QQ==', content_id: null, inline: false };

function setup(guard?: (next: ComposerRequest) => Promise<ComposerReplaceOutcome>) {
  const composer = useComposerStore();
  const opened: ComposerRequest[] = [];
  const open = composer.openWithOutcome;
  composer.openWithOutcome = async (request) => {
    const outcome = await open(request);
    if (outcome === 'opened' && request) opened.push(request);
    return outcome;
  };
  if (guard) composer.setReplaceGuard(guard);
  const warn = vi.fn();
  const install = () => installShareTarget({
    composer,
    afterStartup: (task) => void task(),
    warn,
    adoptDisposer: vi.fn(),
  });
  return { composer, opened, warn, install };
}

describe('share to composer draft', () => {
  it('turns a shared link and title into body, anchor and subject', () => {
    const request = shareToComposerRequest(share({ subject: 'Page', text: 'https://example.org/a?x=1&y=2\r\n' }));
    expect(request).toMatchObject({ mode: 'new', subject: 'Page', body: 'https://example.org/a?x=1&y=2', unsavedBody: true });
    expect(request.bodyHtml).toBe('<p><a href="https://example.org/a?x=1&#38;y=2">https://example.org/a?x=1&#38;y=2</a></p>');
  });

  it('never lets a hostile URL break out of the anchor, and links only http(s)', () => {
    const hostile = shareToComposerRequest(share({ text: 'https://example.org/"onmouseover="alert(1)<script>' }));
    expect(hostile.bodyHtml).not.toMatch(/<script|"onmouseover/);
    expect(hostile.bodyHtml?.match(/href="[^"]*"/)).not.toBeNull();
    for (const text of ['javascript:alert(1)', 'see https://example.org', 'mailto:a@example.org', 'plain text']) {
      expect(shareToComposerRequest(share({ text })).bodyHtml).toBeNull();
    }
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
    setActivePinia(createPinia());
    vi.clearAllMocks();
    events.handler = null;
  });

  it('opens the share that was waiting at cold start', async () => {
    backend.backendTakePendingShare.mockResolvedValueOnce(share({ text: 'hi' })).mockResolvedValue(null);
    const { opened, install } = setup();
    await install();
    expect(opened).toHaveLength(1);
    expect(opened[0]).toMatchObject({ body: 'hi' });
  });

  it('opens a share that arrives while running, and each queued one in turn', async () => {
    backend.backendTakePendingShare.mockResolvedValue(null);
    const { composer, opened, install } = setup();
    await install();
    expect(opened).toHaveLength(0);

    backend.backendTakePendingShare
      .mockResolvedValueOnce(share({ text: 'one' }))
      .mockResolvedValueOnce(share({ text: 'two' }))
      .mockResolvedValue(null);
    events.handler!();
    await vi.waitFor(() => expect(opened).toHaveLength(1));
    // The second share meets the first one's composer and waits for its close.
    composer.close();
    await vi.waitFor(() => expect(opened).toHaveLength(2));
    expect(opened.map((request) => request.body)).toEqual(['one', 'two']);
  });

  it('holds the composer back until startup has loaded the stores', async () => {
    backend.backendTakePendingShare.mockResolvedValueOnce(share({ text: 'hi' })).mockResolvedValue(null);
    const { composer } = setup();
    const queued: Array<() => Promise<void>> = [];
    const installed = installShareTarget({ composer, afterStartup: (task) => void queued.push(task), warn: vi.fn(), adoptDisposer: vi.fn() });
    await vi.waitFor(() => expect(queued).toHaveLength(1));
    expect(composer.isOpen).toBe(false);
    await queued[0]!();
    await installed;
    expect(composer.isOpen).toBe(true);
  });

  it('keeps a share whose replacement failed, and opens it exactly once on the next trigger', async () => {
    backend.backendTakePendingShare.mockResolvedValueOnce(share({ text: 'shared' })).mockResolvedValue(null);
    const guard = vi.fn<(next: ComposerRequest) => Promise<ComposerReplaceOutcome>>()
      .mockResolvedValueOnce('unsaved')
      .mockResolvedValue('replaced');
    const { composer, opened, install } = setup(guard);
    await composer.open({ mode: 'new', body: 'existing draft' });

    await install();
    expect(guard).toHaveBeenCalledTimes(1);
    expect(opened).toHaveLength(0);
    expect(composer.request?.body).toBe('existing draft');

    // Nothing is pending in the backend any more; the held payload is retried.
    events.handler!();
    await vi.waitFor(() => expect(opened).toHaveLength(1));
    expect(opened[0]).toMatchObject({ body: 'shared' });
    events.handler!();
    await vi.waitFor(() => expect(backend.backendTakePendingShare.mock.calls.length).toBeGreaterThan(2));
    expect(opened).toHaveLength(1);
  });

  it('retries a held share when the composer closes', async () => {
    backend.backendTakePendingShare.mockResolvedValueOnce(share({ attachments: [file] })).mockResolvedValue(null);
    const guard = vi.fn<(next: ComposerRequest) => Promise<ComposerReplaceOutcome>>().mockResolvedValue('interrupted');
    const { composer, opened, install } = setup(guard);
    await composer.open({ mode: 'new', body: 'existing draft' });
    await install();
    expect(opened).toHaveLength(0);

    composer.close();
    await vi.waitFor(() => expect(opened).toHaveLength(1));
    expect(opened[0]?.attachments).toEqual([file]);
  });

  it('drops a share the user chose not to replace their draft for', async () => {
    backend.backendTakePendingShare.mockResolvedValueOnce(share({ text: 'shared' })).mockResolvedValue(null);
    const guard = vi.fn<(next: ComposerRequest) => Promise<ComposerReplaceOutcome>>().mockResolvedValue('kept');
    const { composer, opened, install } = setup(guard);
    await composer.open({ mode: 'new', body: 'existing draft' });
    await install();
    composer.close();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(opened).toHaveLength(0);
    expect(guard).toHaveBeenCalledTimes(1);
  });

  it('warns about rejected files, omissions and dropped shares, and skips a share that carried nothing else', async () => {
    backend.backendTakePendingShare
      .mockResolvedValueOnce(share({
        rejected: [{ name: 'big.zip', reason: 'tooLarge', usedBytes: 0 }],
        omittedFiles: 3,
        droppedShares: 2,
      }))
      .mockResolvedValue(null);
    const { composer, opened, warn, install } = setup();
    await install();
    expect(warn.mock.calls.map(([message]) => String(message).split(':')[0])).toEqual([
      'mail.attachment.tooLarge',
      'mail.attachment.shareOmitted',
      'mail.attachment.shareDropped',
    ]);
    expect(opened).toHaveLength(0);
    expect(composer.isOpen).toBe(false);
  });
});
