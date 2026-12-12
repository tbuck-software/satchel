// @vitest-environment jsdom
import { defineComponent, h, ref } from 'vue';
import { createPinia, setActivePinia } from 'pinia';
import { EditorContent } from '@tiptap/vue-3';
import type { Editor } from '@tiptap/vue-3';
import { flushPromises, mount } from '@vue/test-utils';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendSendMessageResult } from '@/types/composer';
import type { Message } from '@/types/mail';
import type { ComposerDraftPersistenceOptions } from '@/composables/useComposerDraftPersistence';
import { normalizeInvokeError } from '@/services/backend/core';
import { composerBackupPersistence, type ComposerBackup } from '@/persistence/composerBackup';
import { attachmentContentId } from '@/utils/composerDraftState';

const harness = vi.hoisted(() => ({
  sendMessage: vi.fn(),
  fetchDraft: vi.fn(),
  discardDraft: vi.fn(),
  draftsLoad: vi.fn(),
  refreshThreads: vi.fn(),
  refreshHead: vi.fn(),
  loadThreads: vi.fn(),
  loadAccounts: vi.fn(),
  refreshMessages: vi.fn(),
  loadMessages: vi.fn(),
  toastError: vi.fn(),
  toastSuccess: vi.fn(),
  resume: vi.fn(),
  finish: vi.fn(),
  push: vi.fn(),
  templatesLoad: vi.fn(),
  cryptoLoad: vi.fn(),
  signingBlocked: { value: false },
  cryptoMethod: 'none',
  cryptoSign: false,
  templatesLoadFailed: false,
  startAutosave: vi.fn(),
  captureBaseline: vi.fn(),
  isPopout: vi.fn(() => false),
  closePopout: vi.fn(async () => undefined),
  undoSend: vi.fn(),
  getByThread: vi.fn<() => Message[]>(() => []),
  loadAttachmentsForMessages: vi.fn(),
  composePlainText: true,
  realEditor: false,
  draftSetup: vi.fn<(options: ComposerDraftPersistenceOptions) => void>(),
  /** Runs the composer on the real draft persistence, saving into `saveDraft`. */
  realPersistence: false,
  saveDraft: vi.fn(),
  claimDraft: vi.fn<(id: string) => Promise<boolean>>(),
  releaseDraft: vi.fn(async (_id: string) => {}),
  initialDraftIdentity: 'draft-1' as string | null,
  signatures: [] as Array<{ id: string; name: string }>,
}));

const recovery = vi.hoisted(() => ({
  read: vi.fn(async (_key: string, id: string) => {
    if (id === 'gone') throw new Error('missing');
    return 'UmVwb3J0';
  }),
}));
vi.mock('@/services/backend/composer', async (importOriginal) => ({
  ...await importOriginal<typeof import('@/services/backend/composer')>(),
  backendStageRecoveryAttachment: vi.fn(async () => {}),
  backendMissingRecoveryAttachments: vi.fn(async (_key: string, files: { id: string }[]) => files.map((file) => file.id)),
  backendReadRecoveryAttachment: recovery.read,
  backendReleaseRecoveryAttachments: vi.fn(async () => {}),
  backendSweepRecoveryAttachments: vi.fn(async () => {}),
}));
vi.mock('@/services/backend', async (importOriginal) => ({
  ...await importOriginal<typeof import('@/services/backend')>(),
  backendCommandsAvailable: () => harness.realPersistence,
  backendClaimDraftEditor: harness.claimDraft,
  backendReleaseDraftEditor: harness.releaseDraft,
}));

vi.mock('vue-router', () => ({
  useRoute: () => ({ query: {} }),
  useRouter: () => ({ push: harness.push }),
}));

vi.mock('@/stores/accounts', () => ({
  useAccountsStore: () => ({
    load: harness.loadAccounts,
    activeAccountId: 'account-1',
    accounts: [{ id: 'account-1', email: 'me@example.com', displayName: 'Me' }],
    emailAccounts: [{ id: 'account-1', email: 'me@example.com', displayName: 'Me' }],
  }),
}));
vi.mock('@/stores/aliases', () => ({
  useAliasesStore: () => ({
    load: vi.fn().mockResolvedValue(undefined),
    items: [],
    aliasesFor: () => [],
  }),
}));
vi.mock('@/stores/drafts', () => ({
  useDraftsStore: () => ({
    save: harness.saveDraft,
    remove: vi.fn(),
    fetchOne: harness.fetchDraft,
    snapshotForDiscard: harness.fetchDraft,
    load: harness.draftsLoad,
  }),
}));
vi.mock('@/stores/messages', () => ({
  bodyHtmlWithInlineImages: (message: { bodyHtml?: string }) => message.bodyHtml,
  useMessagesStore: () => ({
    loadByThread: harness.loadMessages,
    refreshThread: harness.refreshMessages,
    getByThread: harness.getByThread,
    loadAttachmentsForMessages: harness.loadAttachmentsForMessages,
  }),
}));
vi.mock('@/stores/settings', () => ({
  useSettingsStore: () => ({ composePlainText: harness.composePlainText }),
}));
vi.mock('@/stores/templates', () => ({
  useTemplatesStore: () => ({ load: harness.templatesLoad, get loadFailed() { return harness.templatesLoadFailed; }, items: [] }),
}));
vi.mock('@/stores/threads', () => ({
  useThreadsStore: () => ({
    threads: [],
    load: harness.loadThreads,
    refreshHead: harness.refreshHead,
    refreshThreads: harness.refreshThreads,
  }),
}));

vi.mock('@/composables/useAttachmentActions', () => ({
  useAttachmentActions: () => ({ downloadAttachment: vi.fn() }),
}));
vi.mock('@/composables/useComposerCloseGuard', () => ({
  useComposerCloseGuard: () => ({
    captureBaseline: harness.captureBaseline,
    markSaved: vi.fn(),
    hasMeaningfulContent: () => true,
    shouldConfirmClose: () => false,
    closeWithoutSaving: vi.fn(),
    installStandaloneCloseGuard: vi.fn().mockResolvedValue(undefined),
    isPopout: harness.isPopout,
    closePopout: harness.closePopout,
  }),
}));
vi.mock('@/composables/useComposerDraftPersistence', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/composables/useComposerDraftPersistence')>();
  return {
  useComposerDraftPersistence: (options: ComposerDraftPersistenceOptions) => {
    if (harness.realPersistence) return actual.useComposerDraftPersistence(options);
    harness.draftSetup(options);
    return {
      draftId: ref(harness.initialDraftIdentity),
      serverRevision: ref<number | null>(null),
      saveError: ref(null),
      activeSave: vi.fn(() => null),
      hasUnsavedChanges: vi.fn(() => false),
      replaceDraftIdentity: vi.fn(),
      recordDraftConflict: vi.fn(() => false),
      saveAsNewDraft: vi.fn().mockResolvedValue(null),
      persist: vi.fn().mockResolvedValue(null),
      persistLatest: vi.fn().mockResolvedValue(null),
      startAutosave: harness.startAutosave,
      pause: vi.fn().mockResolvedValue(undefined),
      resume: harness.resume,
      finish: harness.finish,
      discard: harness.discardDraft,
      closeWithoutSaving: vi.fn(),
    };
  },
  };
});
vi.mock('@/composables/useComposerCrypto', () => ({
  useComposerCrypto: () => ({
    load: harness.cryptoLoad,
    smimeSignCertId: ref<string | null>(null),
    smimeEncrypt: ref(false),
    pgpSignKeyId: ref<string | null>(null),
    pgpEncrypt: ref(false),
    cryptoMethod: ref(harness.cryptoMethod),
    cryptoOptions: ref([]),
    canSignSelected: ref(false),
    canEncryptSelected: ref(false),
    cryptoSign: ref(harness.cryptoSign),
    cryptoEncrypt: ref(false),
    cryptoHint: ref(''),
    signingBlocked: harness.signingBlocked,
  }),
}));
vi.mock('@/composables/useComposerInlineAttachments', () => ({
  useComposerInlineAttachments: () => ({
    hydrateInlineImages: (value: string | null) => value,
    serializeInlineImages: (value: string | null) => value,
    onInlineImageAdded: vi.fn(),
    onImageToAttachment: vi.fn(),
    addPastedFiles: vi.fn(),
    onAttachmentInsertedInline: vi.fn(),
    onInlineAttachmentRemoved: vi.fn(),
  }),
}));
vi.mock('@/composables/useComposerSignature', () => ({
  useComposerSignature: () => {
    const selectedSignatureId = ref<string | null>(harness.signatures[0]?.id ?? null);
    const signatureVariant = ref('auto');
    return {
      load: vi.fn().mockResolvedValue(undefined),
      availableSignatures: ref(harness.signatures),
      selectedSignatureId,
      signatureVariant,
      signaturePreviewLoading: ref(false),
      signatureOverrideText: ref<string | null>(null),
      signatureOverrideHtml: ref<string | null>(null),
      signatureDisplayHtml: ref<string | null>(null),
      signatureDisplayText: ref<string | null>(null),
      signatureOverrideActive: ref(false),
      clearOverride: vi.fn(),
      syncSelection: vi.fn(),
      refreshPreview: vi.fn().mockResolvedValue(undefined),
      select: (id: string | null) => { selectedSignatureId.value = id; },
      selectVariant: (variant: string) => { signatureVariant.value = variant; },
      edit: vi.fn(),
    };
  },
}));
vi.mock('@/composables/useComposerTransport', () => ({
  useComposerTransport: () => ({
    commandsAvailable: () => true,
    nativeWindowAvailable: () => false,
    sendMessage: harness.sendMessage,
    undoSend: harness.undoSend,
  }),
}));
vi.mock('@/services/backend/availability', () => ({
  backendFindFreeSlots: vi.fn(async () => ({ time_zone: 'UTC', unknown: [], days: [] })),
  backendQueryFreeBusy: vi.fn(),
}));
vi.mock('@/composables/useToast', () => ({
  useToast: () => ({
    error: harness.toastError,
    success: harness.toastSuccess,
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

import ComposeView from './ComposeView.vue';

/** The staged id of the file `recovery.read` returns. */
const reportId = () => attachmentContentId({
  filename: 'report.pdf', mime_type: 'application/pdf', content_base64: 'UmVwb3J0', content_id: null, inline: false,
});
import InsertAvailabilityDialog from '@/components/mail/InsertAvailabilityDialog.vue';
import { useUiStore } from '@/stores/ui';

const DRAFT_BODY = 'The quarterly figures are attached.';

function render(
  initialTo: string[] = ['boss@example.com'],
  embedded = true,
  props: Partial<InstanceType<typeof ComposeView>['$props']> = {},
  stubs: Record<string, unknown> = {},
) {
  return mount(ComposeView, {
    props: {
      embedded,
      initialTo,
      initialBody: DRAFT_BODY,
      ...props,
    },
    global: {
      plugins: [createPinia()],
      stubs: {
        AttachmentDropZone: true,
        ComposerSignature: true,
        ComposerThreadContext: true,
        RecipientChips: true,
        RichTextEditor: !harness.realEditor,
        SegmentedControl: true,
        SendLaterMenu: true,
        TemplatePicker: true,
        ...stubs,
      },
    },
  });
}

function sendButton(wrapper: ReturnType<typeof render>) {
  const button = wrapper.findAll('button').find(candidate => candidate.text() === 'Send');
  if (!button) throw new Error('Send button is missing');
  return button;
}

async function send(wrapper: ReturnType<typeof render>) {
  await sendButton(wrapper).trigger('click');
  await flushPromises();
}

beforeEach(() => {
  localStorage.clear();
  vi.clearAllMocks();
  harness.templatesLoad.mockResolvedValue(undefined);
  harness.cryptoLoad.mockResolvedValue(undefined);
  harness.signingBlocked.value = false;
  harness.templatesLoadFailed = false;
  harness.fetchDraft.mockResolvedValue(null);
  harness.realPersistence = false;
  harness.claimDraft.mockReset().mockResolvedValue(true);
  harness.discardDraft.mockResolvedValue(undefined);
  harness.initialDraftIdentity = 'draft-1';
  harness.draftsLoad.mockResolvedValue(undefined);
  harness.refreshThreads.mockResolvedValue(undefined);
  harness.refreshHead.mockResolvedValue(undefined);
  harness.loadThreads.mockResolvedValue(undefined);
  harness.loadAccounts.mockResolvedValue(undefined);
  harness.refreshMessages.mockResolvedValue(undefined);
  harness.loadMessages.mockResolvedValue(undefined);
  harness.isPopout.mockReturnValue(false);
  harness.getByThread.mockReturnValue([]);
  harness.loadAttachmentsForMessages.mockResolvedValue(undefined);
  harness.composePlainText = true;
  harness.realEditor = false;
  harness.signatures = [];
});

describe('composer fields and actions', () => {
  it('keeps unsaved composer text and stays open when discard is rejected', async () => {
    harness.discardDraft.mockRejectedValueOnce(new Error('Definite refusal'));
    const wrapper = render();
    await flushPromises();
    await wrapper.get('.compose-subject').setValue('Unsaved subject');
    const discard = wrapper.findAll('button').find(button => button.text() === 'Discard draft')!;
    await discard.trigger('click');
    await flushPromises();
    expect(harness.discardDraft).toHaveBeenCalledOnce();
    expect(harness.toastError).toHaveBeenCalledOnce();
    expect(wrapper.emitted('close')).toBeUndefined();
    expect((wrapper.get('.compose-subject').element as HTMLInputElement).value).toBe('Unsaved subject');
    expect(discard.attributes('disabled')).toBeUndefined();
    wrapper.unmount();
  });

  it('describes an empty subject and keeps Send primary while blocked', async () => {
    const wrapper = render([], false);
    await flushPromises();

    expect(wrapper.get('.compose-subject').attributes('placeholder')).toBe('Add a subject');
    expect(sendButton(wrapper).classes()).toContain('app-button--primary');
    expect(sendButton(wrapper).attributes('disabled')).toBeDefined();
    expect(wrapper.get('[data-testid="compose-send-wrap"]').attributes('title')).toBeTruthy();
    wrapper.unmount();
  });

  it('keeps the original recovery copy when the replacement write fails, even with a valid sender', async () => {
    const backup = {
      key: 'restore-existing-sender',
      draftId: null,
      savedAt: new Date().toISOString(),
      aliveAt: 0,
      content: {
        accountId: 'account-1', fromAddress: 'me@example.com', fromName: null,
        threadId: null, replyTo: null, sendOptions: {}, to: [], cc: [], bcc: [],
        subject: 'Restored subject', body: 'The only surviving copy', bodyHtml: null,
        plainText: true, scheduledFor: null, signatureId: null,
        signatureVariant: 'none' as const, signatureOverrideText: null, signatureOverrideHtml: null,
      },
    };
    expect(composerBackupPersistence.write(backup)).toBe(true);
    harness.initialDraftIdentity = null;
    const wrapper = render([], false, { initialBody: '' });
    const write = vi.spyOn(composerBackupPersistence, 'write').mockReturnValue(false);
    try {
      await flushPromises();
      const restore = wrapper.findAll('button').find((button) => button.text() === 'Restore')!;
      await restore.trigger('click');
      await flushPromises();
      expect(wrapper.get<HTMLTextAreaElement>('.plain-editor').element.value).toBe(backup.content.body);
      expect(composerBackupPersistence.findOrphan()?.key).toBe(backup.key);
      expect(write).toHaveBeenCalled();
    } finally {
      write.mockRestore();
      wrapper.unmount();
      localStorage.clear();
    }
  });

  it.each([
    { ids: ['report'], keeps: false },
    { ids: ['report', 'gone'], keeps: true },
  ])('re-attaches the files of a recovery copy ($ids)', async ({ ids, keeps }) => {
    composerBackupPersistence.write({
      key: 'copy-with-files', draftId: null, savedAt: new Date().toISOString(), aliveAt: 0,
      content: {
        accountId: 'account-1', fromAddress: 'me@example.com', fromName: null,
        threadId: null, replyTo: null, sendOptions: {}, to: ['someone@example.com'], cc: [], bcc: [],
        subject: 'With files', body: 'See attached', bodyHtml: null,
        plainText: true, scheduledFor: null, signatureId: null,
        signatureVariant: 'none' as const, signatureOverrideText: null, signatureOverrideHtml: null,
      },
      attachments: ids.map((name) => ({
        id: name === 'report' ? reportId() : name,
        filename: `${name}.pdf`, mime_type: 'application/pdf', content_id: null, inline: false,
      })),
    });
    harness.initialDraftIdentity = null;
    const wrapper = render([], false, { initialBody: '' });
    try {
      await flushPromises();
      expect(wrapper.text()).toContain(ids.length === 1 ? 'It includes 1 attachment.' : 'It includes 2 attachments.');
      await wrapper.findAll('button').find((button) => button.text() === 'Restore')!.trigger('click');
      await flushPromises();

      const input = harness.draftSetup.mock.calls[0]![0].buildInput()!;
      expect(input.attachments).toEqual([{
        filename: 'report.pdf', mime_type: 'application/pdf', content_base64: 'UmVwb3J0',
        content_id: null, inline: false,
      }]);
      // A copy with a file that did not come back stays on offer.
      expect(composerBackupPersistence.keys()?.includes('copy-with-files')).toBe(keeps);
      expect(wrapper.text().includes('could not be restored: gone.pdf')).toBe(keeps);
    } finally {
      wrapper.unmount();
      localStorage.clear();
    }
  });

  const shared = { initialBody: 'Shared text', initialContentUnsaved: true, initialSourceId: 'share-1' };

  it('reports a request as stored only once its recovery copy is written', async () => {
    localStorage.clear();
    harness.initialDraftIdentity = null;
    const copies: number[] = [];
    const wrapper = render(['a@example.org'], true, { ...shared, onStored: () => copies.push(composerBackupPersistence.keys()!.length) });
    try {
      expect(copies).toEqual([]);
      await flushPromises();
      expect(copies).toEqual([1]);
      expect(wrapper.emitted('stored')).toEqual([['share-1']]);
    } finally {
      wrapper.unmount();
      localStorage.clear();
    }
  });

  it('reports a notification reply as stored once the copy holds the typed text', async () => {
    localStorage.clear();
    harness.initialDraftIdentity = null;
    const wrapper = render([], true, { ...shared, mode: 'reply', threadId: 'thread-1', initialBody: 'Typed reply' });
    try {
      await flushPromises();
      expect(wrapper.emitted('stored')).toEqual([['share-1']]);
      expect(Object.values({ ...localStorage }).join()).toContain('Typed reply');
    } finally {
      wrapper.unmount();
      localStorage.clear();
    }
  });

  it('waits for a draft save when storage refuses the copy', async () => {
    const write = vi.spyOn(composerBackupPersistence, 'write').mockReturnValue(false);
    const wrapper = render(['a@example.org'], true, shared);
    try {
      await flushPromises();
      expect(wrapper.emitted('stored')).toBeUndefined();
      const options = harness.draftSetup.mock.calls[0]![0];
      options.onSaved!(options.buildInput()!);
      expect(wrapper.emitted('stored')).toEqual([['share-1']]);
    } finally {
      write.mockRestore();
      wrapper.unmount();
      localStorage.clear();
    }
  });

  const pdf = (filename: string, content_base64: string) => ({
    filename, mime_type: 'application/pdf', content_base64, content_id: null, inline: false,
  });
  const openings = [
    { opened: 'a blank composer', initialDraftId: undefined },
    { opened: 'the draft itself', initialDraftId: 'draft-1' },
  ];

  /**
   * Restores a copy of `draft-1`, which is at revision 2 and holds a file this
   * composer never had, then waits past the next autosave.
   */
  async function restoreOverDraft(
    initialDraftId: string | undefined,
    base: { baseRevision?: number | null; conflict?: boolean },
    options: {
      attachments?: false | ComposerBackup['attachments'];
      saveFails?: boolean;
      wait?: number;
      unrelated?: boolean;
      autosaveCurrent?: boolean;
      useAttachmentDropZone?: boolean;
      beforeRestore?: (wrapper: ReturnType<typeof render>) => Promise<void>;
      duringRestore?: (wrapper: ReturnType<typeof render>) => Promise<void>;
    } = {},
  ) {
    const rows = new Map<string, Record<string, unknown> & { revision: number }>([['draft-1', {
      id: 'draft-1', revision: 2, account_id: 'account-1', subject: 'Theirs', body: 'Their text',
      to: ['someone@example.com'], cc: [], bcc: [], attachments: [pdf('theirs.pdf', 'VGhlaXJz')],
    }]]);
    harness.fetchDraft.mockImplementation(async (id: string) => rows.get(id) ?? null);
    harness.saveDraft.mockImplementation(async (input: { id: string; expectedRevision: number | null }) => {
      if (options.saveFails) throw { key: 'backend.errors.databaseBusy' };
      const current = rows.get(input.id);
      if ((current?.revision ?? null) !== input.expectedRevision) {
        throw { key: 'backend.errors.draftChangedElsewhere' };
      }
      const next = { ...input, account_id: 'account-1', revision: (current?.revision ?? 0) + 1 };
      rows.set(input.id, next);
      return next;
    });
    harness.realPersistence = true;
    composerBackupPersistence.write({
      key: 'copy-of-draft', draftId: options.unrelated ? null : 'draft-1', ...base,
      savedAt: new Date().toISOString(), aliveAt: 0,
      content: {
        accountId: 'account-1', fromAddress: 'me@example.com', fromName: null,
        threadId: null, replyTo: null, sendOptions: {}, to: ['someone@example.com'], cc: [], bcc: [],
        subject: 'Mine', body: 'My text', bodyHtml: null, plainText: true, scheduledFor: null,
        signatureId: null, signatureVariant: 'none' as const,
        signatureOverrideText: null, signatureOverrideHtml: null,
      },
      ...(options.attachments === false ? {} : {
        attachments: options.attachments ?? [{ id: reportId(), filename: 'report.pdf', mime_type: 'application/pdf', content_id: null, inline: false }],
      }),
    });
    vi.useFakeTimers();
    const wrapper = render([], false, { initialBody: '', initialDraftId }, {
      AttachmentDropZone: !options.useAttachmentDropZone,
    });
    const done = () => {
      wrapper.unmount();
      vi.useRealTimers();
      localStorage.clear();
    };
    try {
      await vi.advanceTimersByTimeAsync(100);
      if (options.autosaveCurrent) {
        await wrapper.get('.compose-subject').setValue('Another message');
        await vi.advanceTimersByTimeAsync(15_000);
      }
      await options.beforeRestore?.(wrapper);
      await wrapper.findAll('button').find((button) => button.text() === 'Restore')!.trigger('click');
      await options.duringRestore?.(wrapper);
      await vi.advanceTimersByTimeAsync(options.wait ?? 25_000);
      return { wrapper, rows, done };
    } catch (error) {
      done();
      throw error;
    }
  }

  it('keeps a new autosaved draft when restoring an unrelated local copy', async () => {
    const { rows, done } = await restoreOverDraft(undefined, {}, { unrelated: true, autosaveCurrent: true });
    try {
      const subjects = [...rows.values()].map((row) => row.subject);
      expect(subjects).toContain('Another message');
      expect(subjects).toContain('Mine');
    } finally { done(); }
  });

  it('saves edits made during an in-flight autosave before restoring a copy of the same draft', async () => {
    let finishSave!: () => void;
    const firstSave = new Promise<void>((resolve) => { finishSave = resolve; });
    const { rows, done } = await restoreOverDraft('draft-1', { baseRevision: 2 }, {
      beforeRestore: async (wrapper) => {
        const save = harness.saveDraft.getMockImplementation()!;
        harness.saveDraft.mockImplementationOnce(async (input) => {
          await firstSave;
          return save(input);
        });
        await wrapper.get('.compose-subject').setValue('First edit');
        await vi.advanceTimersByTimeAsync(10_000);
        expect(harness.saveDraft).toHaveBeenCalledOnce();
      },
      duringRestore: async (wrapper) => {
        expect(wrapper.get<HTMLInputElement>('.compose-subject').element.value).toBe('First edit');
        await wrapper.get('.compose-subject').setValue('Latest edit');
        finishSave();
      },
    });
    try {
      expect(rows.get('draft-1')).toMatchObject({
        subject: 'Latest edit', attachments: [pdf('theirs.pdf', 'VGhlaXJz')],
      });
      expect([...rows.values()].filter((row) => row.id !== 'draft-1')).toMatchObject([
        { expectedRevision: null, subject: 'Mine', attachments: [pdf('report.pdf', 'UmVwb3J0')] },
      ]);
    } finally { done(); }
  });

  it('saves a pending file with the current message before restoring an unrelated legacy copy', async () => {
    let finishRead!: (value: ArrayBuffer) => void;
    const pendingFile = new Promise<ArrayBuffer>((resolve) => { finishRead = resolve; });
    const localFile = new File(['Local'], 'local.pdf', { type: 'application/pdf' });
    Object.defineProperty(localFile, 'arrayBuffer', { value: () => pendingFile });
    const { rows, done } = await restoreOverDraft(undefined, {}, {
      unrelated: true,
      attachments: false,
      useAttachmentDropZone: true,
      beforeRestore: async (wrapper) => {
        await wrapper.get('.compose-subject').setValue('Current message');
        const input = wrapper.get('input[type="file"]');
        Object.defineProperty(input.element, 'files', { value: [localFile] });
        await input.trigger('change');
      },
      duringRestore: async (wrapper) => {
        expect(wrapper.get<HTMLInputElement>('.compose-subject').element.value).toBe('Current message');
        expect(harness.saveDraft).not.toHaveBeenCalled();
        finishRead(new Uint8Array([76, 111, 99, 97, 108]).buffer);
      },
    });
    try {
      const drafts = [...rows.values()];
      expect(drafts.find((row) => row.subject === 'Current message')?.attachments).toEqual([{
        filename: 'local.pdf', mime_type: 'application/pdf', content_base64: 'TG9jYWw=', inline: false,
      }]);
      expect(drafts.find((row) => row.subject === 'Mine')?.attachments).toEqual([]);
    } finally { done(); }
  });

  it('keeps the editor and the recovery offer when saving the current draft fails', async () => {
    const { wrapper, rows, done } = await restoreOverDraft('draft-1', { baseRevision: 2 }, {
      saveFails: true,
      wait: 100,
      beforeRestore: async (wrapper) => {
        await wrapper.get('.compose-subject').setValue('Work in progress');
      },
    });
    try {
      expect(wrapper.get<HTMLInputElement>('.compose-subject').element.value).toBe('Work in progress');
      const restore = wrapper.findAll('button').find((button) => button.text() === 'Restore');
      expect(restore?.exists()).toBe(true);
      expect(restore?.attributes('disabled')).toBeUndefined();
      expect(harness.saveDraft).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        id: 'draft-1', expectedRevision: 2, subject: 'Work in progress',
        attachments: [pdf('theirs.pdf', 'VGhlaXJz')],
      }));
      expect([...rows.keys()]).toEqual(['draft-1']);
      expect(rows.get('draft-1')?.subject).toBe('Theirs');
      expect(composerBackupPersistence.findOrphan({ draftId: 'draft-1' })?.content.subject).toBe('Mine');
    } finally { done(); }
  });

  it.each([
    { copy: 'a conflicting copy', base: { baseRevision: 2, conflict: true } },
    { copy: 'a copy of an older revision', base: { baseRevision: 1 } },
    { copy: 'a copy written during the first save', base: { baseRevision: null } },
    { copy: 'a copy of an earlier version', base: {} },
  ].flatMap((row) => openings.map((opening) => ({ ...row, ...opening }))))(
    'restores $copy into a new draft, from $opened',
    async ({ base, initialDraftId }) => {
      const { wrapper, rows, done } = await restoreOverDraft(initialDraftId, base);
      try {
        expect(rows.get('draft-1')).toMatchObject({ revision: 2, attachments: [pdf('theirs.pdf', 'VGhlaXJz')] });
        const mine = [...rows.values()].filter((row) => row !== rows.get('draft-1'));
        expect(mine).toMatchObject([{ subject: 'Mine', attachments: [pdf('report.pdf', 'UmVwb3J0')] }]);
        expect(wrapper.text()).toContain('restored as a new draft');
      } finally { done(); }
    },
  );

  it.each(openings)('restores into the draft a copy that still builds on it, from $opened', async ({ initialDraftId }) => {
    const { wrapper, rows, done } = await restoreOverDraft(initialDraftId, { baseRevision: 2 });
    try {
      expect([...rows.keys()]).toEqual(['draft-1']);
      expect(rows.get('draft-1')).toMatchObject({ subject: 'Mine', attachments: [pdf('report.pdf', 'UmVwb3J0')] });
      expect(wrapper.text()).not.toContain('restored as a new draft');
    } finally { done(); }
  });

  it.each(['refused', 'failed'])('keeps both messages when the recovery claim is delayed and %s', async (outcome) => {
    let finishClaim!: (granted: boolean) => void;
    let failClaim!: (error: Error) => void;
    const claim = new Promise<boolean>((resolve, reject) => {
      finishClaim = resolve;
      failClaim = reject;
    });
    harness.claimDraft.mockReturnValueOnce(claim);
    const { rows, wrapper, done } = await restoreOverDraft(undefined, { baseRevision: 2 }, {
      duringRestore: async (wrapper) => {
        await vi.advanceTimersByTimeAsync(0);
        expect(harness.claimDraft).toHaveBeenCalledExactlyOnceWith('draft-1');
        expect(harness.saveDraft).not.toHaveBeenCalled();
        expect(wrapper.get<HTMLInputElement>('.compose-subject').element.value).toBe('');
        expect(composerBackupPersistence.keys()).toContain('copy-of-draft');
        await wrapper.get('.compose-subject').setValue('Written while waiting');
        if (outcome === 'refused') finishClaim(false);
        else failClaim(new Error('Claim failed'));
      },
    });
    try {
      expect(harness.push).not.toHaveBeenCalled();
      expect(rows.get('draft-1')).toMatchObject({ revision: 2, subject: 'Theirs' });
      const newDrafts = [...rows.values()].filter((row) => row.id !== 'draft-1');
      expect(newDrafts).toMatchObject([
        { subject: 'Written while waiting' },
        { subject: 'Mine', body: 'My text', attachments: [pdf('report.pdf', 'UmVwb3J0')] },
      ]);
      expect(wrapper.get<HTMLInputElement>('.compose-subject').element.value).toBe('Mine');
    } finally { done(); }
  });

  it('unblocks recovery after a stalled claim and releases a late grant', async () => {
    let finishClaim!: (granted: boolean) => void;
    harness.claimDraft.mockReturnValueOnce(new Promise((resolve) => { finishClaim = resolve; }));
    const { wrapper, rows, done } = await restoreOverDraft(undefined, { baseRevision: 2 });
    try {
      expect(harness.claimDraft).toHaveBeenCalledExactlyOnceWith('draft-1');
      const restore = wrapper.findAll('button').find((button) => button.text() === 'Restore');
      expect(restore?.exists()).toBe(true);
      expect(restore?.attributes('disabled')).toBeUndefined();
      expect(composerBackupPersistence.keys()).toContain('copy-of-draft');

      finishClaim(true);
      await vi.advanceTimersByTimeAsync(0);
      expect(harness.releaseDraft).toHaveBeenCalledExactlyOnceWith('draft-1');
      expect([...rows.keys()]).toEqual(['draft-1']);
      expect(wrapper.get<HTMLInputElement>('.compose-subject').element.value).toBe('');
    } finally { done(); }
  });

  it('keeps the missing-file warning through a recovery timeout and a late save', async () => {
    let finish!: () => void;
    const slowSave = new Promise<void>((resolve) => { finish = resolve; });
    const { wrapper, done } = await restoreOverDraft(undefined, { baseRevision: 2 }, {
      attachments: [{ id: 'gone', filename: 'new.pdf', mime_type: 'application/pdf', content_id: null, inline: false }],
      beforeRestore: async () => {
        const save = harness.saveDraft.getMockImplementation()!;
        harness.saveDraft.mockImplementationOnce(async (input) => {
          await slowSave;
          return save(input);
        });
      },
      wait: 10_100,
    });
    try {
      expect(harness.saveDraft).toHaveBeenCalledOnce();
      expect(wrapper.text()).toContain('could not be restored: new.pdf');
      expect(sendButton(wrapper).attributes('disabled')).toBeDefined();
      finish();
      await vi.advanceTimersByTimeAsync(100);
      expect(wrapper.text()).toContain('could not be restored: new.pdf');
      expect(sendButton(wrapper).attributes('disabled')).toBeDefined();
      expect(composerBackupPersistence.keys()).toContain('copy-of-draft');
      await wrapper.findAll('button').find((button) => button.text() === 'Understood')!.trigger('click');
      expect(sendButton(wrapper).attributes('disabled')).toBeUndefined();
    } finally { done(); }
  });

  it.each(openings)('keeps the original attachment when a replacement is missing, from $opened', async ({ initialDraftId }) => {
    const { wrapper, rows, done } = await restoreOverDraft(initialDraftId, { baseRevision: 2 }, {
      attachments: [{ id: 'gone', filename: 'new.pdf', mime_type: 'application/pdf', content_id: null, inline: false }],
    });
    try {
      expect(rows.get('draft-1')).toMatchObject({
        revision: 2, subject: 'Theirs', attachments: [pdf('theirs.pdf', 'VGhlaXJz')],
      });
      expect([...rows.values()].filter((row) => row.id !== 'draft-1')).toMatchObject([
        { subject: 'Mine', body: 'My text', attachments: [] },
      ]);
      expect(wrapper.text()).toContain('could not be restored: new.pdf');
      expect(composerBackupPersistence.findOrphan({ draftId: 'draft-1' })?.key).toBe('copy-of-draft');
    } finally { done(); }
  });

  it.each(openings)('keeps the text in this editor\'s copy while its new draft is not saved, from $opened', async ({ initialDraftId }) => {
    const { wrapper, rows, done } = await restoreOverDraft(initialDraftId, { baseRevision: 1 }, { saveFails: true, wait: 100 });
    try {
      expect(wrapper.text()).toContain('not saved yet');
      expect(wrapper.text()).not.toContain('restored as a new draft');
      expect(rows.get('draft-1')).toMatchObject({ revision: 2, subject: 'Theirs' });
      // The editor's own copy, without the old draft id, replaces the offer so
      // it is not offered again once a later autosave succeeds.
      const keys = composerBackupPersistence.keys() ?? [];
      expect(keys).not.toContain('copy-of-draft');
      expect(keys).toHaveLength(1);
      const [copy] = Object.values({ ...localStorage }).map((raw) => JSON.parse(raw) as { draftId: string | null; content: { body: string } });
      expect(copy?.content.body).toBe('My text');
      expect(copy?.draftId).not.toBe('draft-1');
    } finally { done(); }
  });

  it.each([
    { copy: 'a copy of an earlier version', attachments: undefined, says: true },
    { copy: 'a copy without attachments', attachments: [], says: false },
  ])('mentions missing attachments for $copy: $says', async ({ attachments, says }) => {
    composerBackupPersistence.write({
      key: 'offered-copy', draftId: null, savedAt: new Date().toISOString(), aliveAt: 0,
      content: {
        accountId: 'account-1', fromAddress: 'me@example.com', fromName: null,
        threadId: null, replyTo: null, sendOptions: {}, to: ['someone@example.com'], cc: [], bcc: [],
        subject: 'Offered', body: 'Text', bodyHtml: null, plainText: true, scheduledFor: null,
        signatureId: null, signatureVariant: 'none' as const,
        signatureOverrideText: null, signatureOverrideHtml: null,
      },
      ...(attachments ? { attachments } : {}),
    });
    harness.initialDraftIdentity = null;
    const wrapper = render([], false, { initialBody: '' });
    try {
      await flushPromises();
      expect(wrapper.text()).toContain('Restore');
      expect(wrapper.text().includes('Attachments are not part of this copy.')).toBe(says);
    } finally {
      wrapper.unmount();
      localStorage.clear();
    }
  });

  it('does not offer an unrelated orphan draft to a composer that opened with a shared file', async () => {
    const orphan = {
      key: 'orphan-with-recipients',
      draftId: null,
      savedAt: new Date().toISOString(),
      aliveAt: 0,
      content: {
        accountId: 'account-1', fromAddress: 'me@example.com', fromName: null,
        threadId: null, replyTo: null, sendOptions: {}, to: ['someone@example.com'], cc: [], bcc: [],
        subject: 'Old subject', body: 'Old text', bodyHtml: null,
        plainText: true, scheduledFor: null, signatureId: null,
        signatureVariant: 'none' as const, signatureOverrideText: null, signatureOverrideHtml: null,
      },
    };
    expect(composerBackupPersistence.write(orphan)).toBe(true);
    harness.initialDraftIdentity = null;
    const pdf = { filename: 'a.pdf', mime_type: 'application/pdf', content_base64: 'QQ==', content_id: null, inline: false };
    const wrapper = render([], false, { initialBody: '', initialAttachments: [pdf] });
    try {
      await flushPromises();
      expect(wrapper.findAll('button').some((button) => button.text() === 'Restore')).toBe(false);
      expect(composerBackupPersistence.findOrphan()?.key).toBe(orphan.key);
    } finally {
      wrapper.unmount();
      localStorage.clear();
    }
  });

  it.each(['removed@example.com', ''])('requires explicit sender selection for a restored backup from %j', async (fromAddress) => {
    const draft = {
      accountId: 'removed-account', fromAddress, fromName: null,
      threadId: null, replyTo: null, sendOptions: {}, to: ['restored@example.com'],
      cc: ['cc@example.com'], bcc: ['bcc@example.com'], subject: 'Restored subject',
      body: 'Restored draft body', bodyHtml: null, plainText: true, scheduledFor: null,
      signatureId: null, signatureVariant: 'none' as const,
      signatureOverrideText: null, signatureOverrideHtml: null,
    };
    composerBackupPersistence.write({
      key: 'removed-sender-backup',
      draftId: 'draft-1',
      savedAt: new Date().toISOString(),
      aliveAt: 0,
      content: draft,
    });
    harness.initialDraftIdentity = null;
    const wrapper = render([], false, { initialBody: '' });
    try {
      await flushPromises();
      const picker = wrapper.get<HTMLSelectElement>('select.sender-select');
      expect(picker.element.value).toBe('account-1|me@example.com');

      const restore = wrapper.findAll('button').find((button) => button.text() === 'Restore')!;
      await restore.trigger('click');
      await flushPromises();

      expect(harness.fetchDraft).toHaveBeenCalledExactlyOnceWith('draft-1');
      expect(wrapper.text()).toContain(fromAddress
        ? 'The original sender account (removed@example.com) is unavailable.'
        : 'The original sender account is unavailable.');
      expect(wrapper.get<HTMLTextAreaElement>('.plain-editor').element.value).toBe(draft.body);
      expect(picker.element.value).toBe('');
      expect(sendButton(wrapper).attributes('disabled')).toBeDefined();
      const options = harness.draftSetup.mock.calls[0]![0];
      expect(options.canSave?.()).toBe(false);
      expect(options.buildInput()).toMatchObject({
        accountId: draft.accountId, fromAddress, to: draft.to, cc: draft.cc, bcc: draft.bcc,
      });
      expect(composerBackupPersistence.findOrphan({}, Date.now() + 20_000)?.content).toMatchObject({
        accountId: draft.accountId, fromAddress,
      });

      await wrapper.get('.compose-subject').trigger('keydown', { key: 'Enter', metaKey: true });
      expect(harness.sendMessage).not.toHaveBeenCalled();

      await picker.setValue('account-1|me@example.com');
      expect(wrapper.text()).not.toContain('The original sender account');
      expect(options.canSave?.()).toBe(true);
      expect(sendButton(wrapper).attributes('disabled')).toBeUndefined();
      harness.sendMessage.mockResolvedValueOnce({ status: 'sent' });
      await send(wrapper);
      expect(harness.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        accountId: 'account-1', fromAddress: 'me@example.com', to: draft.to,
        cc: draft.cc, bcc: draft.bcc, subject: draft.subject, body: draft.body,
      }));
    } finally {
      wrapper.unmount();
      localStorage.clear();
    }
  });

  it('keeps recipients before the subject and body, and the sender beside Send', async () => {
    const wrapper = render(['boss@example.com'], true, {
      initialCc: ['copy@example.com'], initialBcc: ['private@example.com'],
    });
    await flushPromises();

    // From waits beside Send, the last thing checked before sending.
    const fields = wrapper.findAll('select.sender-select, recipient-chips-stub, .compose-subject, .plain-editor');
    expect(fields.map((field) => field.element.tagName)).toEqual([
      'RECIPIENT-CHIPS-STUB', 'RECIPIENT-CHIPS-STUB', 'RECIPIENT-CHIPS-STUB', 'INPUT', 'TEXTAREA', 'SELECT',
    ]);
    expect((wrapper.get('select.sender-select').element as HTMLSelectElement).value).toBe('account-1|me@example.com');
    expect(wrapper.get('.footer').find('select.sender-select').exists()).toBe(true);
  });

  it('folds a reply\'s addressing into one line that opens the fields', async () => {
    const focus = vi.fn();
    const FocusableChips = defineComponent({
      setup(_, { expose }) {
        expose({ focus });
        return () => h('recipient-chips-stub');
      },
    });
    const wrapper = render(
      ['client@example.com'], true, { mode: 'reply', initialSubject: 'Re: Project update' },
      { RecipientChips: FocusableChips },
    );
    await flushPromises();

    const line = wrapper.get('[data-testid="compose-addressing"]');
    expect(line.text()).toContain('client@example.com');
    expect(wrapper.find('recipient-chips-stub').exists()).toBe(false);
    expect(wrapper.find('.compose-subject').exists()).toBe(false);

    await line.trigger('click');
    await flushPromises();
    expect(focus).toHaveBeenCalledTimes(1);
    expect(wrapper.find('[data-testid="compose-addressing"]').exists()).toBe(false);
    expect(wrapper.find('recipient-chips-stub').exists()).toBe(true);
    expect((wrapper.get('.compose-subject').element as HTMLInputElement).value).toBe('Re: Project update');
  });

  it('keeps the fields open for a new message and an invalid reply address', async () => {
    const fresh = render(['client@example.com'], true, { mode: 'new' });
    await flushPromises();
    expect(fresh.find('[data-testid="compose-addressing"]').exists()).toBe(false);

    const broken = render(['not an address'], true, { mode: 'reply' });
    await flushPromises();
    expect(broken.find('[data-testid="compose-addressing"]').exists()).toBe(false);
    expect(broken.find('recipient-chips-stub').exists()).toBe(true);
  });

  it('names all utility actions and advertises the platform send shortcut', async () => {
    const wrapper = render();
    await flushPromises();

    for (const title of ['Attach file', 'Use template', 'Send later…', 'More options']) {
      expect(wrapper.get(`[title="${title}"]`).attributes('aria-label')).toBe(title);
    }
    expect(sendButton(wrapper).attributes('title')).toMatch(/^Send · /);
    expect(sendButton(wrapper).attributes('aria-keyshortcuts')).toMatch(/^(Control|Meta)\+Enter$/);
  });

  it('lets a signature be dropped while its signer is still pending', async () => {
    harness.cryptoMethod = 'smime';
    harness.cryptoSign = true;
    const wrapper = render();
    await flushPromises();
    await wrapper.get('[title="More options"]').trigger('click');

    const sign = wrapper.findAll('label.panel-check').find((label) => label.text() === 'Sign')!.get('input');
    expect(sign.attributes('disabled')).toBeUndefined();
    await sign.setValue(false);
    expect(sign.attributes('disabled')).toBeDefined();
    wrapper.unmount();
    harness.cryptoMethod = 'none';
    harness.cryptoSign = false;
  });

  it('keeps the page header to the title and puts Save beside Send', async () => {
    const wrapper = render(['boss@example.com'], false);
    await flushPromises();

    expect(wrapper.get('.compose-header').findAll('button')).toHaveLength(0);
    const footerLabels = wrapper.get('.footer').findAll('button').map((button) => button.text());
    expect(footerLabels.slice(-3)).toEqual(['Save', 'Send', '']);
    expect(wrapper.get('[title="Attach file"]').text()).toBe('Attach');
    expect(wrapper.get('[title="Send later…"]').attributes('aria-haspopup')).toBe('menu');
    for (const button of wrapper.get('.footer-actions').findAll('button')) {
      expect(button.find('svg').exists()).toBe(true);
    }
  });
});

it.each(['reply', 'forward'] as const)('opens scheduling from the split control in an embedded %s', async (mode) => {
  const wrapper = render(['boss@example.com'], true, { mode });
  await flushPromises();
  const secondary = wrapper.get('.split-button__secondary');
  expect(secondary.attributes('aria-expanded')).toBe('false');
  await secondary.trigger('click');
  expect(secondary.attributes('aria-expanded')).toBe('true');
  const picker = wrapper.getComponent({ name: 'SendLaterMenu' });
  picker.vm.$emit('select', '2026-12-01T09:00:00Z');
  await flushPromises();
  expect(secondary.attributes('aria-expanded')).toBe('false');
  expect(wrapper.get('.split-button__primary').text()).toBe('Schedule');
  expect(wrapper.get('.schedule-info').text()).toContain('Keep Satchel running and online');
  expect(wrapper.find('.split-button__primary circle').exists()).toBe(true);
  await wrapper.get('.schedule-info button').trigger('click');
  expect(sendButton(wrapper).find('svg path').exists()).toBe(true);
  wrapper.unmount();
});

it('ignores a reply-all prefill and blank editor updates without ignoring the sender’s edits', async () => {
  harness.composePlainText = false;
  harness.realEditor = true;
  harness.signatures = [{ id: 'sig-default', name: 'Default' }];
  let finishQuoteLoad!: () => void;
  harness.loadAttachmentsForMessages.mockImplementationOnce(() => new Promise<void>((resolve) => {
    finishQuoteLoad = resolve;
  }));
  harness.getByThread.mockReturnValue([{
    id: 'original', threadId: 'thread-1',
    from: { name: 'Client', email: 'client@example.com' },
    to: [{ name: 'Me', email: 'me@example.com' }],
    cc: [{ name: 'Ada', email: 'ada@example.com' }],
    subject: 'Project update', bodyText: 'Quoted message', bodyLoaded: false,
    timestamp: '2026-10-13T10:00:54Z', isRead: true, attachments: [],
  } satisfies Message]);
  const wrapper = render([], true, { mode: 'reply-all', threadId: 'thread-1', initialBody: '' }, {
    RecipientChips: defineComponent({
      setup(_props, { expose }) {
        expose({ focus: vi.fn() });
        return () => h('div');
      },
    }),
  });
  try {
    await flushPromises();
    const persistence = harness.draftSetup.mock.calls[0]![0];
    expect(persistence.initialized.value).toBe(false);
    finishQuoteLoad();
    await flushPromises();
    expect(persistence.initialized.value).toBe(true);
    const writer = wrapper.getComponent(EditorContent).props('editor') as Editor;
    expect(persistence.buildInput()).toMatchObject({
      cc: ['ada@example.com'], subject: 'Re: Project update', body: expect.stringContaining('Quoted message'),
    });
    expect(persistence.hasMeaningfulContent?.()).toBe(false);

    wrapper.getComponent({ name: 'ComposerSignature' }).vm.$emit('variant-change', 'short');
    await flushPromises();
    expect(persistence.buildInput()?.signatureVariant).toBe('short');
    expect(persistence.hasMeaningfulContent?.()).toBe(false);

    writer.commands.insertContent('<p>&nbsp;</p>');
    await flushPromises();
    expect(persistence.hasMeaningfulContent?.()).toBe(false);

    await wrapper.get('[data-testid=compose-addressing]').trigger('click');
    await wrapper.get<HTMLInputElement>('.compose-subject').setValue('Re: Updated reference');
    expect(persistence.hasMeaningfulContent?.()).toBe(true);
    await wrapper.get<HTMLInputElement>('.compose-subject').setValue('Re: Project update');
    expect(persistence.hasMeaningfulContent?.()).toBe(false);

    writer.commands.insertContent('Actual reply');
    await flushPromises();
    expect(persistence.hasMeaningfulContent?.()).toBe(true);
  } finally { wrapper.unmount(); }
});

describe.each([true, false])('outgoing conversation history, plain text: %s', (plainText) => {
  it.each(['reply', 'reply-all', 'forward'] as const)('includes earlier messages when sending a %s', async (mode) => {
    harness.composePlainText = plainText;
    harness.realEditor = !plainText;
    const messages: Message[] = [
      {
        id: 'original', threadId: 'thread-1',
        from: { name: 'Client', email: 'client@example.com' },
        to: [{ name: 'Me', email: 'me@example.com' }],
        subject: 'Project update', bodyText: 'Preview only', bodyLoaded: false,
        timestamp: '2026-10-13T10:00:54Z', isRead: true, attachments: [],
      },
      {
        id: 'sent', threadId: 'thread-1',
        from: { name: 'Me', email: 'me@example.com' },
        to: [{ name: 'Client', email: 'client@example.com' }],
        subject: 'Re: Project update', bodyText: 'Tuesday works for me.',
        timestamp: '2026-10-13T11:00:00Z', isRead: true, attachments: [],
      },
    ];
    harness.getByThread.mockReturnValue(messages);
    harness.loadAttachmentsForMessages.mockImplementation(async () => {
      harness.getByThread.mockReturnValue([
        { ...messages[0]!, bodyText: 'Can we meet on Tuesday?', bodyLoaded: true },
        messages[1]!,
      ]);
    });
    harness.sendMessage.mockResolvedValue({ status: 'sent', thread_id: 'thread-1', message_id: 'new' });
    const wrapper = render(undefined, true, { mode, threadId: 'thread-1', initialBody: 'Text before loading\n' });
    await flushPromises();

    expect(harness.loadAttachmentsForMessages).toHaveBeenCalledWith('thread-1', ['original']);
    if (plainText) {
      const editor = wrapper.get<HTMLTextAreaElement>('.plain-editor');
      await editor.setValue(`Thanks!\n${editor.element.value}`);
    } else {
      const editor = wrapper.getComponent(EditorContent).props('editor') as Editor;
      expect(editor.state.selection.from).toBe(1);
      editor.commands.insertContent('Thanks!');
      await flushPromises();
    }
    await send(wrapper);

    expect(harness.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      body: expect.stringContaining('Can we meet on Tuesday?'),
    }));
    const payload = harness.sendMessage.mock.calls[0]![0];
    expect(payload.body).toContain('Tuesday works for me.');
    expect(payload.body).not.toMatch(/\d{1,2}:\d{2}:\d{2}/);
    expect(payload.body).toContain('Text before loading');
    expect(payload.body).toContain('client@example.com');
    expect(payload.body).toContain('me@example.com');
    expect(payload.body.startsWith('Thanks!')).toBe(true);
    if (plainText) expect(payload.bodyHtml).toBeNull();
    else {
      expect(payload.bodyHtml).toContain('<blockquote>');
      expect(payload.bodyHtml).toContain('Can we meet on Tuesday?');
      expect(payload.bodyHtml).toContain('Tuesday works for me.');
    }

    const draftInput = harness.draftSetup.mock.calls[0]![0].buildInput()!;
    expect(draftInput.body).toBe(payload.body);
    expect(draftInput.bodyHtml).toBe(payload.bodyHtml);
    wrapper.unmount();

    harness.fetchDraft.mockResolvedValue({
      id: 'saved-reply', account_id: 'account-1', thread_id: 'thread-1',
      to: draftInput.to, cc: draftInput.cc, bcc: draftInput.bcc,
      subject: draftInput.subject, body: draftInput.body, body_html: draftInput.bodyHtml,
      send_options: draftInput.sendOptions,
    });
    const restored = render(undefined, true, {
      mode, threadId: 'thread-1', initialDraftId: 'saved-reply', initialBody: '',
    });
    await flushPromises();
    const restoredDraftInput = harness.draftSetup.mock.calls[1]![0].buildInput()!;
    expect(restoredDraftInput.body).toBe(payload.body);
    expect(restoredDraftInput.bodyHtml).toBe(payload.bodyHtml);
    // A reply's quote waits folded; the folded quote is still sent (above).
    const toggle = restored.find('[data-testid="compose-history-toggle"]');
    if (mode !== 'forward') {
      expect(toggle.attributes('aria-expanded')).toBe('false');
      expect(restored.find('button[title="Remove quoted history from this message"]').exists()).toBe(false);
      await toggle.trigger('click');
    }
    await restored.get('button[title="Remove quoted history from this message"]').trigger('click');
    await flushPromises();
    expect(restored.find('.history-control').exists()).toBe(false);
    await send(restored);
    const restoredPayload = harness.sendMessage.mock.calls[1]![0];
    expect(restoredPayload.body).toContain('Thanks!');
    expect(restoredPayload.body).toContain('Text before loading');
    expect(restoredPayload.body).not.toContain('Can we meet on Tuesday?');
    expect(restoredPayload.body).not.toContain('Tuesday works for me.');
    expect(restoredPayload.bodyHtml ?? '').not.toContain('Can we meet on Tuesday?');
    const afterRemoval = harness.draftSetup.mock.calls[1]![0].buildInput()!;
    expect(afterRemoval.body).toBe(restoredPayload.body);
    expect(afterRemoval.bodyHtml).toBe(restoredPayload.bodyHtml);
    restored.unmount();
  });
});

it('keeps edits to the quoted history when switching between plain text and HTML', async () => {
  harness.composePlainText = false;
  harness.realEditor = true;
  harness.getByThread.mockReturnValue([{
    id: 'original', threadId: 'thread-1',
    from: { name: 'Client', email: 'client@example.com' }, to: [],
    subject: 'Project update', bodyText: 'Original conversation history',
    timestamp: '2026-10-13T10:00:00Z', isRead: true, attachments: [],
  }]);
  harness.sendMessage.mockResolvedValue({ status: 'sent', thread_id: 'thread-1', message_id: 'new' });
  const wrapper = render(undefined, true, { mode: 'reply', threadId: 'thread-1', initialBody: '' });
  await flushPromises();
  await wrapper.get('input[type="checkbox"]').setValue(true);
  await wrapper.get('.plain-editor').setValue('Reply with the history removed');
  await wrapper.get('[data-composer-history] .plain-editor').setValue('');
  await wrapper.get('input[type="checkbox"]').setValue(false);
  expect(wrapper.get('.ProseMirror').text()).toBe('Reply with the history removed');
  await send(wrapper);
  expect(harness.sendMessage.mock.calls[0]![0].body).toBe('Reply with the history removed');
  wrapper.unmount();
});

it('sends a reply from the address the composer shows, also for the primary identity', async () => {
  harness.getByThread.mockReturnValue([{
    id: 'original', threadId: 'thread-1',
    from: { name: 'Client', email: 'client@example.com' }, to: [],
    subject: 'Project update', bodyText: 'Original conversation history',
    timestamp: '2026-10-13T10:00:00Z', isRead: true, attachments: [],
  }]);
  harness.sendMessage.mockResolvedValue({ status: 'sent', thread_id: 'thread-1', message_id: 'new' });
  const wrapper = render(undefined, true, { mode: 'reply', threadId: 'thread-1', initialBody: 'Thanks' });
  await flushPromises();
  await send(wrapper);
  expect(harness.sendMessage.mock.calls[0]![0].fromAddress).toBe('me@example.com');
  wrapper.unmount();
});

/**
 * One rejected side load used to leave `initialized` false for good: no dirty
 * tracking, no autosave, no close guard, and ten minutes of typing gone.
 */
describe('composer setup', () => {
  it.each(['imapUidValidityChanged', 'imapUidValidityMissing'].flatMap(key =>
    ['Drafts', 'offline'].map(folder => [key, folder]),
  ))('shows folder recovery when an imported draft fails with %s in %s', async (key, folder) => {
    harness.fetchDraft.mockRejectedValue({ key: `backend.errors.${key}`, params: { folder } });
    const wrapper = render([], true, { initialDraftId: 'draft-1', initialBody: '' });
    try {
      await flushPromises();
      const error = harness.toastError.mock.calls[0]![0] as string;
      expect(error).toContain(folder);
      expect(error).toMatch(/sync.*folder/i);
      expect(error).not.toContain('[object Object]');
      expect(sendButton(wrapper).attributes('disabled')).toBeDefined();
      expect(harness.draftSetup.mock.calls[0]![0].buildInput()).toBeNull();
    } finally {
      wrapper.unmount();
    }
  });

  it.each([false, true])('points a scheduled draft that changed after queueing to the Outbox (popout %s)', async (popout) => {
    harness.isPopout.mockReturnValue(popout);
    harness.fetchDraft.mockRejectedValue({ key: 'backend.errors.queuedDraftNotRestorable' });
    const wrapper = render([], !popout, { initialDraftId: 'draft-1', initialBody: '' });
    try {
      await flushPromises();
      const [message, options] = harness.toastError.mock.calls[0]! as [string, { action?: { label: string; handler: () => unknown } }?];
      expect(message).toContain('Outbox');
      expect(sendButton(wrapper).attributes('disabled')).toBeDefined();
      if (popout) {
        // A popout has no mailbox to route into; the text names the place.
        expect(options?.action).toBeUndefined();
      } else {
        expect(options?.action?.label).toBe('Outbox');
        await options!.action!.handler();
        // The embedded composer is a modal dialog; left open, it covers the Outbox.
        expect(wrapper.emitted('close')).toHaveLength(1);
        expect(harness.push).toHaveBeenCalledWith({ name: 'outbox' });
      }
    } finally {
      wrapper.unmount();
    }
  });

  it('refuses an unavailable list payload returned as a draft load', async () => {
    harness.fetchDraft.mockResolvedValue({ id: 'draft-1', account_id: 'account-1',
      to: [], cc: [], bcc: [], subject: '', body: '', updated_at: '',
      content_error: JSON.stringify({ key: 'backend.errors.imapUidValidityMissing', params: { folder: 'Work/Drafts' } }),
    });
    const wrapper = render([], true, { initialDraftId: 'draft-1', initialBody: '' });
    try {
      await flushPromises();
      expect(harness.toastError.mock.calls[0]![0]).toContain('Work/Drafts');
      expect(sendButton(wrapper).attributes('disabled')).toBeDefined();
      expect(harness.draftSetup.mock.calls[0]![0].buildInput()).toBeNull();
    } finally {
      wrapper.unmount();
    }
  });

  it('offers setup retry when the template store records a handled load failure', async () => {
    harness.templatesLoad.mockImplementationOnce(async () => { harness.templatesLoadFailed = true; });
    const wrapper = render();
    await flushPromises();
    expect(wrapper.get('.compose-notices').text()).toContain('templates');
    harness.templatesLoadFailed = false;
    await wrapper.get('.compose-notices button').trigger('click');
    await flushPromises();
    expect(harness.templatesLoad).toHaveBeenCalledTimes(2);
    expect(wrapper.find('.compose-notices').exists()).toBe(false);
    wrapper.unmount();
  });

  it('keeps the signing choice of a restored draft but blocks Send while the keys are unreadable', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    harness.signingBlocked.value = true;
    harness.cryptoLoad.mockRejectedValueOnce(new Error('keys unreadable'));
    harness.fetchDraft.mockResolvedValue({
      id: 'draft-1', account_id: 'account-1', to: ['boss@example.com'], cc: [], bcc: [], subject: 'S',
      body: 'Draft body', updated_at: '',
      send_options: { pgp_sign_with_key_id: 'key-1' },
    });
    const wrapper = render([], true, { initialDraftId: 'draft-1', initialBody: '' });
    try {
      await flushPromises();
      expect(sendButton(wrapper).attributes('disabled')).toBeDefined();
      expect(harness.draftSetup.mock.calls.at(-1)![0].buildInput()).toMatchObject({ sendOptions: { pgp_sign_with_key_id: 'key-1' } });
      // The existing retry notice is up until a refresh succeeds.
      expect(wrapper.get('.compose-notices').text()).toContain('certificates and keys');

      harness.signingBlocked.value = false;
      await wrapper.get('.compose-notices button').trigger('click');
      await flushPromises();
      expect(wrapper.find('.compose-notices').exists()).toBe(false);
    } finally {
      wrapper.unmount();
    }
  });

  it('keeps the signing choice of a restored local backup but blocks Send while the keys are unreadable', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    harness.signingBlocked.value = true;
    harness.cryptoLoad.mockRejectedValueOnce(new Error('keys unreadable'));
    composerBackupPersistence.write({
      key: 'signed-backup', draftId: null, savedAt: new Date().toISOString(), aliveAt: 0,
      content: {
        accountId: 'account-1', fromAddress: 'me@example.com', fromName: null,
        threadId: null, replyTo: null, sendOptions: { pgp_sign_with_key_id: 'key-1' },
        to: ['boss@example.com'], cc: [], bcc: [], subject: 'Restored', body: 'Backup body', bodyHtml: null,
        plainText: true, scheduledFor: null, signatureId: null,
        signatureVariant: 'none' as const, signatureOverrideText: null, signatureOverrideHtml: null,
      },
    });
    harness.initialDraftIdentity = null;
    const wrapper = render([], false, { initialBody: '' });
    try {
      await flushPromises();
      await wrapper.findAll('button').find((button) => button.text() === 'Restore')!.trigger('click');
      await flushPromises();
      expect(wrapper.get<HTMLTextAreaElement>('.plain-editor').element.value).toBe('Backup body');
      expect(sendButton(wrapper).attributes('disabled')).toBeDefined();
      expect(harness.draftSetup.mock.calls.at(-1)![0].buildInput()).toMatchObject({ sendOptions: { pgp_sign_with_key_id: 'key-1' } });
    } finally {
      wrapper.unmount();
      localStorage.clear();
    }
  });

  it('offers a retry in the composer itself when the PGP keys cannot be read', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    harness.cryptoLoad.mockRejectedValueOnce(new Error('keys unreadable'));
    const wrapper = render();
    await flushPromises();
    expect(wrapper.get('.compose-notices').text()).toContain('certificates and keys');

    await wrapper.get('.compose-notices button').trigger('click');
    await flushPromises();
    expect(harness.cryptoLoad).toHaveBeenCalledTimes(2);
    expect(wrapper.find('.compose-notices').exists()).toBe(false);
    wrapper.unmount();
  });

  it('keeps autosave and the close guard when a side load fails, and offers a retry', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    harness.templatesLoad.mockRejectedValueOnce(new Error('list_templates timed out'));
    const wrapper = render();
    await flushPromises();

    expect(harness.startAutosave).toHaveBeenCalledTimes(1);
    expect(harness.captureBaseline).toHaveBeenCalledTimes(1);
    const banner = wrapper.get('.compose-notices');
    expect(banner.text()).toContain('Some options could not be loaded');
    expect(banner.text()).toContain('templates');

    await banner.get('button').trigger('click');
    await flushPromises();

    expect(harness.templatesLoad).toHaveBeenCalledTimes(2);
    expect(wrapper.find('.compose-notices').exists()).toBe(false);
  });
});

describe('composer send failure', () => {
  it('announces uncertain delivery without claiming a retry was queued', async () => {
    harness.sendMessage.mockResolvedValue({ status: 'delivery_unknown', thread_id: 'th-1', message_id: 'queued-1' });
    const wrapper = render();
    await flushPromises();
    await send(wrapper);
    expect(harness.toastError).toHaveBeenCalled();
    expect(harness.resume).not.toHaveBeenCalled();
    expect(wrapper.emitted('sent')).toHaveLength(1);
  });

  it('says the message did not go out, in words and in tone', async () => {
    harness.sendMessage.mockRejectedValue(new Error('invalid_grant: token expired'));
    const wrapper = render();
    await flushPromises();

    await send(wrapper);

    const alert = wrapper.get('[role="alert"]');
    expect(alert.classes()).toContain('status--error');
    expect(alert.text()).toContain(
      "This account's sign-in has expired. Please reconnect the account in the settings.",
    );
    expect(alert.text()).not.toContain('invalid_grant');
  });

  it('keeps the raw cause reachable but collapsed', async () => {
    harness.sendMessage.mockRejectedValue(new Error('invalid_grant: token expired'));
    const wrapper = render();
    await flushPromises();

    await send(wrapper);

    expect(wrapper.get('details pre').text()).toBe('invalid_grant: token expired');
  });

  it('shows the cause Rust attached to an unexpected failure', async () => {
    harness.sendMessage.mockRejectedValue(normalizeInvokeError({
      key: 'backend.errors.unexpected',
      params: { message: 'encode send payload: key must be a string' },
    }));
    const wrapper = render();
    await flushPromises();

    await send(wrapper);

    expect(wrapper.get('[role="alert"]').text()).toContain('An unexpected backend error occurred.');
    expect(wrapper.get('details pre').text()).toBe('encode send payload: key must be a string');
  });

  it('raises exactly one toast, which outlives the composer', async () => {
    harness.sendMessage.mockRejectedValue(new Error('invalid_grant: token expired'));
    const wrapper = render();
    await flushPromises();

    await send(wrapper);

    expect(harness.toastError).toHaveBeenCalledTimes(1);
    expect(harness.toastError.mock.calls[0]![0]).toContain("This account's sign-in has expired");
  });

  it('leaves the composer open with the draft and its autosave intact', async () => {
    harness.sendMessage.mockRejectedValue(new Error('invalid_grant: token expired'));
    const wrapper = render();
    await flushPromises();

    await send(wrapper);

    expect(wrapper.find('section.compose').exists()).toBe(true);
    expect(wrapper.get('textarea').element.value).toBe(DRAFT_BODY);
    expect(harness.resume).toHaveBeenCalledTimes(1);
    expect(wrapper.emitted('sent')).toBeUndefined();
  });

  it('stays quiet when the message goes out', async () => {
    harness.sendMessage.mockResolvedValue({
      status: 'sent',
      thread_id: 'thread-1',
      message_id: 'message-1',
    } as BackendSendMessageResult);
    const wrapper = render();
    await flushPromises();

    await send(wrapper);

    expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    expect(harness.toastError).not.toHaveBeenCalled();
    expect(wrapper.emitted('sent')).toHaveLength(1);
  });

  it.each(['sent', 'queued'] as const)('rereads the drafts list once a %s send took the draft', async (status) => {
    harness.sendMessage.mockResolvedValue({
      status,
      thread_id: 'thread-1',
      message_id: 'message-1',
    } as BackendSendMessageResult);
    const wrapper = render();
    await flushPromises();
    expect(harness.draftsLoad).not.toHaveBeenCalled();

    await send(wrapper);

    // Reply on the thread picks its draft from this list; a stale entry
    // would reopen the sent draft and fail with "no longer available".
    expect(harness.draftsLoad).toHaveBeenCalledTimes(1);
  });

  it.each(['embedded', 'page', 'popout'] as const)(
    'finishes a confirmed %s send before mailbox reads settle',
    async (surface) => {
      harness.isPopout.mockReturnValue(surface === 'popout');
      // The standalone route must be able to open a brand-new uncached thread.
      const id = surface === 'page' ? 'new-thread' : 'thread-1';
      harness.sendMessage.mockResolvedValue({ status: 'sent', thread_id: id, message_id: 'message-1' });
      const wrapper = render(['boss@example.com'], surface === 'embedded');
      await flushPromises();

      const pendingRead = new Promise<void>(() => {});
      harness.loadAccounts.mockReturnValue(pendingRead);
      harness.loadThreads.mockReturnValue(pendingRead);
      harness.refreshHead.mockReturnValue(pendingRead);
      harness.refreshThreads.mockReturnValue(pendingRead);
      harness.loadMessages.mockReturnValue(pendingRead);
      harness.refreshMessages.mockReturnValue(pendingRead);

      await send(wrapper);

      expect(wrapper.emitted('sent')).toHaveLength(1);
      expect(harness.loadThreads).not.toHaveBeenCalled();
      if (surface === 'popout') {
        expect(harness.closePopout).toHaveBeenCalledTimes(1);
        expect(harness.refreshHead).not.toHaveBeenCalled();
      } else {
        expect(harness.refreshHead).toHaveBeenCalledTimes(1);
        expect(harness.refreshThreads).toHaveBeenCalledWith([id]);
        expect(harness.refreshMessages).toHaveBeenCalledWith(id);
      }
      if (surface === 'page') {
        expect(harness.push).toHaveBeenCalledWith({ name: 'thread', params: { id } });
      }
      expect(harness.toastError).not.toHaveBeenCalled();
      wrapper.unmount();
    },
  );

  it('keeps an explicit follow-up when closing and revalidates the affected row', async () => {
    const followUpAt = new Date(Date.now() + 24 * 60 * 60_000).toISOString();
    harness.fetchDraft.mockResolvedValue({
      id: 'draft-1',
      account_id: 'account-1',
      thread_id: 'thread-1',
      body: DRAFT_BODY,
      to: ['boss@example.com'],
      send_options: { follow_up_at: followUpAt },
    });
    harness.sendMessage.mockResolvedValue({ status: 'sent', thread_id: 'thread-1', message_id: 'message-1' });
    const wrapper = render([], true, { initialDraftId: 'draft-1', threadId: 'thread-1' });
    await flushPromises();

    harness.refreshThreads.mockReturnValue(new Promise<void>(() => {}));
    await send(wrapper);

    expect(harness.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ followUpAt, threadId: 'thread-1' }));
    expect(wrapper.emitted('sent')).toHaveLength(1);
    expect(harness.refreshThreads).toHaveBeenCalledWith(['thread-1']);
    expect(harness.loadThreads).not.toHaveBeenCalled();
    wrapper.unmount();
  });

  it('leaves the drafts list alone when the send fails', async () => {
    harness.sendMessage.mockRejectedValue(new Error('backend.errors.smtpFailed'));
    const wrapper = render();
    await flushPromises();

    await send(wrapper);

    expect(harness.draftsLoad).not.toHaveBeenCalled();
  });

  it('confirms the send after the docked composer closes', async () => {
    harness.sendMessage.mockResolvedValue({
      status: 'sent',
      thread_id: 'thread-1',
      message_id: 'message-1',
    } as BackendSendMessageResult);
    harness.toastSuccess.mockClear();
    const wrapper = render();
    await flushPromises();

    await send(wrapper);

    // The status line closes with the window; the toast outlives it.
    expect(harness.toastSuccess).toHaveBeenCalledWith('Mail sent.', {});
  });
});

describe('composer send guard', () => {
  it('refuses to send while a chip holds no address', async () => {
    const wrapper = render(['"Buck']);
    await flushPromises();

    expect(sendButton(wrapper).attributes('disabled')).toBeDefined();
    await send(wrapper);
    expect(harness.sendMessage).not.toHaveBeenCalled();
  });

  it('sends once every chip parses as a mailbox', async () => {
    harness.sendMessage.mockResolvedValue({
      status: 'sent',
      thread_id: 'thread-1',
      message_id: 'message-1',
    } as BackendSendMessageResult);
    const wrapper = render(['"Morgan, Alex" <a.morgan@example.com>']);
    await flushPromises();

    expect(sendButton(wrapper).attributes('disabled')).toBeUndefined();
    await send(wrapper);
    expect(harness.sendMessage).toHaveBeenCalledTimes(1);
  });

  it('says why Send is disabled instead of only greying it out', async () => {
    // Not a blank new message: that one moves the focus into the (stubbed) To field.
    const wrapper = render([], true, { mode: 'reply' });
    await flushPromises();

    expect(sendButton(wrapper).attributes('disabled')).toBeDefined();
    const hint = 'Add a recipient under To, Cc or Bcc.';
    expect(wrapper.get('[data-testid="compose-send-wrap"]').attributes('title')).toBe(hint);
    const describedBy = sendButton(wrapper).attributes('aria-describedby');
    expect(wrapper.get(`#${describedBy}`).text()).toBe(hint);
    const secondary = wrapper.get('.split-button__secondary');
    expect(secondary.attributes('disabled')).toBeDefined();
    expect(secondary.attributes('aria-describedby')).toBe(describedBy);
  });

  it('names the invalid address in the hint', async () => {
    const wrapper = render(['"Buck']);
    await flushPromises();
    expect(wrapper.get('[data-testid="compose-send-wrap"]').attributes('title'))
      .toBe('Not a valid email address: "Buck');
  });

  it.each(['cc', 'bcc'] as const)('sends a message addressed through %s alone', async (field) => {
    harness.sendMessage.mockResolvedValue({
      status: 'sent', thread_id: 'thread-1', message_id: 'message-1',
    } as BackendSendMessageResult);
    const address = 'copy@example.com';
    const wrapper = render([], true, field === 'cc'
      ? { mode: 'reply', initialCc: [address] }
      : { mode: 'reply', initialBcc: [address] });
    await flushPromises();

    expect(sendButton(wrapper).attributes('disabled')).toBeUndefined();
    await send(wrapper);
    expect(harness.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ to: [], [field]: [address] }));
  });

  it('sends a message that consists of attachments only', async () => {
    harness.sendMessage.mockResolvedValue({
      status: 'sent', thread_id: 'thread-1', message_id: 'message-1',
    } as BackendSendMessageResult);
    harness.fetchDraft.mockResolvedValue({
      id: 'draft-1', account_id: 'account-1', to: ['boss@example.com'], cc: [], bcc: [],
      subject: 'Scan', body: '', body_html: null,
      attachments: [{ filename: 'scan.pdf', mime_type: 'application/pdf', content_base64: 'JVBERi0=', inline: false }],
    });
    const wrapper = render([], true, { initialDraftId: 'draft-1', initialBody: '' });
    await flushPromises();

    expect(sendButton(wrapper).attributes('disabled')).toBeUndefined();
    await send(wrapper);
    expect(harness.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      body: '',
      attachments: [expect.objectContaining({ filename: 'scan.pdf' })],
    }));
  });

  it.each(['meta', 'ctrl'] as const)('sends with %s+Enter from the subject line', async (modifier) => {
    harness.sendMessage.mockResolvedValue({
      status: 'sent', thread_id: 'thread-1', message_id: 'message-1',
    } as BackendSendMessageResult);
    const wrapper = render();
    await flushPromises();

    await wrapper.get('.compose-subject').trigger(`keydown.${modifier}.enter`);
    await flushPromises();
    expect(harness.sendMessage).toHaveBeenCalledTimes(1);
  });

  it('sends when the recipient field submits', async () => {
    harness.sendMessage.mockResolvedValue({
      status: 'sent', thread_id: 'thread-1', message_id: 'message-1',
    } as BackendSendMessageResult);
    const wrapper = render();
    await flushPromises();

    wrapper.getComponent({ name: 'RecipientChips' }).vm.$emit('submit');
    await flushPromises();
    expect(harness.sendMessage).toHaveBeenCalledTimes(1);
  });

  it('explains a blocked shortcut send in the status line', async () => {
    // Not a blank new message: that one moves the focus into the (stubbed) To field.
    const wrapper = render([], true, { mode: 'reply' });
    await flushPromises();

    await wrapper.get('.compose-subject').trigger('keydown.meta.enter');
    await flushPromises();
    expect(harness.sendMessage).not.toHaveBeenCalled();
    expect(wrapper.get('.status--warning').text()).toBe('Add a recipient under To, Cc or Bcc.');
  });
});

/**
 * `n` followed by an address used to put the address in the message: the
 * editor took the focus whether or not the composer already knew who it was
 * going to.
 */
describe('where a fresh composer starts typing', () => {
  const focusRecipients = vi.fn();

  const RecipientChipsStub = defineComponent({
    name: 'RecipientChips',
    props: { modelValue: { type: Array, default: () => [] }, placeholder: String },
    setup(_props, { expose }) {
      expose({ focus: focusRecipients });
      return () => h('div', { class: 'recipient-chips-stub' });
    },
  });

  function renderWith(initialTo: string[]) {
    return mount(ComposeView, {
      props: { embedded: true, initialTo, initialBody: DRAFT_BODY },
      global: {
        stubs: {
          AttachmentDropZone: true,
          ComposerSignature: true,
          ComposerThreadContext: true,
          RecipientChips: RecipientChipsStub,
          RichTextEditor: true,
          SegmentedControl: true,
          SendLaterMenu: true,
          TemplatePicker: true,
        },
      },
    });
  }

  beforeEach(() => focusRecipients.mockClear());

  it('starts in the To field when there is no recipient yet', async () => {
    renderWith([]);
    await flushPromises();

    expect(focusRecipients).toHaveBeenCalledTimes(1);
  });

  it('leaves the focus to the editor when the recipient is already known', async () => {
    renderWith(['boss@example.com']);
    await flushPromises();

    expect(focusRecipients).not.toHaveBeenCalled();
  });
});

/**
 * A popout used to route itself into a mailbox it had no stores for, and the
 * Undo toast appeared only in the main window.
 */
describe('sending from a popout', () => {
  it('closes the window once the message is sent', async () => {
    harness.isPopout.mockReturnValue(true);
    harness.sendMessage.mockResolvedValue({
      status: 'sent',
      thread_id: 'thread-1',
      message_id: 'message-1',
    } as BackendSendMessageResult);
    const wrapper = render(['boss@example.com'], false);
    await flushPromises();

    await send(wrapper);

    expect(harness.closePopout).toHaveBeenCalledTimes(1);
    expect(harness.push).not.toHaveBeenCalled();
  });

  it('keeps Undo in the popout until the send window has passed', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      harness.isPopout.mockReturnValue(true);
      harness.sendMessage.mockResolvedValue({
        status: 'queued',
        thread_id: 'th-pending-q1',
        message_id: 'queued-q1',
        queued_id: 'q1',
        undo_until: new Date(Date.now() + 5_000).toISOString(),
      } as BackendSendMessageResult);
      const wrapper = render(['boss@example.com'], false);
      await flushPromises();

      await send(wrapper);

      const banner = wrapper.get('.compose-after-send');
      expect(banner.text()).toContain('Sending in 5 seconds');
      expect(banner.text()).toContain('Undo');
      expect(harness.closePopout).not.toHaveBeenCalled();
      expect(harness.push).not.toHaveBeenCalled();

      await vi.advanceTimersByTimeAsync(5_500);
      expect(harness.closePopout).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it('still routes the main window\'s full-page composer as before', async () => {
    harness.sendMessage.mockResolvedValue({
      status: 'sent',
      thread_id: 'thread-1',
      message_id: 'message-1',
    } as BackendSendMessageResult);
    const wrapper = render(['boss@example.com'], false);
    await flushPromises();

    await send(wrapper);

    expect(harness.closePopout).not.toHaveBeenCalled();
    expect(harness.push).toHaveBeenCalledWith({ name: 'thread', params: { id: 'thread-1' } });
  });
});

it('retains HTML composition for an untouched new-message prefill', async () => {
  harness.composePlainText = false;
  harness.realEditor = true;
  harness.sendMessage.mockResolvedValue({ status: 'sent', thread_id: 'new', message_id: 'new' });
  const wrapper = render(undefined, true, { initialBody: 'Prefilled new message', initialBodyHtml: null });
  await flushPromises();
  const draft = harness.draftSetup.mock.calls[0]![0].buildInput()!;
  expect(draft.bodyHtml).toBe('<p style="margin:0">Prefilled new message</p>');
  await send(wrapper);
  expect(harness.sendMessage.mock.calls[0]![0].bodyHtml).toBe(draft.bodyHtml);
  wrapper.unmount();
});

/**
 * Reply, `r`, the draft card and the drafts list all open a saved draft as a
 * new message; only the loaded draft knows it answers something. The thread
 * draft in the mock used to carry neither HTML nor a signature nor the message
 * it answers, so resuming it showed a bare plain-text form headed "New message".
 */
it('resumes the mock thread draft as the reply it was saved as', async () => {
  const { mockDrafts } = await import('@/data/mock');
  const saved = mockDrafts.find((draft) => draft.id === 'dr-offer')!;
  harness.composePlainText = true;
  harness.realEditor = true;
  harness.fetchDraft.mockResolvedValue({ ...saved });
  const wrapper = render([], true, { mode: 'new', initialDraftId: saved.id, initialBody: '' });
  await flushPromises();

  expect(wrapper.emitted('update:mode')).toEqual([['reply']]);
  expect(wrapper.emitted('update:title')?.at(-1)).toEqual(['Re: Staging login 500 after deployment']);
  expect(wrapper.find('textarea.plain-editor').exists()).toBe(false);
  const [writing, history] = wrapper.findAll('.ProseMirror');
  expect(writing!.text()).toBe('Der OAuth-Fix ist auf Staging. Kannst du den Login noch einmal gegenprüfen?');
  expect(wrapper.find('[data-composer-history]').exists()).toBe(true);
  expect(history!.text()).toContain('Users cannot sign in on staging since this morning.');

  const input = harness.draftSetup.mock.calls[0]![0].buildInput()!;
  expect(input.signatureId).toBe('signature-acc-work-0');
  expect(input.sendOptions?.reply_to_message_id).toBe('m-1');
  wrapper.unmount();
});


it.each(['restored', 'tick', 'submit'])('blocks an expired schedule on %s', async (mode) => {
  const restored = mode === 'restored';
  vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
  vi.setSystemTime(new Date('2026-10-29T12:00:00Z'));
  if (restored) harness.fetchDraft.mockResolvedValue({
    id: 'expired', account_id: 'account-1', to: ['boss@example.com'], cc: [], bcc: [],
    subject: 'Expired schedule', body: DRAFT_BODY, scheduled_for: '2026-10-29T11:59:00Z',
  });
  const wrapper = render(undefined, true, restored ? { initialDraftId: 'expired' } : {});
  await flushPromises();
  if (!restored) {
    await wrapper.get('.split-button__secondary').trigger('click');
    await flushPromises();
    wrapper.getComponent({ name: 'SendLaterMenu' }).vm.$emit('select', '2026-10-29T12:01:00Z');
    await flushPromises();
    expect(wrapper.get('.split-button__primary').attributes('disabled')).toBeUndefined();
    if (mode === 'tick') await vi.advanceTimersByTimeAsync(60_000);
    else {
      // Submission must revalidate even between clock updates or after sleep.
      vi.setSystemTime(new Date('2026-10-29T12:01:00Z'));
      wrapper.getComponent({ name: 'RecipientChips' }).vm.$emit('submit');
      await flushPromises();
    }
  }
  expect(wrapper.get('.split-button__primary').attributes('disabled')).toBeDefined();
  expect(wrapper.get('[data-testid="compose-send-wrap"]').attributes('title')).toContain('future');
  wrapper.getComponent({ name: 'RecipientChips' }).vm.$emit('submit');
  await flushPromises();
  expect(harness.sendMessage).not.toHaveBeenCalled();
  const later = wrapper.get('.split-button__secondary');
  expect(later.attributes('disabled')).toBeUndefined();
  await later.trigger('click');
  await flushPromises();
  wrapper.getComponent({ name: 'SendLaterMenu' }).vm.$emit('select', '2026-10-29T13:00:00Z');
  await flushPromises();
  expect(wrapper.get('.split-button__primary').attributes('disabled')).toBeUndefined();
  await wrapper.get('.schedule-info button').trigger('click');
  expect(sendButton(wrapper).attributes('disabled')).toBeUndefined();
  wrapper.unmount();
  vi.useRealTimers();
});

describe('phone composer', () => {
  const focusCc = vi.fn();
  const RecipientChipsStub = defineComponent({
    name: 'RecipientChips',
    props: { modelValue: { type: Array, default: () => [] }, inputId: String, label: String, placeholder: String },
    setup(props, { expose }) {
      expose({ focus: () => { if (props.inputId?.startsWith('compose-cc')) focusCc(); } });
      return () => h('recipient-chips-stub', { 'data-input-id': props.inputId });
    },
  });

  const openSignatureMenu = vi.fn();
  const ComposerSignatureStub = defineComponent({
    name: 'ComposerSignature',
    props: { inline: Boolean },
    setup(props, { expose }) {
      expose({ openMenu: openSignatureMenu });
      return () => h('composer-signature-stub', { 'data-inline': String(props.inline) });
    },
  });

  function renderPhone(props: Partial<InstanceType<typeof ComposeView>['$props']> = {}) {
    const pinia = createPinia();
    setActivePinia(pinia);
    useUiStore().isMobile = true;
    return mount(ComposeView, {
      attachTo: document.body,
      props: { embedded: true, initialTo: ['boss@example.com'], initialBody: DRAFT_BODY, ...props },
      global: {
        plugins: [pinia],
        stubs: {
          AttachmentDropZone: true,
          ComposerSignature: ComposerSignatureStub,
          ComposerThreadContext: true,
          RecipientChips: RecipientChipsStub,
          RichTextEditor: true,
          SegmentedControl: true,
          SendLaterMenu: true,
          TemplatePicker: true,
        },
      },
    });
  }

  function fieldOrder(wrapper: ReturnType<typeof renderPhone>) {
    return wrapper.findAll('select.sender-select, recipient-chips-stub, .compose-subject, .plain-editor')
      .map((field) => field.element.tagName === 'RECIPIENT-CHIPS-STUB'
        ? field.attributes('data-input-id')!.replace(/^compose-(\w+)-.*$/, '$1')
        : field.element.tagName);
  }

  it('scrolls fields and body as one column', async () => {
    const wrapper = renderPhone();
    await flushPromises();

    expect(wrapper.get('.compose').classes()).toContain('compose--phone');
    const column = wrapper.get('[data-testid="compose-scroll"]');
    for (const selector of ['.recipient-row', '.subject-row', '.body', '.plain-editor']) {
      expect(column.find(selector).exists()).toBe(true);
    }
    // Send stays docked below the column, above the keyboard.
    expect(column.find('.footer').exists()).toBe(false);
    wrapper.unmount();
  });

  it('focuses the plain-text editor when tapping the remaining message area', async () => {
    const wrapper = renderPhone();
    try {
      await flushPromises();

      const subject = wrapper.get<HTMLInputElement>('.compose-subject').element;
      const body = wrapper.get('.body');
      const editor = body.get<HTMLTextAreaElement>('.plain-editor').element;
      subject.focus();
      expect(document.activeElement).toBe(subject);

      await body.trigger('click');
      expect(document.activeElement).toBe(editor);
    } finally {
      wrapper.unmount();
    }
  });

  it('shows a restored follow-up time in local time and clears the editable value when removed', async () => {
    const followUp = new Date(2027, 0, 8, 14, 30);
    harness.fetchDraft.mockResolvedValue({
      id: 'draft-1',
      account_id: 'account-1',
      body: DRAFT_BODY,
      to: ['boss@example.com'],
      send_options: { follow_up_at: followUp.toISOString() },
    });
    const wrapper = renderPhone({ initialDraftId: 'draft-1' });
    try {
      await flushPromises();
      const input = wrapper.get<HTMLInputElement>('.follow-input');
      expect(input.element.value).toBe('2027-01-08T14:30');

      await wrapper.get('.schedule-info button').trigger('click');
      expect(input.element.value).toBe('');
    } finally {
      wrapper.unmount();
    }
  });

  it('folds Cc, Bcc and From into one row under To that opens onto Cc', async () => {
    const wrapper = renderPhone();
    await flushPromises();

    const summary = wrapper.get('[data-testid="compose-fold-summary"]');
    expect(summary.text()).toBe('Cc/Bcc, From: me@example.com');
    const fold = wrapper.get('[data-testid="compose-fold"]');
    expect(fold.classes()).toContain('compose-fold--closed');
    expect(fold.attributes('inert')).toBeDefined();
    // Folded, the From picker no longer heads the form.
    expect(fieldOrder(wrapper)).toEqual(['to', 'cc', 'bcc', 'SELECT', 'INPUT', 'TEXTAREA']);
    expect(wrapper.find('.cc-link').exists()).toBe(false);

    await summary.trigger('click');

    expect(focusCc).toHaveBeenCalledTimes(1);
    expect(fold.classes()).not.toContain('compose-fold--closed');
    expect(fold.attributes('inert')).toBeUndefined();
    expect(wrapper.find('[data-testid="compose-fold-summary"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it('shows the rows unfolded when Cc or Bcc already hold recipients', async () => {
    const wrapper = renderPhone({ initialCc: ['copy@example.com'] });
    await flushPromises();

    expect(wrapper.find('[data-testid="compose-fold-summary"]').exists()).toBe(false);
    expect(wrapper.get('[data-testid="compose-fold"]').attributes('inert')).toBeUndefined();
    wrapper.unmount();
  });

  it('writes the signature inline and chooses it from the ⋯ menu', async () => {
    harness.signatures = [{ id: 'sig-default', name: 'Default' }];
    const wrapper = renderPhone();
    await flushPromises();

    expect(wrapper.get('composer-signature-stub').attributes('data-inline')).toBe('true');
    const more = wrapper.get('details.more-settings');
    (more.element as HTMLDetailsElement).open = true;
    const choice = wrapper.get('[data-testid="compose-signature-choice"]');
    expect(choice.text()).toBe('Default');
    expect(more.get('.advanced-panel').element.firstElementChild!.contains(choice.element)).toBe(true);

    await choice.trigger('click');

    expect(openSignatureMenu).toHaveBeenCalledTimes(1);
    expect((more.element as HTMLDetailsElement).open).toBe(false);
    wrapper.unmount();
  });

  it('keeps the desktop form as it was', async () => {
    const wrapper = render(['boss@example.com'], true);
    await flushPromises();

    expect(wrapper.get('.compose').classes()).not.toContain('compose--phone');
    expect(wrapper.find('[data-testid="compose-fold-summary"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="compose-fold"]').exists()).toBe(false);
    expect(wrapper.find('.cc-link').exists()).toBe(true);
    wrapper.unmount();
  });
});

describe('insert my availability', () => {
  const content = { text: "I'm free:\n- Mon: 09:00-10:00", html: "<p>I'm free:</p><ul><li><p>Mon: 09:00-10:00</p></li></ul>" };

  async function openAndInsert(wrapper: ReturnType<typeof render>) {
    await wrapper.get('[data-testid="compose-insert-availability"]').trigger('click');
    await flushPromises();
    await vi.dynamicImportSettled();
    await flushPromises();
    wrapper.findComponent(InsertAvailabilityDialog).vm.$emit('insert', content);
    await flushPromises();
  }

  it('says so when the rich editor cannot take the text', async () => {
    harness.composePlainText = false;
    harness.realEditor = false;
    harness.toastError.mockClear();
    const wrapper = render();
    await flushPromises();
    await openAndInsert(wrapper);
    expect(harness.toastError).toHaveBeenCalledWith('The availability could not be inserted. Click into the message and try again.');
    expect(wrapper.findComponent(InsertAvailabilityDialog).exists()).toBe(false);
  });

  it('puts the text at the caret of a plain-text message', async () => {
    harness.composePlainText = true;
    harness.toastError.mockClear();
    const wrapper = render();
    await flushPromises();
    const area = wrapper.get('textarea.plain-editor');
    (area.element as HTMLTextAreaElement).setSelectionRange(0, 0);
    await openAndInsert(wrapper);
    expect((area.element as HTMLTextAreaElement).value).toContain(`${content.text}\n${DRAFT_BODY}`);
    expect(harness.toastError).not.toHaveBeenCalled();
  });
});


describe('composer-owned chords', () => {
  it('opens the template picker on Cmd+Shift+T and keeps the event from the global handler', async () => {
    const wrapper = render();
    await flushPromises();
    expect(wrapper.findComponent({ name: 'TemplatePicker' }).exists()).toBe(false);

    const subject = wrapper.get('.compose-subject');
    await subject.trigger('keydown', { key: 'T', metaKey: true, shiftKey: true });

    expect(wrapper.findComponent({ name: 'TemplatePicker' }).exists()).toBe(true);
    wrapper.unmount();
  });

  it('does not open the template picker on a plain Cmd+T', async () => {
    const wrapper = render();
    await flushPromises();
    await wrapper.get('.compose-subject').trigger('keydown', { key: 't', metaKey: true });
    expect(wrapper.findComponent({ name: 'TemplatePicker' }).exists()).toBe(false);
    wrapper.unmount();
  });
});
