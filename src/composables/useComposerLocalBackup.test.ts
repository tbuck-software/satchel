// @vitest-environment jsdom
import { defineComponent, h, nextTick, ref } from 'vue';
import { mount } from '@vue/test-utils';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { composerBackupPersistence, MAX_BACKUP_HTML_CHARS, type ComposerBackupContent } from '@/persistence/composerBackup';
import type { BackendOutgoingAttachment } from '@/types/composer';
import { useComposerLocalBackup } from './useComposerLocalBackup';

/** The staged files the backend would keep, by copy key and file id. */
const disk = vi.hoisted(() => new Map<string, string>());
const backend = vi.hoisted(() => ({
  backendStageRecoveryAttachment: vi.fn(async (key: string, id: string, content: string) => {
    disk.set(`${key}/${id}`, content);
  }),
  backendMissingRecoveryAttachments: vi.fn(async (key: string, files: { id: string; size: number }[]) =>
    files.filter(({ id, size }) => {
      const content = disk.get(`${key}/${id}`);
      return content === undefined || atob(content).length !== size;
    }).map(({ id }) => id)),
  backendReadRecoveryAttachment: vi.fn(async (key: string, id: string) => {
    const content = disk.get(`${key}/${id}`);
    if (content === undefined) throw new Error('missing');
    return content;
  }),
  backendReleaseRecoveryAttachments: vi.fn(async (key: string) => {
    for (const file of disk.keys()) if (file.startsWith(`${key}/`)) disk.delete(file);
  }),
  backendSweepRecoveryAttachments: vi.fn(async (_keys: string[]) => {}),
}));
vi.mock('@/services/backend/composer', () => backend);

beforeEach(() => { vi.useFakeTimers(); localStorage.clear(); disk.clear(); vi.clearAllMocks(); });
afterEach(() => { vi.useRealTimers(); localStorage.clear(); });

const file = (filename: string, content_base64: string): BackendOutgoingAttachment => ({
  filename, mime_type: 'application/pdf', content_base64, content_id: null, inline: false,
});

function editor(hasMeaningfulContent?: () => boolean) {
  const content = ref<ComposerBackupContent>({
    accountId: 'account', fromAddress: 'me@example.com', fromName: null,
    threadId: null, replyTo: null, sendOptions: {},
    to: [], cc: [], bcc: [], subject: '', body: '', bodyHtml: null,
    plainText: true, scheduledFor: null, signatureId: null, signatureVariant: 'none',
    signatureOverrideText: null, signatureOverrideHtml: null,
  });
  const read = vi.fn(() => content.value);
  const attachments = ref<BackendOutgoingAttachment[]>([]);
  const revision = ref<number | null>(null);
  const conflict = ref(false);
  let backup!: ReturnType<typeof useComposerLocalBackup>;
  const wrapper = mount(defineComponent({ setup() {
    backup = useComposerLocalBackup({
      enabled: ref(true), draftId: ref(null), content: read, hasMeaningfulContent,
      attachments: () => attachments.value,
      baseRevision: () => revision.value, conflict: () => conflict.value,
    });
    return () => h('div');
  } }));
  return { wrapper, content, read, backup, attachments, revision, conflict };
}

it('reads the composer once typing pauses, not on every keystroke', async () => {
  const { wrapper, content, read } = editor();
  try {
    read.mockClear();
    for (const body of ['H', 'He', 'Hel', 'Hell', 'Hello']) {
      content.value.body = body;
      await nextTick();
      await vi.advanceTimersByTimeAsync(100);
    }
    expect(read).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(300);
    expect(composerBackupPersistence.findOrphan({}, Date.now() + 20_000)?.content.body).toBe('Hello');
  } finally { wrapper.unmount(); }
});

it('does not turn reply prefills into an orphaned device backup', async () => {
  const { wrapper, content } = editor(() => false);
  try {
    content.value.to = ['recipient@example.com'];
    content.value.cc = ['copy@example.com'];
    content.value.subject = 'Re: Subject';
    content.value.body = 'On Monday, Ada wrote:\n> Quoted text';
    await nextTick();
    window.dispatchEvent(new Event('pagehide'));
    expect(composerBackupPersistence.findOrphan({}, Date.now() + 20_000)).toBeNull();
  } finally { wrapper.unmount(); }
});

it('writes the latest keystroke when the page goes away', async () => {
  const { wrapper, content } = editor();
  try {
    content.value.body = 'Last words';
    await nextTick();
    window.dispatchEvent(new Event('pagehide'));
    expect(composerBackupPersistence.findOrphan({}, Date.now() + 20_000)?.content.body).toBe('Last words');
  } finally { wrapper.unmount(); }
});

it.each(['cc', 'bcc'] as const)('recovers an edit containing only %s', async field => {
  const { wrapper, content } = editor();
  try {
    content.value[field] = ['copy@example.com'];
    await nextTick();
    await vi.advanceTimersByTimeAsync(350);
    expect(composerBackupPersistence.findOrphan({}, Date.now() + 20_000)?.content[field])
      .toEqual(['copy@example.com']);
  } finally { wrapper.unmount(); }
});

it('retains encryption, reply policy and scheduling across recovery', async () => {
  const { wrapper, content } = editor();
  try {
    content.value.body = 'Private message';
    await nextTick();
    await vi.advanceTimersByTimeAsync(350);
    content.value.sendOptions = { pgp_encrypt_to_recipients: true, priority: 'high' };
    content.value.replyTo = 'reply@example.com';
    content.value.scheduledFor = '2026-11-01T12:00:00Z';
    await nextTick();
    await vi.advanceTimersByTimeAsync(350);
    expect(composerBackupPersistence.findOrphan({}, Date.now() + 20_000)?.content).toMatchObject({
      body: 'Private message', replyTo: 'reply@example.com', scheduledFor: '2026-11-01T12:00:00Z',
      sendOptions: { pgp_encrypt_to_recipients: true, priority: 'high' },
    });
  } finally { wrapper.unmount(); }
});

it('keeps the content on demand even when a save had cleared the copy', async () => {
  const { wrapper, content, backup } = editor();
  try {
    content.value.body = 'Saved once, then gone elsewhere';
    await nextTick();
    await vi.advanceTimersByTimeAsync(350);
    backup.clear();
    expect(composerBackupPersistence.findOrphan({}, Date.now() + 20_000)).toBeNull();

    await expect(backup.keep()).resolves.toBe(true);
    expect(composerBackupPersistence.findOrphan({}, Date.now() + 20_000)?.content.body)
      .toBe('Saved once, then gone elsewhere');
  } finally { wrapper.unmount(); }
});

it('only confirms a complete recovery copy', async () => {
  const { wrapper, content, backup } = editor();
  try {
    await expect(backup.keep()).resolves.toBe(false);
    content.value.body = 'Plain text fallback';
    content.value.bodyHtml = 'x'.repeat(MAX_BACKUP_HTML_CHARS + 1);

    await expect(backup.keep()).resolves.toBe(false);
    expect(composerBackupPersistence.findOrphan({}, Date.now() + 20_000)?.content).toMatchObject({
      body: 'Plain text fallback', bodyHtml: null,
    });
  } finally { wrapper.unmount(); }
});

const orphan = () => composerBackupPersistence.findOrphan({}, Date.now() + 20_000)!;
const settle = async () => {
  await nextTick();
  await vi.advanceTimersByTimeAsync(350);
};

it('brings back attachments the draft never got, from files and not from storage', async () => {
  const first = editor();
  first.attachments.value = [file('report.pdf', 'UmVwb3J0'), file('plan.pdf', 'UGxhbg==')];
  await settle();
  first.wrapper.unmount();
  expect(JSON.stringify({ ...localStorage })).not.toContain('UmVwb3J0');
  expect(disk.size).toBe(2);

  const next = editor();
  try {
    const copy = orphan();
    expect(next.backup.sameAttachments(copy)).toBe(false);
    const { restored, missing } = await next.backup.readAttachments(copy);
    expect(missing).toEqual([]);
    expect(restored).toEqual([file('report.pdf', 'UmVwb3J0'), file('plan.pdf', 'UGxhbg==')]);
    next.attachments.value = restored;
    expect(next.backup.sameAttachments(copy)).toBe(true);

    // The next composer stages its own files before the old copy goes.
    await expect(next.backup.keep()).resolves.toBe(true);
    next.backup.discardOrphan(copy);
    await vi.advanceTimersByTimeAsync(0);
    expect(disk.size).toBe(2);
    expect([...disk.keys()].some((path) => path.startsWith(`${copy.key}/`))).toBe(false);
  } finally { next.wrapper.unmount(); }
});

it('names a file whose staged copy is gone', async () => {
  const first = editor();
  first.attachments.value = [file('report.pdf', 'UmVwb3J0')];
  await settle();
  first.wrapper.unmount();
  disk.clear();

  const next = editor();
  try {
    await expect(next.backup.readAttachments(orphan()))
      .resolves.toEqual({ restored: [], missing: ['report.pdf'] });
  } finally { next.wrapper.unmount(); }
});

it('names a file whose staged copy changed on disk', async () => {
  const first = editor();
  first.attachments.value = [file('report.pdf', 'UmVwb3J0')];
  await settle();
  first.wrapper.unmount();
  for (const path of disk.keys()) disk.set(path, 'UmVw');

  const next = editor();
  try {
    await expect(next.backup.readAttachments(orphan()))
      .resolves.toEqual({ restored: [], missing: ['report.pdf'] });
  } finally { next.wrapper.unmount(); }
});

it('stages each file once, keeps it across saves and releases it with the composer', async () => {
  const { wrapper, content, attachments, backup } = editor();
  try {
    attachments.value = [file('report.pdf', 'UmVwb3J0')];
    await settle();
    content.value.body = 'More text';
    await settle();
    backup.caughtUp();
    content.value.body = 'Text after the save';
    await settle();
    expect(backend.backendStageRecoveryAttachment).toHaveBeenCalledTimes(1);

    backup.clear();
    await vi.advanceTimersByTimeAsync(0);
    expect(disk.size).toBe(0);
  } finally { wrapper.unmount(); }
});

it('releases the files of a closed composer that leaves no copy', async () => {
  const { wrapper, attachments, backup } = editor();
  attachments.value = [file('report.pdf', 'UmVwb3J0')];
  await settle();
  backup.caughtUp();
  expect(disk.size).toBe(1);

  wrapper.unmount();
  await vi.advanceTimersByTimeAsync(0);
  expect(disk.size).toBe(0);
});

it('names the whole set and the revision it builds on, and notes a conflict', async () => {
  const { wrapper, content, attachments, revision, conflict } = editor();
  try {
    revision.value = 4;
    attachments.value = [file('report.pdf', 'UmVwb3J0')];
    content.value.body = 'Edited after the save';
    await settle();
    expect(orphan()).toMatchObject({ baseRevision: 4, attachments: [{ filename: 'report.pdf' }] });
    expect(orphan().conflict).toBeUndefined();

    conflict.value = true;
    attachments.value = [];
    await settle();
    expect(orphan()).toMatchObject({ conflict: true, attachments: [] });
  } finally { wrapper.unmount(); }
});

it('does not call a copy complete when a file could not be staged', async () => {
  const { wrapper, content, attachments, backup } = editor();
  try {
    backend.backendStageRecoveryAttachment.mockRejectedValue(new Error('disk full'));
    content.value.body = 'With a file';
    attachments.value = [file('report.pdf', 'UmVwb3J0')];
    await expect(backup.keep()).resolves.toBe(false);
    backend.backendStageRecoveryAttachment.mockImplementation(async (key, id, data) => {
      disk.set(`${key}/${id}`, data);
    });
    await expect(backup.keep()).resolves.toBe(true);
  } finally { wrapper.unmount(); }
});

it('takes a file the composer already holds over a staged copy that is gone', async () => {
  const first = editor();
  first.attachments.value = [file('report.pdf', 'UmVwb3J0')];
  await settle();
  first.wrapper.unmount();
  disk.clear();

  const next = editor();
  try {
    next.attachments.value = [file('report.pdf', 'UmVwb3J0')];
    await expect(next.backup.readAttachments(orphan()))
      .resolves.toEqual({ restored: [file('report.pdf', 'UmVwb3J0')], missing: [] });
  } finally { next.wrapper.unmount(); }
});

it('stages a file again when it went missing, before calling the copy complete', async () => {
  const { wrapper, attachments, backup } = editor();
  try {
    attachments.value = [file('report.pdf', 'UmVwb3J0')];
    await settle();
    // Another window's sweep, or anything else that cleans the profile.
    disk.clear();

    await expect(backup.keep()).resolves.toBe(true);
    expect([...disk.values()]).toEqual(['UmVwb3J0']);
  } finally { wrapper.unmount(); }
});

it('stages a file as soon as it is added, while typing goes on', async () => {
  const { wrapper, content, attachments } = editor();
  try {
    attachments.value = [file('report.pdf', 'UmVwb3J0')];
    for (const body of ['H', 'He', 'Hel']) {
      content.value.body = body;
      await nextTick();
      await vi.advanceTimersByTimeAsync(100);
    }
    expect([...disk.values()]).toEqual(['UmVwb3J0']);
    expect(orphan().attachments).toMatchObject([{ filename: 'report.pdf' }]);
  } finally { wrapper.unmount(); }
});

it('keeps the files an earlier copy names when a later write fails', async () => {
  const first = editor();
  first.attachments.value = [file('report.pdf', 'UmVwb3J0')];
  await settle();
  const full = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
    throw new DOMException('full', 'QuotaExceededError');
  });
  first.content.value.body = 'More text';
  await settle();
  full.mockRestore();
  first.wrapper.unmount();
  await vi.advanceTimersByTimeAsync(0);

  const next = editor();
  try {
    await expect(next.backup.readAttachments(orphan()))
      .resolves.toEqual({ restored: [file('report.pdf', 'UmVwb3J0')], missing: [] });
  } finally { next.wrapper.unmount(); }
});

it('does not confirm a copy that grew while its files were being staged', async () => {
  const { wrapper, content, attachments, backup } = editor();
  const stage = backend.backendStageRecoveryAttachment.getMockImplementation()!;
  try {
    let release!: () => void;
    backend.backendStageRecoveryAttachment
      .mockImplementationOnce(async (key, id, data) => {
        await new Promise<void>((resolve) => { release = resolve; });
        disk.set(`${key}/${id}`, data);
      })
      .mockRejectedValue(new Error('disk full'));
    content.value.body = 'With files';
    attachments.value = [file('report.pdf', 'UmVwb3J0')];
    const kept = backup.keep();
    await vi.advanceTimersByTimeAsync(0);
    attachments.value = [...attachments.value, file('plan.pdf', 'UGxhbg==')];
    await nextTick();
    release();
    await expect(kept).resolves.toBe(false);
  } finally {
    backend.backendStageRecoveryAttachment.mockImplementation(stage);
    wrapper.unmount();
  }
});
