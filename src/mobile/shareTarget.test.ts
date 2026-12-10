// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi, onTestFinished } from 'vitest';
import { setPersistenceStorageProvider } from '@/persistence';
import { createPinia, setActivePinia } from 'pinia';
import { watch } from 'vue';
import type { BackendSharedContent } from '@/services/backend';
import { useComposerStore, type ComposerReplaceOutcome, type ComposerRequest } from '@/stores/composer';
import { nativeReceipts } from '@/mobile/nativeReceipts';

const backend = vi.hoisted(() => ({ backendTakePendingShare: vi.fn(), backendAckPendingShare: vi.fn(), backendFocusDraftEditor: vi.fn(), backendCommandsAvailable: vi.fn(() => false) }));
const events = vi.hoisted(() => ({
  handler: null as null | (() => void),
  resumed: null as null | (() => void),
  unlisten: vi.fn(),
}));
vi.mock('@/services/backend', () => backend);
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, handler: () => void) => {
    if (name === 'mobile:share-ready') events.handler = handler;
    if (name === 'mobile:resumed') events.resumed = handler;
    return events.unlisten;
  }),
}));
vi.mock('@/i18n/runtime', () => ({
  currentLocale: () => 'en',
  t: (key: string, params?: Record<string, unknown>) => `${key}:${JSON.stringify(params ?? {})}`,
}));

import { installShareTarget, rejectedShareMessage, shareToComposerRequest } from './shareTarget';

/** Window and document listeners outlive a test unless they are taken down. */
const disposers: Array<() => void> = [];
const adoptDisposer = (dispose: () => void) => void disposers.push(dispose);
const disposeAll = () => {
  for (const dispose of disposers.splice(0)) dispose();
};
afterEach(disposeAll);

let tokens = 0;
const share = (overrides: Partial<BackendSharedContent> = {}): BackendSharedContent => ({
  token: `token-${++tokens}`,
  subject: null,
  text: null,
  to: [],
  cc: [],
  bcc: [],
  attachments: [],
  rejected: [],
  omittedFiles: 0,
  droppedShares: 0,
  queued: [],
  ...overrides,
});

const file = { filename: 'a.pdf', mime_type: 'application/pdf', content_base64: 'QQ==', content_id: null, inline: false };

function setup(guard?: (next: ComposerRequest) => Promise<ComposerReplaceOutcome>, { stores = true } = {}) {
  const composer = useComposerStore();
  // Stands in for the mounted composer writing its recovery copy.
  if (stores) watch(() => composer.instance, () => composer.markStored(composer.request?.sourceId), { flush: 'sync' });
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
    adoptDisposer,
  });
  return { composer, opened, warn, install };
}

describe('share to composer draft', () => {
  it('turns a shared link and title into body, anchor and subject', () => {
    const request = shareToComposerRequest(share({ subject: 'Page', text: 'https://example.org/a?x=1&y=2\r\n' }));
    expect(request).toMatchObject({ mode: 'new', subject: 'Page', body: 'https://example.org/a?x=1&y=2', unsavedContent: true });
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
    expect(request.unsavedContent).toBe(true);
  });

  it('names the composer limits in rejection messages', () => {
    expect(rejectedShareMessage({ name: 'big.zip', reason: 'tooLarge', usedBytes: 0 })).toContain('mail.attachment.tooLarge');
    expect(rejectedShareMessage({ name: 'b', reason: 'totalExceeded', usedBytes: 19_000_000 })).toContain('mail.attachment.totalExceeded');
    expect(rejectedShareMessage({ name: 'c', reason: 'readFailed', usedBytes: 0 })).toContain('mail.attachment.readFailed');
  });
});

/** The native queue: peek returns the head not skipped, ack removes it, nothing else does. */
function nativeQueue(...shares: BackendSharedContent[]) {
  const queue = [...shares];
  backend.backendTakePendingShare.mockImplementation(async (skip: string[] = []) => {
    const next = queue.find((entry) => !skip.includes(entry.token));
    return next ? { ...next, queued: queue.map((entry) => entry.token) } : null;
  });
  backend.backendAckPendingShare.mockImplementation(async (token: string) => {
    const index = queue.findIndex((entry) => entry.token === token);
    if (index >= 0) queue.splice(index, 1);
  });
  return queue;
}

describe('installShareTarget', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    localStorage.clear();
    events.handler = null;
  });

  it('opens the share that was waiting at cold start, then acknowledges it', async () => {
    const queue = nativeQueue(share({ text: 'hi' }));
    const { opened, install } = setup();
    await install();
    expect(opened).toHaveLength(1);
    expect(opened[0]).toMatchObject({ body: 'hi' });
    expect(backend.backendAckPendingShare).toHaveBeenCalledOnce();
    expect(queue).toHaveLength(0);
  });

  it.each([
    ['the resumed event', () => events.resumed!()],
    ['window focus', () => window.dispatchEvent(new Event('focus'))],
    ['the page becoming visible', () => document.dispatchEvent(new Event('visibilitychange'))],
  ])('looks again on %s', async (_name, trigger) => {
    const queue = nativeQueue();
    const { opened, install } = setup();
    await install();
    queue.push(share({ text: 'from the extension' }));
    trigger();
    await vi.waitFor(() => expect(opened).toHaveLength(1));
    await vi.waitFor(() => expect(queue).toHaveLength(0));
  });

  it('ignores a hidden page, and every trigger once disposed', async () => {
    nativeQueue();
    const { install } = setup();
    await install();
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
    document.dispatchEvent(new Event('visibilitychange'));
    expect(backend.backendTakePendingShare).toHaveBeenCalledTimes(1);

    visibility.mockReturnValue('visible');
    disposeAll();
    document.dispatchEvent(new Event('visibilitychange'));
    window.dispatchEvent(new Event('focus'));
    expect(backend.backendTakePendingShare).toHaveBeenCalledTimes(1);
    visibility.mockRestore();
  });

  it('does not ask about a held share again on resume or focus', async () => {
    const queue = nativeQueue(share({ text: 'shared', omittedFiles: 1 }));
    const guard = vi.fn<(next: ComposerRequest) => Promise<ComposerReplaceOutcome>>().mockResolvedValue('interrupted');
    const { composer, warn, install } = setup(guard);
    await composer.open({ mode: 'new', body: 'existing draft' });
    await install();

    events.resumed!();
    window.dispatchEvent(new Event('focus'));
    await vi.waitFor(() => expect(backend.backendTakePendingShare.mock.calls.length).toBeGreaterThan(1));
    expect(guard).toHaveBeenCalledTimes(1);
    expect(warn).toHaveBeenCalledTimes(1);
    expect(queue).toHaveLength(1);

    events.handler!();
    await vi.waitFor(() => expect(guard).toHaveBeenCalledTimes(2));
  });

  it.each([
    ['resume', () => events.resumed!()],
    ['focus', () => window.dispatchEvent(new Event('focus'))],
  ])('asks about a held share again on %s once another is queued, only once', async (_name, trigger) => {
    const queue = nativeQueue(share({ text: 'a' }));
    const guard = vi.fn<(next: ComposerRequest) => Promise<ComposerReplaceOutcome>>().mockResolvedValue('unsaved');
    const { composer, opened, install } = setup(guard);
    await composer.open({ mode: 'new', body: 'existing draft' });
    await install();

    // No share-ready: iOS has no way to send it.
    queue.push(share({ text: 'b' }));
    trigger();
    await vi.waitFor(() => expect(guard).toHaveBeenCalledTimes(2));
    const peeks = backend.backendTakePendingShare.mock.calls.length;
    trigger();
    await vi.waitFor(() => expect(backend.backendTakePendingShare.mock.calls.length).toBeGreaterThan(peeks));
    expect(guard).toHaveBeenCalledTimes(2);

    guard.mockResolvedValue('replaced');
    queue.push(share({ text: 'c' }));
    trigger();
    await vi.waitFor(() => expect(opened.map((request) => request.body)).toContain('a'));
    expect(queue.map((entry) => entry.text)).not.toContain('a');
  });

  it('retries a failed acknowledgement on focus after a held share was placed', async () => {
    const queue = nativeQueue(share({ text: 'shared' }));
    const guard = vi.fn<(next: ComposerRequest) => Promise<ComposerReplaceOutcome>>()
      .mockResolvedValueOnce('interrupted')
      .mockResolvedValue('replaced');
    const { composer, opened, install } = setup(guard);
    backend.backendAckPendingShare.mockRejectedValueOnce(new Error('ipc down'));
    vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    await composer.open({ mode: 'new', body: 'existing draft' });
    await install();

    events.handler!();
    await vi.waitFor(() => expect(backend.backendAckPendingShare).toHaveBeenCalledTimes(1));
    expect(queue).toHaveLength(1);

    window.dispatchEvent(new Event('focus'));
    await vi.waitFor(() => expect(queue).toHaveLength(0));
    expect(backend.backendAckPendingShare).toHaveBeenCalledTimes(2);
    expect(opened).toHaveLength(1);
  });

  it('opens a share that arrives while running, and each queued one in turn', async () => {
    const queue = nativeQueue();
    const { composer, opened, install } = setup();
    await install();
    expect(opened).toHaveLength(0);

    queue.push(share({ text: 'one' }), share({ text: 'two' }));
    events.handler!();
    await vi.waitFor(() => expect(opened).toHaveLength(1));
    // The second share meets the first one's composer and waits for its close.
    composer.close();
    await vi.waitFor(() => expect(opened).toHaveLength(2));
    expect(opened.map((request) => request.body)).toEqual(['one', 'two']);
    expect(queue).toHaveLength(0);
  });

  it('holds the composer back until startup has loaded the stores', async () => {
    nativeQueue(share({ text: 'hi' }));
    const { composer } = setup();
    const queued: Array<() => Promise<void>> = [];
    const installed = installShareTarget({ composer, afterStartup: (task) => void queued.push(task), warn: vi.fn(), adoptDisposer });
    await vi.waitFor(() => expect(queued).toHaveLength(1));
    expect(composer.isOpen).toBe(false);
    await queued[0]!();
    await installed;
    expect(composer.isOpen).toBe(true);
  });

  it('acknowledges nothing while the replacement fails, and opens the same share once afterwards', async () => {
    const queue = nativeQueue(share({ text: 'shared' }));
    const guard = vi.fn<(next: ComposerRequest) => Promise<ComposerReplaceOutcome>>()
      .mockResolvedValueOnce('unsaved')
      .mockResolvedValue('replaced');
    const { composer, opened, install } = setup(guard);
    await composer.open({ mode: 'new', body: 'existing draft' });

    await install();
    expect(guard).toHaveBeenCalledTimes(1);
    expect(opened).toHaveLength(0);
    expect(backend.backendAckPendingShare).not.toHaveBeenCalled();
    expect(queue).toHaveLength(1);

    events.handler!();
    await vi.waitFor(() => expect(opened).toHaveLength(1));
    expect(opened[0]).toMatchObject({ body: 'shared' });
    expect(queue).toHaveLength(0);
    events.handler!();
    await vi.waitFor(() => expect(backend.backendTakePendingShare.mock.calls.length).toBeGreaterThan(2));
    expect(opened).toHaveLength(1);
  });

  it('retries only the acknowledgement when it failed and the same share comes back', async () => {
    const queue = nativeQueue(share({ text: 'shared' }));
    const { opened, install } = setup();
    backend.backendAckPendingShare.mockRejectedValueOnce(new Error('ipc down'));
    vi.spyOn(console, 'warn').mockImplementation(() => undefined);

    await install();
    expect(opened).toHaveLength(1);
    expect(queue).toHaveLength(1);

    events.handler!();
    await vi.waitFor(() => expect(queue).toHaveLength(0));
    expect(opened).toHaveLength(1);
    expect(backend.backendAckPendingShare).toHaveBeenCalledTimes(2);
  });

  it('leaves later shares in the native queue while blocked, holding nothing itself', async () => {
    const queue = nativeQueue(share({ text: 'a' }), share({ attachments: [file] }), share({ text: 'c' }));
    const guard = vi.fn<(next: ComposerRequest) => Promise<ComposerReplaceOutcome>>().mockResolvedValue('interrupted');
    const { composer, opened, install } = setup(guard);
    await composer.open({ mode: 'new', body: 'existing draft' });

    await install();
    expect(opened).toHaveLength(0);
    expect(queue).toHaveLength(3);
    // Only the head was looked at.
    expect(backend.backendTakePendingShare).toHaveBeenCalledTimes(1);

    guard.mockResolvedValue('replaced');
    composer.close();
    await vi.waitFor(() => expect(opened).toHaveLength(3));
    expect(opened.map((request) => request.body)).toEqual(['a', '', 'c']);
    expect(queue).toHaveLength(0);
  });

  it('retries a blocked share when the composer closes', async () => {
    nativeQueue(share({ attachments: [file] }));
    const guard = vi.fn<(next: ComposerRequest) => Promise<ComposerReplaceOutcome>>().mockResolvedValue('interrupted');
    const { composer, opened, install } = setup(guard);
    await composer.open({ mode: 'new', body: 'existing draft' });
    await install();
    expect(opened).toHaveLength(0);

    composer.close();
    await vi.waitFor(() => expect(opened).toHaveLength(1));
    expect(opened[0]?.attachments).toEqual([file]);
  });

  it('acknowledges a share the user chose not to replace their draft for', async () => {
    const queue = nativeQueue(share({ text: 'shared' }));
    const guard = vi.fn<(next: ComposerRequest) => Promise<ComposerReplaceOutcome>>().mockResolvedValue('kept');
    const { composer, opened, install } = setup(guard);
    await composer.open({ mode: 'new', body: 'existing draft' });
    await install();
    expect(opened).toHaveLength(0);
    expect(queue).toHaveLength(0);
    expect(guard).toHaveBeenCalledTimes(1);
  });

  it.each([
    ['CC', { cc: ['cc@example.org'] }],
    ['BCC', { bcc: ['bcc@example.org'] }],
    ['subject', { subject: 'Only this' }],
    ['attachments', { attachments: [file] }],
  ])('opens a share that carries only %s before acknowledging it', async (_name, content) => {
    const queue = nativeQueue(share(content));
    const { opened, install } = setup();
    await install();
    expect(opened).toHaveLength(1);
    expect(opened[0]).toMatchObject(content);
    expect(queue).toHaveLength(0);
  });

  it('acknowledges once, and only after the composer has stored the share', async () => {
    const queue = nativeQueue(share({ text: 'only copy' }));
    const { composer, opened, install } = setup(undefined, { stores: false });
    const installed = install();
    await vi.waitFor(() => expect(opened).toHaveLength(1));
    events.handler!();
    events.resumed!();
    await new Promise((resolve) => setTimeout(resolve));
    expect(backend.backendAckPendingShare).not.toHaveBeenCalled();
    expect(queue).toHaveLength(1);

    composer.markStored(composer.request!.sourceId);
    await installed;
    await vi.waitFor(() => expect(queue).toHaveLength(0));
    expect(backend.backendAckPendingShare).toHaveBeenCalledOnce();
    expect(composer.instance).toBe(1);
  });

  it('delivers a share again after a restart that never stored it', async () => {
    const queue = nativeQueue(share({ text: 'only copy' }));
    const before = setup(undefined, { stores: false });
    void before.install();
    await vi.waitFor(() => expect(before.opened).toHaveLength(1));
    disposeAll();
    expect(queue).toHaveLength(1);

    setActivePinia(createPinia());
    const after = setup();
    await after.install();
    await vi.waitFor(() => expect(queue).toHaveLength(0));
    expect(after.composer.request?.body).toBe('only copy');
    expect(after.composer.instance).toBe(1);
  });

  it.each([
    ['stored by the composer', {}, undefined],
    ['declined for the open draft', {}, 'kept' as const],
    ['with nothing to open', { text: null, omittedFiles: 1 }, undefined],
  ])('only retries the ack after a restart for a share %s', async (_name, content, answer) => {
    const queue = nativeQueue(share({ text: 'only copy', ...content }));
    backend.backendAckPendingShare.mockRejectedValueOnce(new Error('ipc down'));
    vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    const guard = answer ? vi.fn(async () => answer) : undefined;
    const before = setup(guard);
    if (answer) await before.composer.open({ mode: 'new', body: 'existing draft' });
    await before.install();
    expect(queue).toHaveLength(1);
    disposeAll();

    setActivePinia(createPinia());
    const after = setup();
    await after.install();
    expect(after.composer.isOpen).toBe(false);
    expect(after.warn).not.toHaveBeenCalled();
    expect(backend.backendAckPendingShare).toHaveBeenCalledTimes(2);
    expect(queue).toHaveLength(0);
  });

  it('writes a refused receipt again when the ACK fails, so a restart only acknowledges', async () => {
    let refusals = 1;
    onTestFinished(setPersistenceStorageProvider(() => ({
      getItem: (key) => localStorage.getItem(key),
      removeItem: (key) => localStorage.removeItem(key),
      setItem: (key, value) => {
        if (key.includes('nativeSources') && refusals-- > 0) throw new Error('quota exceeded');
        localStorage.setItem(key, value);
      },
    })));
    vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    const queue = nativeQueue(share({ text: 'only copy' }));
    backend.backendAckPendingShare.mockRejectedValueOnce(new Error('ipc down'));
    await setup().install();
    expect(refusals).toBeLessThanOrEqual(0);
    expect(queue).toHaveLength(1);
    disposeAll();

    setActivePinia(createPinia());
    const after = setup();
    await after.install();
    expect(after.composer.isOpen).toBe(false);
    expect(queue).toHaveLength(0);
  });

  it('does not ask to replace the composer with the share it already shows', async () => {
    nativeQueue(share({ text: 'only copy' }));
    const guard = vi.fn<(next: ComposerRequest) => Promise<ComposerReplaceOutcome>>().mockResolvedValue('kept');
    const { composer, install } = setup(undefined, { stores: false });
    void install();
    await vi.waitFor(() => expect(composer.isOpen).toBe(true));
    composer.setReplaceGuard(guard);
    // A second bootstrap peeks the share the first one is still waiting on.
    const again = install();
    await new Promise((resolve) => setTimeout(resolve));
    const token = composer.request!.sourceId!;
    composer.markStored(token);
    await again;
    expect(guard).not.toHaveBeenCalled();
    expect(composer.instance).toBe(1);
    await new Promise((resolve) => setTimeout(resolve));
    expect(backend.backendAckPendingShare).toHaveBeenCalledExactlyOnceWith(token);
    // Native dropped it, so there is nothing left to remember.
    expect(nativeReceipts(composer).isStored(token)).toBe(false);
  });

  it('leaves the acknowledgement of a disposed bootstrap to one operation', async () => {
    const queue = nativeQueue(share({ text: 'only copy' }));
    const { composer, install } = setup(undefined, { stores: false });
    await install();
    disposeAll();
    // The next bootstrap neither offers it again nor starts a second wait.
    await install();
    expect(composer.instance).toBe(1);
    composer.markStored(composer.request!.sourceId);
    await vi.waitFor(() => expect(queue).toHaveLength(0));
    expect(backend.backendAckPendingShare).toHaveBeenCalledOnce();
  });

  it('serves later shares while one still waits to be stored', async () => {
    const queue = nativeQueue(share({ text: 'never stored' }), share({ text: 'declined' }));
    const guard = vi.fn<(next: ComposerRequest) => Promise<ComposerReplaceOutcome>>().mockResolvedValue('kept');
    const { install } = setup(guard, { stores: false });
    await install();
    await vi.waitFor(() => expect(queue.map((entry) => entry.text)).toEqual(['never stored']));
    expect(guard).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ body: 'declined' }));

    queue.push(share({ text: 'declined too' }));
    events.handler!();
    await vi.waitFor(() => expect(guard).toHaveBeenCalledTimes(2));
    await vi.waitFor(() => expect(queue.map((entry) => entry.text)).toEqual(['never stored']));
  });

  it('warns about rejected files, omissions and dropped shares, and acknowledges a share that carried nothing else', async () => {
    const queue = nativeQueue(share({
      rejected: [{ name: 'big.zip', reason: 'tooLarge', usedBytes: 0 }],
      omittedFiles: 3,
      droppedShares: 2,
    }));
    const { composer, opened, warn, install } = setup();
    await install();
    expect(warn.mock.calls.map(([message]) => String(message).split(':')[0])).toEqual([
      'mail.attachment.tooLarge',
      'mail.attachment.shareOmitted',
      'mail.attachment.shareDropped',
    ]);
    expect(opened).toHaveLength(0);
    expect(composer.isOpen).toBe(false);
    expect(queue).toHaveLength(0);
  });
});
