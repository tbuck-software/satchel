// @vitest-environment jsdom

import { defineAsyncComponent, defineComponent, watch } from 'vue';
import { defineAsyncSurface } from '@/composables/useFocusReturn';
import { mount, flushPromises } from '@vue/test-utils';
import { createPinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import {
  backendMobileNotificationsFrontendReady,
  backendMobileNotificationResponseHandled,
  backendDismissMobileNotifications,
  backendTakePendingShare,
  backendAckPendingShare,
  backendListAccounts,
  backendPendingPermissionStep,
  backendListOpenOauthFlows,
  backendFinishPermissionStep,
  backendTakePendingNotificationThread,
  backendConsumePendingMobileNotification,
  backendNotificationReplyTarget,
  backendListContacts,
  backendImportIcsPath,
  backendTakePendingOpenWith,
  backendListTemplates,
  backendListSmartFolders,
  backendListThreads,
  backendListTopics,
  backendListOutbox,
  backendRunImapSync,
  backendSetUiStrings,
  backendUndoOutboxSend,
  backendAcknowledgeDraftFlush,
  backendSyncGroupware,
  backendTransitionThreads,
  backendGetThread,
} from '@/services/backend';
import { useAppBootstrap, useComposeWindowBootstrap } from '@/bootstrap';
import { NOTIFICATION_RETRY_DELAY_MS } from '@/mobile/iosNotificationResponses';
import ComposerHost from '@/components/mail/ComposerHost.vue';
import type { Thread } from '@/types/mail';
import { useSettingsStore } from '@/stores/settings';
import { useUiStore } from '@/stores/ui';
import { useToast } from '@/composables/useToast';
import { BackendError } from '@/utils/backendErrors';
import { useThreadsStore } from '@/stores/threads';
import * as threadActionModule from '@/composables/useThreadActions';
import { useComposerStore, type ComposerReplaceOutcome } from '@/stores/composer';
import { nativeReceipts } from '@/mobile/nativeReceipts';
import { useConnectionStore } from '@/stores/connection';
import { useOutboxStore } from '@/stores/outbox';
import { useConfirm } from '@/composables/useConfirm';
import { answerConfirms } from '@/test/dialogs';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { emit, listen } from '@tauri-apps/api/event';
import { onAction, registerActionTypes } from '@tauri-apps/plugin-notification';
import { getCurrent, onOpenUrl } from '@tauri-apps/plugin-deep-link';

// Idle prefetch only loads chunks; left running, its dynamic imports can land
// after the file's environment is torn down (EnvironmentTeardownError).
vi.mock('@/utils/idleWork', () => ({ scheduleIdleWork: () => () => {} }));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async () => () => {}),
  emit: vi.fn(async () => {}),
}));

/** Whether the chunk with the notification actions can load. */
const actionsChunk = vi.hoisted(() => ({ missing: false }));
vi.mock('@/mobile/notificationActions', async (importOriginal) => {
  if (actionsChunk.missing) throw new Error('chunk missing');
  return importOriginal();
});

const draftFlush = vi.hoisted(() => ({ result: true }));

/** The form the real ComposerHost talks to when a notification replaces its draft. */
const composeForm = vi.hoisted(() => ({
  persistDraft: vi.fn(async (): Promise<string | null> => null),
  shouldConfirmClose: vi.fn(() => false),
  closeWithoutSaving: vi.fn(async () => {}),
  currentDraftId: vi.fn((): string | null => null),
  hasSavedDraft: vi.fn(() => false),
  draftConflict: vi.fn(() => false),
  confirmLeaveAfterConflict: vi.fn(async () => false),
  /** The real form reports the request stored once its recovery copy is written. */
  storesAtOnce: true,
  reportStored: () => {},
}));

vi.mock('@/views/ComposeView.vue', () => ({
  default: {
    props: ['initialSourceId'],
    emits: ['stored'],
    setup(props: { initialSourceId: string | null }, { expose, emit }: {
      expose: (handle: unknown) => void;
      emit: (event: 'stored', sourceId: string | null) => void;
    }) {
      expose(composeForm);
      composeForm.reportStored = () => emit('stored', props.initialSourceId);
      if (composeForm.storesAtOnce) composeForm.reportStored();
      return () => undefined;
    },
  },
}));

vi.mock('@/composables/useComposerDraftPersistence', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/composables/useComposerDraftPersistence')>()),
  flushOpenComposerDrafts: vi.fn(async () => draftFlush.result),
}));

vi.mock('@tauri-apps/plugin-deep-link', () => ({
  onOpenUrl: vi.fn(async () => () => {}),
  getCurrent: vi.fn(async () => null),
}));

vi.mock('@tauri-apps/plugin-notification', () => ({
  onAction: vi.fn(async () => ({ unregister: async () => {} })),
  registerActionTypes: vi.fn(async () => {}),
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => 'granted'),
  sendNotification: vi.fn(),
}));

vi.mock('@/services/backend', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/services/backend')>();
  const resolving = <T>(value: T) => vi.fn(async () => value);
  return {
    ...actual,
    backendCommandsAvailable: () => true,
    backendDismissMobileNotifications: resolving(undefined),
    backendSupportsNativeCommands: () => true,
    backendSetUiStrings: resolving(undefined),
    backendAcknowledgeDraftFlush: resolving(undefined),
    backendRunImapSync: resolving({
      accounts_synced: 0,
      accounts_failed: 0,
      folders_synced: 0,
      messages_synced: 0,
      backfill_pending_accounts: 0,
      backfill_remaining_messages: 0,
      backfill_total_messages: 0,
      failures: [],
    }),
    backendListThreads: resolving({ threads: [], next_cursor: null, has_more: false }),
    backendGetThread: vi.fn(async () => { throw new Error(JSON.stringify({ key: 'backend.errors.threadNotFound' })); }),
    backendListCachedThreads: resolving(null),
    backendListSmartInboxSummary: resolving(null),
    backendListContacts: resolving([]),
    backendListTemplates: resolving([]),
    backendListTopics: resolving([]),
    backendListAccounts: resolving([]),
    backendGetSourceCapabilities: resolving({}),
    backendListMailboxes: resolving([]),
    backendListProviderLabels: resolving([]),
    backendListAliases: resolving([]),
    backendListSignatures: resolving([]),
    backendListSignatureAssignments: resolving([]),
    backendListSignatureSuggestions: resolving([]),
    backendListSmartFolders: resolving([]),
    backendListDrafts: resolving([]),
    backendListInvites: resolving([]),
    backendListCalendarEvents: resolving([]),
    backendListCalendarSources: resolving([]),
    backendListOutbox: resolving([]),
    backendListFailedSyncActions: resolving([]),
    backendUndoOutboxSend: resolving({ id: 'restored-draft' }),
    backendListFollowUps: resolving([]),
    backendCurrentConnectionState: resolving({
      online: true,
      syncing: false,
      last_sync_at: null,
      pending_outbox: 0,
      pending_sends: 0,
      failed_outbox: 0,
      failed_sends: 0,
      failed_remote_mutations: 0,
    }),
    backendGetNotificationPreferences: resolving({ enabled: false }),
    backendSetBackgroundSync: resolving(undefined),
    backendConsumePendingMobileNotification: resolving({ threadId: null, actionId: null }),
    backendTakePendingShare: vi.fn(async () => null),
    backendAckPendingShare: resolving(undefined),
    backendNotificationReplyTarget: resolving({ thread_id: 't', message_id: null as string | null, action: 'reply' }),
    backendMobileNotificationsFrontendReady: vi.fn(async (id: number | null) => id ?? 1),
    backendMobileNotificationResponseHandled: resolving(undefined),
    backendPendingCrashReports: resolving([]),
    backendPendingPermissionStep: resolving(null),
    backendListOpenOauthFlows: resolving([]),
    backendFinishPermissionStep: resolving(undefined),
    backendRuntimeCapabilities: resolving({ platform: 'ios', mobile: true }),
    backendTakePendingOpenWith: resolving([]),
    backendTakePendingNotificationThread: resolving(null),
    backendImportIcsPath: resolving(null),
    backendSyncGroupware: resolving({}),
    backendTransitionThreads: vi.fn(async (input: { threads: { thread_id: string }[] }) => ({
      applied: input.threads.map(entry => entry.thread_id),
      failed: [],
    })),
  };
});

function inboxThread(id: string): Thread {
  return {
    id,
    accountId: 'account',
    subject: 'Subject',
    participants: [{ name: 'Sender', email: 'sender@example.com' }],
    snippet: 'Preview',
    lastMessageAt: '2026-10-30T08:00:00.000Z',
    lastMessageAtMs: Date.parse('2026-10-30T08:00:00.000Z'),
    messageCount: 1,
    unreadCount: 1,
    hasAttachments: false,
    workflowState: 'inbox',
    priority: 0,
    isStarred: false,
    hasInvite: false,
    mailboxNames: ['INBOX'],
  };
}

const router = createRouter({
  history: createMemoryHistory(),
  routes: [
    { path: '/inbox', name: 'inbox', component: { template: '<div />' } },
    { path: '/thread/:id', name: 'thread', component: { template: '<div />' } },
    { path: '/compose', name: 'compose', component: { template: '<div />' } },
    { path: '/outbox', name: 'outbox', component: { template: '<div />' } },
    { path: '/chats', name: 'chats', component: { template: '<div />' } },
  ],
});

const REPLY_WAITING = 'Your reply from the notification is kept. Satchel offers it again once the open dialog or draft is closed.';
const REPLY_WAITS_FOR_RETRY = 'A reply from a notification could not be opened. Satchel keeps it until you try again.';
const ACTION_FAILED = 'The action from the notification could not be completed. Try it again in Satchel.';
const SAVE_FAILED_STAYS_OPEN = 'The draft could not be saved. The composer stays open.';

/** A reply typed into the notification of `${id}-thread`, as native routes it. */
function notificationReply(id: string, text: string) {
  return { type: 'notification-tap', threadId: `${id}-thread`, actionId: 'satchel.reply', inputValue: text };
}

/** The list loads a popout has no business starting. */
const listLoads = () => [
  vi.mocked(backendListThreads),
  vi.mocked(backendListContacts),
  vi.mocked(backendListTemplates),
  vi.mocked(backendListTopics),
];

const mounted: ReturnType<typeof mount>[] = [];
/** Stands in for a mounted composer where a test brings its own replace guard. */
function storeOnOpen(composer: ReturnType<typeof useComposerStore>) {
  watch(() => composer.instance, () => composer.markStored(composer.request?.sourceId), { flush: 'sync' });
}
function boot(entry: () => void, pinia = createPinia()) {
  const wrapper = mount(defineComponent({ setup: () => entry(), template: '<div />' }), {
    global: { plugins: [pinia, router] },
  });
  mounted.push(wrapper);
  return wrapper;
}

/**
 * The native route gate as the frontend sees it: a response stays until its
 * ACK, and each newly activated lease is handed every response it has not had.
 * Nothing is delivered again without a new lease.
 */
function nativeRouteGate() {
  let generation = 0;
  let active = false;
  let activations = 0;
  const retained: { responseId: string; route: Record<string, unknown>; deliveredTo: number }[] = [];
  const deliveries: Promise<unknown>[] = [];
  const callback = () => vi.mocked(listen).mock.calls.filter(([name]) => name === 'mobile:notification-route').at(-1)![1];
  function drain() {
    for (const response of retained) {
      if (!active) return;
      if (response.deliveredTo === generation) continue;
      response.deliveredTo = generation;
      deliveries.push(Promise.resolve(callback()({ payload: {
        ...response.route, responseId: response.responseId, listenerId: generation,
      } } as never)));
    }
  }
  vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id, ready) => {
    if (id === null) {
      generation += 1;
      active = false;
      return generation;
    }
    if (id !== generation) return id;
    if (ready) activations += 1;
    else generation += 1;
    active = ready;
    drain();
    return id;
  });
  vi.mocked(backendMobileNotificationResponseHandled).mockImplementation(async (responseId) => {
    const index = retained.findIndex(response => response.responseId === responseId);
    if (index >= 0) retained.splice(index, 1);
  });
  return {
    respond(responseId: string, route: Record<string, unknown>) {
      retained.push({ responseId, route, deliveredTo: 0 });
      drain();
    },
    retained: () => retained.map(response => response.responseId),
    activations: () => activations,
    settled: async () => {
      for (let seen = -1; seen !== deliveries.length;) {
        seen = deliveries.length;
        await Promise.all(deliveries);
        await flushPromises();
      }
    },
  };
}

describe('bootstrap entries', () => {
  beforeEach(async () => {
    vi.clearAllMocks();
    vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id) => id ?? 1);
    vi.mocked(backendMobileNotificationResponseHandled).mockImplementation(async () => {});
    vi.mocked(listen).mockImplementation(async () => () => {});
    useToast().clear();
    localStorage.removeItem('satchel.composer.nativeSources.v1');
    vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await router.push('/inbox');
    await router.isReady();
  });

  afterEach(() => {
    for (const wrapper of mounted.splice(0)) wrapper.unmount();
    useConfirm().answer(false);
    composeForm.storesAtOnce = true;
    composeForm.shouldConfirmClose.mockReset().mockReturnValue(false);
    composeForm.persistDraft.mockReset().mockResolvedValue(null);
    composeForm.currentDraftId.mockReset().mockReturnValue(null);
    useToast().clear();
    vi.restoreAllMocks();
  });

  // First in the file: a module that has loaded once cannot be made to fail.
  it('leaves a cold-start tap with native while its handling cannot load', async () => {
    actionsChunk.missing = true;
    onTestFinished(() => {
      actionsChunk.missing = false;
    });
    vi.mocked(backendConsumePendingMobileNotification).mockResolvedValueOnce({ threadId: 'cold', actionId: null });
    boot(useAppBootstrap);
    await vi.waitFor(() => expect(console.warn).toHaveBeenCalledWith('pending mobile notification action failed', expect.anything()));
    expect(backendConsumePendingMobileNotification).not.toHaveBeenCalled();

    actionsChunk.missing = false;
    const navigation = vi.mocked(listen).mock.calls.find(([name]) => name === 'mobile:notification-navigation')![1];
    await navigation({} as never);
    await vi.waitFor(() => expect(router.currentRoute.value.params.id).toBe('cold'));
    expect(backendConsumePendingMobileNotification).toHaveBeenCalledOnce();
  });

  it('runs the mailbox loads and the auto sync from the application entry', async () => {
    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    await flushPromises();

    await vi.waitFor(() => expect(backendRunImapSync).toHaveBeenCalled());
    for (const load of listLoads()) expect(load).toHaveBeenCalled();

    wrapper.unmount();
  });

  describe('the setup wizard after a restart', () => {
    const account = { id: 'account', email: 'a@example.test', display_name: 'A', provider: 'gmail', dismissed_permissions: [] } as never;
    const step = { state: 'flow', account_id: 'account', selected: [], offered: [] };
    const openFlow = { state: 'first', account_id: 'account', provider: 'gmail', permission_step: false };

    async function start(onboardingComplete: boolean) {
      const pinia = createPinia();
      const settings = useSettingsStore(pinia);
      if (onboardingComplete) settings.completeOnboarding();
      else settings.resetOnboarding();
      boot(useAppBootstrap, pinia);
      await vi.waitFor(() => expect(backendRunImapSync).toHaveBeenCalled());
      await flushPromises();
      return { settings, ui: useUiStore(pinia) };
    }

    beforeEach(() => {
      vi.mocked(backendListAccounts).mockResolvedValue([account]);
      vi.mocked(backendPendingPermissionStep).mockResolvedValue(null);
      vi.mocked(backendListOpenOauthFlows).mockResolvedValue([]);
    });
    afterEach(() => {
      vi.mocked(backendListAccounts).mockResolvedValue([]);
      vi.mocked(backendPendingPermissionStep).mockResolvedValue(null);
      vi.mocked(backendListOpenOauthFlows).mockResolvedValue([]);
    });

    it('leaves first-run onboarding open while an optional consent waits to be shown', async () => {
      vi.mocked(backendPendingPermissionStep).mockResolvedValue(step);
      expect((await start(false)).settings.onboardingComplete).toBe(false);
    });

    it('leaves first-run onboarding open while the first sign-in is still open', async () => {
      vi.mocked(backendListOpenOauthFlows).mockResolvedValue([openFlow as never]);
      expect((await start(false)).settings.onboardingComplete).toBe(false);
    });

    it('completes onboarding for an account with nothing left to show', async () => {
      vi.mocked(backendListOpenOauthFlows).mockResolvedValue([{ ...openFlow, permission_step: true } as never]);
      expect((await start(false)).settings.onboardingComplete).toBe(true);
    });

    it('does not take a failed lookup for an empty one', async () => {
      vi.mocked(backendPendingPermissionStep).mockRejectedValue(new Error('locked'));
      expect((await start(false)).settings.onboardingComplete).toBe(false);
    });

    it('reopens the wizard for a consent that outlived a completed onboarding', async () => {
      vi.mocked(backendPendingPermissionStep).mockResolvedValue(step);
      const { ui } = await start(true);
      expect(ui.accountSetupOpen).toBe(true);
      expect(backendListOpenOauthFlows).not.toHaveBeenCalled();
    });

    it('stays out of the way once nothing is waiting', async () => {
      expect((await start(true)).ui.accountSetupOpen).toBe(false);
    });

    it('clears a record whose account is gone instead of opening the wizard', async () => {
      vi.mocked(backendPendingPermissionStep).mockResolvedValue({ ...step, account_id: 'gone' });
      const { settings, ui } = await start(false);
      expect(settings.onboardingComplete).toBe(true);
      expect(ui.accountSetupOpen).toBe(false);
      expect(backendFinishPermissionStep).toHaveBeenCalledExactlyOnceWith('gone', 'flow');
    });
  });

  it('retries a failed mail sync from the connection banner by syncing', async () => {
    const folderFailure = '{"key":"backend.errors.folderSyncFailed","params":{"account":"me@example.com","folder":"SPAM","message":"gone"}}';
    const clean = await backendRunImapSync();
    vi.mocked(backendRunImapSync).mockResolvedValueOnce({ ...clean, accounts_failed: 1, failures: [folderFailure] });
    const wrapper = boot(useAppBootstrap);
    const connection = useConnectionStore();
    await vi.waitFor(() => expect(connection.syncFailures).toEqual([folderFailure]));
    const runs = vi.mocked(backendRunImapSync).mock.calls.length;

    connection.requestRetry();

    // The banner's retry reaches the sync itself; the clean run clears it at
    // once instead of at the next automatic run, minutes later.
    await vi.waitFor(() => {
      expect(vi.mocked(backendRunImapSync).mock.calls.length).toBe(runs + 1);
      expect(connection.backendErrorFor('sync')).toBeNull();
      expect(connection.syncFailures).toEqual([]);
      expect(connection.retrying).toBe(false);
    });
    wrapper.unmount();
  });

  it('retries failed templates and smart folders from the connection banner', async () => {
    vi.mocked(backendListTemplates).mockRejectedValueOnce(new Error('template list offline'));
    vi.mocked(backendListSmartFolders).mockRejectedValueOnce(new Error('folder list offline'));
    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    await flushPromises();
    const connection = useConnectionStore();
    await vi.waitFor(() => {
      expect(connection.backendErrorFor('templates')).toBe('template list offline');
      expect(connection.backendErrorFor('smartFolders')).toBe('folder list offline');
    });
    connection.requestRetry();
    await vi.waitFor(() => {
      expect(backendListTemplates).toHaveBeenCalledTimes(2);
      expect(backendListSmartFolders).toHaveBeenCalledTimes(2);
      expect(connection.backendErrorFor('templates')).toBeNull();
      expect(connection.backendErrorFor('smartFolders')).toBeNull();
      expect(connection.retrying).toBe(false);
    });
    wrapper.unmount();
  });

  it('registers critical listeners before a slow core load and replays buffered events', async () => {
    let release!: (value: never[]) => void;
    vi.mocked(backendListAccounts).mockReturnValueOnce(new Promise(resolve => { release = resolve; }));
    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    await vi.waitFor(() => expect(vi.mocked(listen).mock.calls.some(([event]) => event === 'account:auth-required')).toBe(true));
    const callback = (name: string) => vi.mocked(listen).mock.calls.find(([event]) => event === name)![1];
    for (const name of ['mail:focus-thread', 'tray:navigate', 'outbox:undo-window', 'account:auth-required']) {
      expect(vi.mocked(listen).mock.calls.some(([event]) => event === name)).toBe(true);
    }
    callback('mail:focus-thread')({ payload: { thread_id: 'launch-thread', message_id: null, action: 'open' } } as never);
    callback('tray:navigate')({ payload: { destination: 'compose' } } as never);
    callback('outbox:undo-window')({ payload: { queued_id: 'queued', undo_seconds: 10 } } as never);
    callback('account:auth-required')({ payload: { account_id: 'account' } } as never);
    expect(router.currentRoute.value.name).toBe('inbox');
    expect(useToast().state.toasts.some(item => item.action?.present === 'fab')).toBe(false);
    release([]);
    await flushPromises();
    await flushPromises();
    await vi.waitFor(() => expect(router.currentRoute.value.params.id).toBe('launch-thread'));
    expect(useToast().state.toasts.some(item => item.action?.present === 'fab')).toBe(true);
    expect(backendListAccounts).toHaveBeenCalledTimes(2);
    expect(useComposerStore().isOpen).toBe(true);
    wrapper.unmount();
    useToast().clear();
  });

  it('opens the reply composer for exactly the announced message, with no text', async () => {
    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    await vi.waitFor(() => expect(vi.mocked(listen).mock.calls.some(([event]) => event === 'mail:focus-thread')).toBe(true));
    expect(vi.mocked(listen).mock.calls.some(([event]) => event === 'mail:reply-fallback')).toBe(false);
    const callback = vi.mocked(listen).mock.calls.find(([event]) => event === 'mail:focus-thread')![1];
    callback({ payload: { thread_id: 'reply-thread', message_id: 'm-7', action: 'reply' } } as never);
    await vi.waitFor(() => expect(router.currentRoute.value.params.id).toBe('reply-thread'));
    await vi.waitFor(() => expect(useComposerStore().isOpen).toBe(true));
    expect(useComposerStore().request).toMatchObject({ mode: 'reply', replyToMessageId: 'm-7' });
    expect(useComposerStore().request?.body ?? '').toBe('');
    wrapper.unmount();
  });

  it('keeps the reply action and message through a cold-start click', async () => {
    vi.mocked(backendTakePendingNotificationThread).mockResolvedValueOnce({
      thread_id: 'cold-reply', message_id: 'm-9', action: 'reply',
    });
    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    await vi.waitFor(() => expect(router.currentRoute.value.params.id).toBe('cold-reply'));
    await vi.waitFor(() => expect(useComposerStore().request).toMatchObject({ mode: 'reply', replyToMessageId: 'm-9' }));
    wrapper.unmount();
  });

  it('sends a chat banner to the chat conversation, and a plain click to the thread', async () => {
    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    await vi.waitFor(() => expect(vi.mocked(listen).mock.calls.some(([event]) => event === 'mail:focus-thread')).toBe(true));
    const callback = vi.mocked(listen).mock.calls.find(([event]) => event === 'mail:focus-thread')![1];
    callback({ payload: { thread_id: 'chat-1', message_id: null, action: 'chat' } } as never);
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('chats'));
    expect(router.currentRoute.value.query.thread).toBe('chat-1');
    callback({ payload: { thread_id: 'plain-1', message_id: null, action: 'open' } } as never);
    await vi.waitFor(() => expect(router.currentRoute.value.params.id).toBe('plain-1'));
    expect(useComposerStore().request).toBeNull();
    wrapper.unmount();
  });

  // Android's Reply button (any version) after a cold start.
  it.each([
    { chat: true, action: 'chat' as const },
    { chat: false, action: 'reply' as const },
  ])('carries an Android Reply through a cold start (chat: $chat)', async ({ chat, action }) => {
    vi.mocked(backendConsumePendingMobileNotification).mockResolvedValueOnce({
      threadId: 'cold-chat', actionId: 'satchel.reply', messageId: 'm-1', chat,
    });
    vi.mocked(backendNotificationReplyTarget).mockResolvedValueOnce({
      thread_id: 'cold-chat', message_id: chat ? null : 'm-1', action,
    });
    const wrapper = boot(useAppBootstrap);
    await vi.waitFor(() => expect(backendNotificationReplyTarget).toHaveBeenCalledWith('cold-chat', 'm-1', chat, ''));
    if (chat) {
      await vi.waitFor(() => expect(['chats', 'thread']).toContain(router.currentRoute.value.name));
      await flushPromises();
      expect(useComposerStore().request).toBeNull();
    } else {
      await vi.waitFor(() => expect(useComposerStore().request).toMatchObject({ mode: 'reply', replyToMessageId: 'm-1' }));
    }
    wrapper.unmount();
  });

  it('opens no mail composer while a Reply may be a chat', async () => {
    vi.mocked(backendConsumePendingMobileNotification).mockResolvedValueOnce({
      threadId: 'unsure', actionId: 'satchel.reply',
    });
    vi.mocked(backendNotificationReplyTarget).mockRejectedValueOnce(new Error('database is locked'));
    const wrapper = boot(useAppBootstrap);
    await vi.waitFor(() => expect(router.currentRoute.value.params.id).toBe('unsure'));
    await flushPromises();
    expect(useComposerStore().request).toBeNull();
    wrapper.unmount();
  });

  it('opens the notification retained by the native cold-start catch-up', async () => {
    vi.mocked(backendTakePendingNotificationThread).mockResolvedValueOnce({
      thread_id: 'cold-start', message_id: null, action: 'open',
    });
    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    await flushPromises();
    await vi.waitFor(() => expect(router.currentRoute.value.params.id).toBe('cold-start'));
    wrapper.unmount();
  });

  it.each(['tap', 'satchel.read', 'satchel.archive', 'satchel.reply'].flatMap(actionId =>
    ['cold', 'warm'].map(lifecycle => ({ actionId, lifecycle })),
  ))(
    'delivers the $lifecycle iOS action $actionId once through the registered listener', async ({ actionId, lifecycle }) => {
      const pinia = createPinia();
      const ensure = vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue(undefined as never);
      const realActions = threadActionModule.useThreadActions;
      const read = vi.fn(async () => true);
      const archive = vi.fn(async () => true);
      vi.spyOn(threadActionModule, 'useThreadActions').mockImplementation(() => ({
        ...realActions(), setRead: read, archive,
      }));
      storeOnOpen(useComposerStore(pinia));
      const open = vi.spyOn(useComposerStore(pinia), 'openWithOutcome');
      const push = vi.spyOn(router, 'push');
      const deliver = async () => {
        const registration = vi.mocked(listen).mock.calls.find(([event]) => event === 'mobile:notification-route');
        expect(registration).toBeDefined();
        await registration![1]({ payload: {
          listenerId: 1, type: 'notification-tap', threadId: 'ios-thread', actionId, inputValue: '  reply text  ', responseId: 'ios-response',
        } } as never);
      };
      vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id, ready) => {
        if (ready && lifecycle === 'cold') await deliver();
        return id ?? 1;
      });
      const wrapper = boot(useAppBootstrap, pinia);
      await flushPromises();
      await flushPromises();
      if (lifecycle === 'warm') {
        await deliver();
        await flushPromises();
      }
      // Pinned iOS plugin actionPerformed has no extra. Even if received, it
      // must not duplicate the native mail route/action.
      const pluginListener = vi.mocked(onAction).mock.calls.at(-1)![0];
      pluginListener({ actionId, inputValue: '  reply text  ', notification: {
        id: 1, title: 'Mail', body: 'Preview', actionTypeId: 'satchel.mail', sound: '',
      } } as never);
      await flushPromises();
      if (actionId === 'satchel.read') expect(read).toHaveBeenCalledExactlyOnceWith(['ios-thread'], true);
      else if (actionId === 'satchel.archive') expect(archive).toHaveBeenCalledExactlyOnceWith(['ios-thread']);
      else expect(router.currentRoute.value.params.id).toBe('ios-thread');
      const navigations = push.mock.calls.filter(([route]) => typeof route === 'object' && 'name' in route && route.name === 'thread');
      expect(navigations).toHaveLength(actionId === 'tap' || actionId === 'satchel.reply' ? 1 : 0);
      expect(read).toHaveBeenCalledTimes(actionId === 'satchel.read' ? 1 : 0);
      expect(archive).toHaveBeenCalledTimes(actionId === 'satchel.archive' ? 1 : 0);
      if (actionId === 'satchel.reply') {
        expect(open).toHaveBeenCalledExactlyOnceWith({
          mode: 'reply', threadId: 'ios-thread', body: 'reply text', unsavedContent: true, sourceId: 'ios-response',
        });
      } else expect(open).not.toHaveBeenCalled();
      expect(ensure).toHaveBeenCalledTimes(actionId === 'tap' ? 0 : 1);
      expect(backendMobileNotificationResponseHandled).toHaveBeenCalledExactlyOnceWith('ios-response');
      // The ACK is a typed command now; a raw event escaped the manifest and its errors.
      expect(emit).not.toHaveBeenCalledWith('mobile:notification-response-handled', expect.anything());
      wrapper.unmount();
    },
  );

  it('acknowledges an iOS background action only after its mutation settles', async () => {
    const pinia = createPinia();
    vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue(undefined as never);
    let finish!: (result: boolean) => void;
    const read = vi.fn(() => new Promise<boolean>(resolve => { finish = resolve; }));
    const realActions = threadActionModule.useThreadActions;
    vi.spyOn(threadActionModule, 'useThreadActions').mockImplementation(() => ({ ...realActions(), setRead: read }));
    const wrapper = boot(useAppBootstrap, pinia);
    await flushPromises();
    const registration = vi.mocked(listen).mock.calls.find(([event]) => event === 'mobile:notification-route')!;
    const pending = registration[1]({ payload: {
      listenerId: 1, type: 'notification-tap', threadId: 'ios-thread', actionId: 'satchel.read', responseId: 'background-response',
    } } as never);
    await vi.waitFor(() => expect(read).toHaveBeenCalledOnce());
    expect(backendMobileNotificationResponseHandled).not.toHaveBeenCalled();
    finish(true);
    await pending;
    expect(backendMobileNotificationResponseHandled).toHaveBeenCalledExactlyOnceWith('background-response');
    wrapper.unmount();
  });

  it('treats an external mailto link as a prefill nobody has to rescue', async () => {
    const pinia = createPinia();
    const wrapper = boot(useAppBootstrap, pinia);
    await flushPromises();
    const composer = useComposerStore(pinia);
    onTestFinished(() => { vi.mocked(getCurrent).mockResolvedValue(null); });
    const follow = async (url: string) => {
      // The handler takes only a URL the platform confirms.
      vi.mocked(getCurrent).mockResolvedValue([url]);
      for (const [listener] of vi.mocked(onOpenUrl).mock.calls) listener([url]);
      await flushPromises();
    };

    await follow('mailto:mara@example.com?subject=Hallo&body=Text');
    expect(composer.request).toMatchObject({ to: ['mara@example.com'], subject: 'Hallo', body: 'Text' });
    expect(composer.request).not.toHaveProperty('unsavedContent');
    // Escape while the composer is still loading drops it.
    expect(composer.cancelPending()).toBe(true);

    await follow('mailto:ben@example.com?subject=Again');
    const host = mount(ComposerHost, { global: { plugins: [pinia, router] }, attachTo: document.body });
    await flushPromises();
    useUiStore(pinia).dismissTopmostOverlay();
    await flushPromises();
    expect(composeForm.closeWithoutSaving).toHaveBeenCalledOnce();
    expect(composeForm.persistDraft).not.toHaveBeenCalled();
    expect(composer.isOpen).toBe(false);
    host.unmount();
    wrapper.unmount();
  });

  it('starts no sync and loads no lists from the composer window entry', async () => {
    const wrapper = boot(useComposeWindowBootstrap);
    await flushPromises();
    await flushPromises();

    // The application entry runs the first pass immediately and only then arms
    // the timer, so an untouched spy means no loop was started at all.
    expect(backendRunImapSync).not.toHaveBeenCalled();
    for (const load of listLoads()) expect(load).not.toHaveBeenCalled();

    wrapper.unmount();
  });

  it('ignores a claimed invitation path and reads only the OS-owned queue', async () => {
    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    const registration = vi.mocked(listen).mock.calls.find(([event]) => event === 'ics:open-with');
    expect(registration).toBeDefined();
    vi.mocked(backendTakePendingOpenWith).mockClear();
    vi.mocked(backendImportIcsPath).mockClear();
    await (registration![1] as (event: unknown) => Promise<void>)({ payload: { path: '/private/forged.ics' } });
    expect(backendTakePendingOpenWith).toHaveBeenCalledOnce();
    expect(backendImportIcsPath).not.toHaveBeenCalled();
    wrapper.unmount();
  });

  /**
   * Quitting used to end the process outright, between two autosave ticks. Both
   * entries answer, because a popout is exactly where the unsaved draft is.
   */
  it('answers the backend\'s flush call from both entries', async () => {
    for (const entry of [useAppBootstrap, useComposeWindowBootstrap]) {
      vi.mocked(listen).mockClear();
      vi.mocked(emit).mockClear();
      vi.mocked(backendAcknowledgeDraftFlush).mockClear();
      const wrapper = boot(entry);
      await flushPromises();

      const registration = vi
        .mocked(listen)
        .mock.calls.find(([event]) => event === 'app:flush-drafts');
      expect(registration, entry.name).toBeDefined();

      await registration![1]({ event: 'app:flush-drafts', id: 1, payload: 'round-1' });
      expect(backendAcknowledgeDraftFlush, entry.name).toHaveBeenCalledWith('round-1', true);

      wrapper.unmount();
    }
  });

  it('reports a draft that could not be saved, so the quit stops', async () => {
    draftFlush.result = false;
    try {
      const wrapper = boot(useComposeWindowBootstrap);
      await flushPromises();
      const registration = vi
        .mocked(listen)
        .mock.calls.find(([event]) => event === 'app:flush-drafts');

      await registration![1]({ event: 'app:flush-drafts', id: 1, payload: 'round-2' });

      expect(backendAcknowledgeDraftFlush).toHaveBeenCalledWith('round-2', false);
      expect(useToast().state.toasts.map((toast) => toast.message)).toContain(
        'Satchel stayed open: a draft could not be saved.',
      );
      wrapper.unmount();
    } finally {
      draftFlush.result = true;
    }
  });

  /*
   * The ten registrations used to be sequential `await`s in one `try`. A
   * platform without the notification plugin — or a user who declined the
   * permission — made `onAction` throw, and everything after it silently never
   * registered: the expired-authentication banner and the `.ics` handler.
   */
  it('registers every listener even when one of them fails', async () => {
    vi.mocked(onAction).mockRejectedValueOnce(new Error('notifications unavailable'));

    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    await flushPromises();

    const events = vi.mocked(listen).mock.calls.map(([event]) => event);
    await vi.waitFor(() => expect(vi.mocked(listen).mock.calls.map(([event]) => event)).toContain('account:auth-required'));
    expect(events).toContain('ics:open-with');

    const named = vi.mocked(console.warn).mock.calls
      .map(([message]) => message)
      .filter((message): message is string => typeof message === 'string')
      .filter((message) => message.startsWith('event listener '));
    expect(named).toEqual(['event listener notification:action failed to register']);

    wrapper.unmount();
  });

  it('takes down every listener that did register', async () => {
    const disposers: (() => void)[] = [];
    vi.mocked(listen).mockImplementation(async () => {
      const dispose = vi.fn();
      disposers.push(dispose);
      return dispose;
    });
    vi.mocked(onAction).mockRejectedValueOnce(new Error('notifications unavailable'));

    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    await flushPromises();
    await vi.waitFor(() => expect(disposers.length).toBeGreaterThan(9));

    wrapper.unmount();
    expect(disposers.filter((dispose) => vi.mocked(dispose).mock.calls.length === 0)).toEqual([]);
  });

  it('starts no listeners or sync once the root unmounted during the core load', async () => {
    let release!: (value: never[]) => void;
    vi.mocked(backendListAccounts).mockReturnValueOnce(new Promise(resolve => { release = resolve; }));
    const wrapper = boot(useAppBootstrap);
    await vi.waitFor(() => expect(backendListAccounts).toHaveBeenCalled());
    await flushPromises();

    wrapper.unmount();
    release([]);
    await flushPromises();
    await flushPromises();

    const events = vi.mocked(listen).mock.calls.map(([event]) => event);
    expect(events).not.toContain('mail:incoming');
    expect(backendRunImapSync).not.toHaveBeenCalled();
    expect(backendSyncGroupware).not.toHaveBeenCalled();
  });

  it('re-arms no sync timer when a sync settles after unmount', async () => {
    let finishSync!: () => void;
    vi.mocked(backendSyncGroupware).mockReturnValueOnce(new Promise(resolve => { finishSync = () => resolve({} as never); }));
    let finishImap!: () => void;
    vi.mocked(backendRunImapSync).mockReturnValueOnce(new Promise(resolve => {
      finishImap = () => resolve({
        accounts_synced: 0,
        accounts_failed: 0,
        folders_synced: 0,
        messages_synced: 0,
        backfill_pending_accounts: 0,
        backfill_remaining_messages: 0,
        backfill_total_messages: 0,
        failures: [],
      } as never);
    }));
    const wrapper = boot(useAppBootstrap);
    await vi.waitFor(() => expect(backendRunImapSync).toHaveBeenCalled());
    expect(backendSyncGroupware).toHaveBeenCalled();

    wrapper.unmount();
    const setTimeoutSpy = vi.spyOn(window, 'setTimeout');
    finishSync();
    finishImap();
    await flushPromises();
    await flushPromises();

    expect(setTimeoutSpy.mock.calls.filter(([, delay]) => (delay ?? 0) >= 5000)).toEqual([]);
  });

  /** The buttons only exist if the type was registered before the handler. */
  it('registers the notification action type before its handler', async () => {
    const order: string[] = [];
    vi.mocked(registerActionTypes).mockImplementation(async () => {
      order.push('registerActionTypes');
    });
    vi.mocked(onAction).mockImplementation(async () => {
      order.push('onAction');
      // Only `unregister` is ever called; the rest of PluginListener is noise.
      return { unregister: async () => {} } as unknown as Awaited<ReturnType<typeof onAction>>;
    });

    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    await flushPromises();

    await vi.waitFor(() => expect(order).toEqual(['registerActionTypes', 'onAction']));
    const actions = vi.mocked(registerActionTypes).mock.calls[0]![0][0]!.actions;
    expect(actions.find(action => action.id === 'satchel.reply')).toMatchObject({ foreground: true });
    expect(actions.find(action => action.id === 'satchel.read')?.foreground).not.toBe(true);
    expect(actions.find(action => action.id === 'satchel.archive')?.foreground).not.toBe(true);
    wrapper.unmount();
  });

  it.each([
    { outcome: 'replaced', acknowledged: true },
    { outcome: 'kept', acknowledged: true },
    { outcome: 'unsaved', acknowledged: false },
    { outcome: 'interrupted', acknowledged: false },
  ] as const)('waits for the reply replacement decision before ACK, outcome=$outcome', async ({ outcome, acknowledged }) => {
    const pinia = createPinia();
    const composer = useComposerStore(pinia);
    storeOnOpen(composer);
    await composer.open({ mode: 'new', body: 'existing draft' });
    let release!: (value: ComposerReplaceOutcome) => void;
    const guard = vi.fn(() => new Promise<ComposerReplaceOutcome>(resolve => { release = resolve; }));
    const disposeGuard = composer.setReplaceGuard(guard);
    vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue(undefined as never);
    const wrapper = boot(useAppBootstrap, pinia);
    await flushPromises();
    await flushPromises();
    const registration = vi.mocked(listen).mock.calls.find(([name]) => name === 'mobile:notification-route')!;
    const handled = registration[1]({ payload: {
      listenerId: 1, type: 'notification-tap', threadId: 'reply-thread', actionId: 'satchel.reply',
      inputValue: 'new reply', responseId: 'reply-response',
    } } as never);
    await vi.waitFor(() => expect(guard).toHaveBeenCalledOnce());
    try {
      expect(composer.request?.body).toBe('existing draft');
      expect(backendMobileNotificationResponseHandled).not.toHaveBeenCalledWith('reply-response');
      expect(backendDismissMobileNotifications).not.toHaveBeenCalled();
      release(outcome);
      await handled;
      // A refusal is the user's answer; a failed save keeps the reply for a retry.
      expect(vi.mocked(backendMobileNotificationResponseHandled).mock.calls).toEqual(acknowledged ? [['reply-response']] : []);
      expect(composer.request?.body).toBe(outcome === 'replaced' ? 'new reply' : 'existing draft');
      expect(backendDismissMobileNotifications).toHaveBeenCalledTimes(outcome === 'replaced' ? 1 : 0);
    } finally {
      release(outcome);
      await handled;
      disposeGuard();
      wrapper.unmount();
    }
  });

  it.each([true, false])('joins a reply guard across recreation and honors cancellation, accepted=%s', async (accepted) => {
    const pinia = createPinia();
    const composer = useComposerStore(pinia);
    storeOnOpen(composer);
    await composer.open({ mode: 'new', body: 'keep this draft' });
    let release!: (value: ComposerReplaceOutcome) => void;
    const guard = vi.fn(() => new Promise<ComposerReplaceOutcome>(resolve => { release = resolve; }));
    composer.setReplaceGuard(guard);
    const open = vi.spyOn(composer, 'openWithOutcome');
    vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue(undefined as never);
    let generation = 0;
    vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id) => id ?? ++generation);
    const first = boot(useAppBootstrap, pinia);
    await flushPromises();
    const oldCallback = vi.mocked(listen).mock.calls.find(([name]) => name === 'mobile:notification-route')![1];
    const payload = { listenerId: 1, type: 'notification-tap', threadId: 'guard-thread',
      actionId: 'satchel.reply', inputValue: 'retained reply', responseId: 'guard-response' };
    const oldWork = oldCallback({ payload } as never);
    await vi.waitFor(() => expect(guard).toHaveBeenCalledOnce());
    first.unmount();
    const second = boot(useAppBootstrap, pinia);
    await flushPromises();
    const newCallback = vi.mocked(listen).mock.calls.filter(([name]) => name === 'mobile:notification-route').at(-1)![1];
    // Stale callbacks cannot start work after disposal. A new delivery joins it.
    await oldCallback({ payload } as never);
    const replay = newCallback({ payload: { ...payload, listenerId: 2 } } as never);
    await flushPromises();
    expect(open).toHaveBeenCalledOnce();
    expect(guard).toHaveBeenCalledOnce();
    expect(backendMobileNotificationResponseHandled).not.toHaveBeenCalled();
    expect(backendDismissMobileNotifications).not.toHaveBeenCalled();
    release(accepted ? 'replaced' : 'kept');
    await Promise.all([oldWork, replay]);
    expect(composer.request?.body).toBe(accepted ? 'retained reply' : 'keep this draft');
    expect(backendDismissMobileNotifications).toHaveBeenCalledTimes(accepted ? 1 : 0);
    await newCallback({ payload: { ...payload, listenerId: 2 } } as never);
    expect(open).toHaveBeenCalledOnce();
    expect(backendMobileNotificationResponseHandled).toHaveBeenCalledWith('guard-response');
    expect(backendMobileNotificationsFrontendReady).toHaveBeenCalledWith(1, false);
    second.unmount();
    await flushPromises();
    expect(backendMobileNotificationsFrontendReady).toHaveBeenCalledWith(2, false);
  });

  it.each(['satchel.read', 'satchel.archive'])('joins an in-flight %s mutation across recreation', async (actionId) => {
    const pinia = createPinia();
    vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue(undefined as never);
    let finish!: () => void;
    const mutation = vi.fn(() => new Promise<boolean>(resolve => { finish = () => resolve(true); }));
    const realActions = threadActionModule.useThreadActions;
    vi.spyOn(threadActionModule, 'useThreadActions').mockImplementation(() => ({
      ...realActions(), setRead: mutation, archive: mutation,
    }));
    let generation = 0;
    vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id) => id ?? ++generation);
    const first = boot(useAppBootstrap, pinia);
    await flushPromises();
    const oldCallback = vi.mocked(listen).mock.calls.find(([name]) => name === 'mobile:notification-route')![1];
    const payload = { listenerId: 1, type: 'notification-tap', threadId: 'pending-thread', actionId, responseId: 'pending-response' };
    const pending = oldCallback({ payload } as never);
    await vi.waitFor(() => expect(mutation).toHaveBeenCalledOnce());
    first.unmount();
    const second = boot(useAppBootstrap, pinia);
    await flushPromises();
    const newCallback = vi.mocked(listen).mock.calls.filter(([name]) => name === 'mobile:notification-route').at(-1)![1];
    const replay = newCallback({ payload: { ...payload, listenerId: 2 } } as never);
    await flushPromises();
    expect(mutation).toHaveBeenCalledOnce();
    expect(backendMobileNotificationResponseHandled).not.toHaveBeenCalled();
    finish();
    await Promise.all([pending, replay]);
    expect(mutation).toHaveBeenCalledOnce();
    expect(backendMobileNotificationResponseHandled).toHaveBeenCalledWith('pending-response');
    second.unmount();
  });

  it.each(['satchel.read', 'satchel.archive', 'satchel.reply'])('re-ACKs completed work after event loss without repeating %s', async (actionId) => {
    const pinia = createPinia();
    const composer = useComposerStore(pinia);
    storeOnOpen(composer);
    const open = vi.spyOn(composer, 'openWithOutcome');
    const realActions = threadActionModule.useThreadActions;
    const read = vi.fn(async () => true);
    const archive = vi.fn(async () => true);
    vi.spyOn(threadActionModule, 'useThreadActions').mockImplementation(() => ({ ...realActions(), setRead: read, archive }));
    vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue(undefined as never);
    let generation = 0;
    vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id) => id ?? ++generation);
    const first = boot(useAppBootstrap, pinia);
    await flushPromises();
    const callback = vi.mocked(listen).mock.calls.find(([name]) => name === 'mobile:notification-route')![1];
    const payload = { listenerId: 1, type: 'notification-tap', threadId: 'lost-thread', actionId,
      inputValue: 'reply survives ACK loss', responseId: 'lost-ack' };
    vi.mocked(backendMobileNotificationResponseHandled).mockRejectedValueOnce(new Error('ACK delivery lost'));
    await callback({ payload } as never);
    first.unmount();
    // A response received during disposal is not processed by the old callback.
    const later = { ...payload, responseId: 'while-disposed', actionId: 'tap' };
    await callback({ payload: later } as never);
    const second = boot(useAppBootstrap, pinia);
    await flushPromises();
    const newCallback = vi.mocked(listen).mock.calls.filter(([name]) => name === 'mobile:notification-route').at(-1)![1];
    // Old-lease events arriving at a new callback are ignored as well.
    await newCallback({ payload } as never);
    expect(backendMobileNotificationResponseHandled).toHaveBeenCalledTimes(1);
    await newCallback({ payload: { ...payload, listenerId: 2 } } as never);
    await newCallback({ payload: { ...later, listenerId: 2 } } as never);
    expect(read).toHaveBeenCalledTimes(actionId === 'satchel.read' ? 1 : 0);
    expect(archive).toHaveBeenCalledTimes(actionId === 'satchel.archive' ? 1 : 0);
    expect(open).toHaveBeenCalledTimes(actionId === 'satchel.reply' ? 1 : 0);
    if (actionId === 'satchel.reply') expect(composer.request?.body).toBe('reply survives ACK loss');
    expect(backendMobileNotificationResponseHandled).toHaveBeenCalledTimes(3);
    expect(router.currentRoute.value.params.id).toBe('lost-thread');
    second.unmount();
  });

  it('retains failed reply work for replay and keeps opened text through later dismissal errors', async () => {
    const pinia = createPinia();
    const composer = useComposerStore(pinia);
    storeOnOpen(composer);
    await composer.open({ mode: 'new', body: 'original' });
    const guard = vi.fn().mockRejectedValueOnce(new Error('draft save failed')).mockResolvedValue('replaced');
    composer.setReplaceGuard(guard);
    vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue(undefined as never);
    let generation = 0;
    vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id) => id ?? ++generation);
    const first = boot(useAppBootstrap, pinia);
    await flushPromises();
    const callback = vi.mocked(listen).mock.calls.find(([name]) => name === 'mobile:notification-route')![1];
    const payload = { listenerId: 1, type: 'notification-tap', threadId: 'retry-thread', actionId: 'satchel.reply',
      inputValue: 'do not lose this text', responseId: 'failed-reply' };
    await callback({ payload } as never);
    expect(backendMobileNotificationResponseHandled).not.toHaveBeenCalled();
    expect(composer.request?.body).toBe('original');
    expect(backendDismissMobileNotifications).not.toHaveBeenCalled();
    first.unmount();
    const second = boot(useAppBootstrap, pinia);
    await flushPromises();
    const newCallback = vi.mocked(listen).mock.calls.filter(([name]) => name === 'mobile:notification-route').at(-1)![1];
    vi.mocked(backendDismissMobileNotifications).mockRejectedValueOnce(new Error('dismiss failed'));
    await newCallback({ payload: { ...payload, listenerId: 2 } } as never);
    expect(guard).toHaveBeenCalledTimes(2);
    expect(composer.request).toMatchObject({ mode: 'reply', body: 'do not lose this text' });
    expect(backendMobileNotificationResponseHandled).toHaveBeenCalledWith('failed-reply');
    second.unmount();
  });

  it('keeps a reply unacknowledged while the open draft cannot be saved, and delivers it on replay', async () => {
    const confirms = answerConfirms(true);
    onTestFinished(() => confirms.stop());
    const pinia = createPinia();
    const composer = useComposerStore(pinia);
    vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue(undefined as never);
    composeForm.shouldConfirmClose.mockReturnValue(true);
    composeForm.persistDraft.mockResolvedValueOnce(null).mockResolvedValue('saved-draft');
    let generation = 0;
    vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id) => id ?? ++generation);
    const first = boot(useAppBootstrap, pinia);
    mounted.push(mount(ComposerHost, { global: { plugins: [pinia, router] } }));
    await composer.open({ mode: 'new', body: 'unsaved original' });
    await flushPromises();
    const callback = vi.mocked(listen).mock.calls.find(([name]) => name === 'mobile:notification-route')![1];
    const payload = { listenerId: 1, type: 'notification-tap', threadId: 'unsaved-thread', actionId: 'satchel.reply',
      inputValue: 'reply typed into the notification', responseId: 'unsaved-reply' };
    await callback({ payload } as never);
    expect(composeForm.persistDraft).toHaveBeenCalledOnce();
    expect(composer.request?.body).toBe('unsaved original');
    expect(backendMobileNotificationResponseHandled).not.toHaveBeenCalledWith('unsaved-reply');
    expect(backendDismissMobileNotifications).not.toHaveBeenCalled();
    first.unmount();
    const second = boot(useAppBootstrap, pinia);
    await flushPromises();
    const replay = vi.mocked(listen).mock.calls.filter(([name]) => name === 'mobile:notification-route').at(-1)![1];
    await replay({ payload: { ...payload, listenerId: 2 } } as never);
    expect(composeForm.persistDraft).toHaveBeenCalledTimes(2);
    expect(composer.request).toMatchObject({ mode: 'reply', body: 'reply typed into the notification' });
    expect(backendMobileNotificationResponseHandled).toHaveBeenCalledExactlyOnceWith('unsaved-reply');
    second.unmount();
  });

  describe('notification replies against the real composer host and dialog', () => {
    async function openDirtyComposer() {
      const pinia = createPinia();
      const composer = useComposerStore(pinia);
      vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue(undefined as never);
      let generation = 0;
      vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id) => id ?? ++generation);
      const wrapper = boot(useAppBootstrap, pinia);
      mounted.push(mount(ComposerHost, { global: { plugins: [pinia, router] } }));
      // Only the draft typed into the composer counts as edited; the form
      // measures a freshly opened reply against what it opened with.
      composeForm.shouldConfirmClose.mockImplementation(() => composer.request?.body === 'unsent draft');
      composeForm.persistDraft.mockResolvedValue('saved-draft');
      await composer.open({ mode: 'new', body: 'unsent draft' });
      await flushPromises();
      const callbacks = () => vi.mocked(listen).mock.calls.filter(([name]) => name === 'mobile:notification-route');
      const reply = (responseId: string, text: string, listenerId = 1) => callbacks().at(-1)![1]({ payload: {
        listenerId, type: 'notification-tap', threadId: `${responseId}-thread`, actionId: 'satchel.reply',
        inputValue: text, responseId,
      } } as never);
      return { pinia, composer, wrapper, reply };
    }

    it('asks about one reply at a time and ACKs each only after its own answer', async () => {
      const { composer, reply } = await openDirtyComposer();
      const dialog = useConfirm();
      const first = reply('reply-a', 'first reply');
      await vi.waitFor(() => expect(dialog.state.pending).not.toBeNull());
      const second = reply('reply-b', 'second reply');
      await flushPromises();
      // The second reply waits for the first answer instead of taking its question away.
      expect(backendMobileNotificationResponseHandled).not.toHaveBeenCalled();
      expect(composer.request?.body).toBe('unsent draft');

      dialog.answer(true);
      await first;
      expect(composer.request).toMatchObject({ mode: 'reply', body: 'first reply' });
      expect(backendMobileNotificationResponseHandled).toHaveBeenCalledExactlyOnceWith('reply-a');

      // The form calls the opened reply untouched, but it exists nowhere else: ask.
      await vi.waitFor(() => expect(dialog.state.pending).not.toBeNull());
      expect(composeForm.shouldConfirmClose()).toBe(false);
      expect(composer.request?.body).toBe('first reply');
      dialog.answer(true);
      await second;
      // The unsent draft, then the first reply, were saved before each replacement.
      expect(composeForm.persistDraft).toHaveBeenCalledTimes(2);
      expect(composeForm.closeWithoutSaving).not.toHaveBeenCalled();
      expect(composer.request).toMatchObject({ mode: 'reply', body: 'second reply' });
      expect(vi.mocked(backendMobileNotificationResponseHandled).mock.calls).toEqual([['reply-a'], ['reply-b']]);
    });

    it('ACKs a reply the user declined, after the answer', async () => {
      const { composer, reply } = await openDirtyComposer();
      const dialog = useConfirm();
      const pending = reply('declined-reply', 'not now');
      await vi.waitFor(() => expect(dialog.state.pending).not.toBeNull());
      dialog.answer(false);
      await pending;
      expect(composer.request?.body).toBe('unsent draft');
      expect(backendMobileNotificationResponseHandled).toHaveBeenCalledExactlyOnceWith('declined-reply');
    });

    it('keeps a reply whose question another dialog took away for replay on the next lease', async () => {
      const { pinia, composer, wrapper, reply } = await openDirtyComposer();
      const dialog = useConfirm();
      const pending = reply('preempted-reply', 'keep this reply');
      await vi.waitFor(() => expect(dialog.state.pending).not.toBeNull());
      const other = dialog.ask({ title: 'Another question', confirmLabel: 'OK' });
      await pending;
      // Nobody answered the reply's question; that is not a refusal.
      expect(backendMobileNotificationResponseHandled).not.toHaveBeenCalled();
      expect(composer.request?.body).toBe('unsent draft');
      // Gone before that dialog closes, so only the next bootstrap's lease brings it back.
      wrapper.unmount();
      dialog.answer(false);
      await other;

      boot(useAppBootstrap, pinia);
      await flushPromises();
      const replay = reply('preempted-reply', 'keep this reply', 2);
      await vi.waitFor(() => expect(dialog.state.pending).not.toBeNull());
      dialog.answer(true);
      await replay;
      expect(composer.request).toMatchObject({ mode: 'reply', body: 'keep this reply' });
      expect(backendMobileNotificationResponseHandled).toHaveBeenCalledExactlyOnceWith('preempted-reply');
    });

    it('asks before a reply replaces one the lazily loaded host has not mounted yet', async () => {
      const pinia = createPinia();
      const composer = useComposerStore(pinia);
      vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue('loaded');
      composeForm.persistDraft.mockResolvedValue('saved-first-reply');
      const dialog = useConfirm();
      let loadChunk!: () => void;
      const chunk = new Promise<void>(resolve => { loadChunk = resolve; });
      // App.vue mounts the host the same way: an async chunk behind `composer.isOpen`.
      const LazyHost = defineAsyncComponent(async () => {
        await chunk;
        return import('@/components/mail/ComposerHost.vue');
      });
      mounted.push(mount(defineComponent({
        components: { LazyHost },
        setup: () => ({ composer }),
        template: '<LazyHost v-if="composer.isOpen" />',
      }), { global: { plugins: [pinia, router] } }));
      // Two replies wait in native; the cold start's first lease replays both at once.
      const gate = nativeRouteGate();
      gate.respond('reply-a', notificationReply('reply-a', 'first reply'));
      gate.respond('reply-b', notificationReply('reply-b', 'second reply'));
      boot(useAppBootstrap, pinia);

      await vi.waitFor(() => expect(composer.request?.body).toBe('first reply'));
      await flushPromises();
      // The second reply waits for the host instead of replacing the first unasked.
      // The first is only in memory until that host stores it, so neither is ACKed.
      expect(gate.retained()).toEqual(['reply-a', 'reply-b']);
      expect(composer.request?.body).toBe('first reply');
      expect(dialog.state.pending).toBeNull();

      loadChunk();
      await vi.waitFor(() => expect(dialog.state.pending).not.toBeNull());
      expect(composer.request?.body).toBe('first reply');
      dialog.answer(true);
      await gate.settled();
      expect(composeForm.persistDraft).toHaveBeenCalledOnce();
      expect(composer.request).toMatchObject({ mode: 'reply', body: 'second reply' });
      expect(gate.retained()).toEqual([]);
    });
  });

  describe('native content is acknowledged only once the composer holds it', () => {
    /** The native side of one item: it stays until its ACK. */
    const sources = {
      share(text: string) {
        let queued = true;
        vi.mocked(backendTakePendingShare).mockImplementation(async (skip: string[] = []) => (queued && !skip.length ? {
          token: 'held-item', subject: null, text, to: [], cc: [], bcc: [], attachments: [],
          rejected: [], omittedFiles: 0, droppedShares: 0, queued: ['held-item'],
        } : null));
        vi.mocked(backendAckPendingShare).mockImplementation(async () => { queued = false; });
        return { deliver: () => {}, acks: () => vi.mocked(backendAckPendingShare).mock.calls.length };
      },
      reply(text: string) {
        const gate = nativeRouteGate();
        return {
          deliver: () => gate.respond('held-item', notificationReply('held', text)),
          acks: () => vi.mocked(backendMobileNotificationResponseHandled).mock.calls.length,
        };
      },
    };

    afterEach(() => {
      vi.mocked(backendTakePendingShare).mockImplementation(async () => null);
      vi.mocked(backendAckPendingShare).mockImplementation(async () => {});
    });

    /** App.vue's host: a chunk behind `composer.isOpen`, loaded again on request or return. */
    function lazyHost(pinia: ReturnType<typeof createPinia>, load: () => Promise<typeof ComposerHost>) {
      const composer = useComposerStore(pinia);
      const LazyHost = defineAsyncSurface(load, { request: 'data-request' });
      mounted.push(mount(defineComponent({
        components: { LazyHost },
        setup: () => ({ composer }),
        template: '<LazyHost v-if="composer.isOpen" :data-request="composer.instance + composer.hostAsked" />',
      }), { global: { plugins: [pinia, router] } }));
    }

    function newApp() {
      const pinia = createPinia();
      vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue('loaded');
      return { pinia, composer: useComposerStore(pinia) };
    }

    it.each(['share', 'reply'] as const)('keeps a %s unacknowledged until a late host has stored it', async (kind) => {
      composeForm.storesAtOnce = false;
      const source = sources[kind]('typed elsewhere');
      const { pinia, composer } = newApp();
      const load = vi.fn<() => Promise<typeof ComposerHost>>()
        .mockRejectedValueOnce(new Error('chunk missing'))
        .mockResolvedValue(ComposerHost);
      lazyHost(pinia, load);
      boot(useAppBootstrap, pinia);
      source.deliver();
      await vi.waitFor(() => expect(useToast().state.toasts).not.toHaveLength(0));
      expect(composer.request?.body).toBe('typed elsewhere');
      expect(source.acks()).toBe(0);

      // Coming back to the app loads the chunk again, with the same request.
      window.dispatchEvent(new Event('focus'));
      await vi.waitFor(() => expect(load).toHaveBeenCalledTimes(2));
      await flushPromises();
      expect(source.acks()).toBe(0);

      composeForm.reportStored();
      await vi.waitFor(() => expect(source.acks()).toBe(1));
      await vi.waitFor(() => expect(nativeReceipts(composer).isStored('held-item')).toBe(false));
      expect(composer.instance).toBe(1);
      expect(useConfirm().state.pending).toBeNull();
    });

    it('reloads a failed host for the share it holds as soon as a later one arrives', async () => {
      composeForm.persistDraft.mockResolvedValue('saved-draft');
      const queue = ['first'];
      vi.mocked(backendTakePendingShare).mockImplementation(async (skip: string[] = []) => {
        const token = queue.find((entry) => !skip.includes(entry));
        return token ? {
          token, subject: null, text: token, to: [], cc: [], bcc: [], attachments: [],
          rejected: [], omittedFiles: 0, droppedShares: 0, queued: [...queue],
        } : null;
      });
      vi.mocked(backendAckPendingShare).mockImplementation(async (token) => { queue.splice(queue.indexOf(token), 1); });
      const { pinia, composer } = newApp();
      const load = vi.fn<() => Promise<typeof ComposerHost>>()
        .mockRejectedValueOnce(new Error('chunk missing'))
        .mockResolvedValue(ComposerHost);
      lazyHost(pinia, load);
      boot(useAppBootstrap, pinia);
      await vi.waitFor(() => expect(useToast().state.toasts).not.toHaveLength(0));
      expect(load).toHaveBeenCalledTimes(1);

      // Only the native event: no focus, nothing else to retry the load.
      queue.push('second');
      const shareReady = vi.mocked(listen).mock.calls.find(([name]) => name === 'mobile:share-ready')![1];
      await shareReady({} as never);
      await vi.waitFor(() => expect(queue).toEqual(['second']));
      expect(load).toHaveBeenCalledTimes(2);

      await vi.waitFor(() => expect(useConfirm().state.pending).not.toBeNull());
      useConfirm().answer(true);
      await vi.waitFor(() => expect(queue).toEqual([]));
      expect(composer.request?.body).toBe('second');
    });

    it.each(['share', 'reply'] as const)('only retries the ACK of a stored %s after a restart', async (kind) => {
      const source = sources[kind]('typed elsewhere');
      const ackCommand = vi.mocked(kind === 'share' ? backendAckPendingShare : backendMobileNotificationResponseHandled);
      ackCommand.mockRejectedValueOnce(new Error('ipc down'));
      const before = newApp();
      mounted.push(mount(ComposerHost, { global: { plugins: [before.pinia, router] } }));
      const first = boot(useAppBootstrap, before.pinia);
      source.deliver();
      await vi.waitFor(() => expect(source.acks()).toBe(1));
      await flushPromises();
      first.unmount();

      const after = newApp();
      boot(useAppBootstrap, after.pinia);
      await vi.waitFor(() => expect(source.acks()).toBe(2));
      await vi.waitFor(() => expect(nativeReceipts(after.composer).isStored('held-item')).toBe(false));
      expect(after.composer.isOpen).toBe(false);
    });

    it('acknowledges once when a second lease is handed a response still waiting for storage', async () => {
      composeForm.storesAtOnce = false;
      const gate = nativeRouteGate();
      const { pinia, composer } = newApp();
      mounted.push(mount(ComposerHost, { global: { plugins: [pinia, router] } }));
      boot(useAppBootstrap, pinia);
      gate.respond('held-item', notificationReply('held', 'typed elsewhere'));
      await vi.waitFor(() => expect(composer.request?.body).toBe('typed elsewhere'));
      boot(useAppBootstrap, pinia);
      await vi.waitFor(() => expect(gate.activations()).toBe(2));
      await flushPromises();

      composer.markStored('held-item');
      await gate.settled();
      expect(backendMobileNotificationResponseHandled).toHaveBeenCalledOnce();
      expect(gate.retained()).toEqual([]);
    });

    it('only acknowledges a chat reply the backend kept, after a lost ACK and a restart', async () => {
      const source = sources.reply('chat line');
      vi.mocked(backendNotificationReplyTarget).mockResolvedValueOnce({
        thread_id: 'held-thread', message_id: null, action: 'chat',
      });
      vi.mocked(backendMobileNotificationResponseHandled).mockRejectedValueOnce(new Error('ipc down'));
      const first = boot(useAppBootstrap, newApp().pinia);
      source.deliver();
      await vi.waitFor(() => expect(source.acks()).toBe(1));
      await flushPromises();
      first.unmount();

      const after = newApp();
      boot(useAppBootstrap, after.pinia);
      await vi.waitFor(() => expect(source.acks()).toBe(2));
      // The chat may have sent or cleared the line: asking again would bring it back.
      expect(backendNotificationReplyTarget).toHaveBeenCalledOnce();
      expect(after.composer.isOpen).toBe(false);
    });

    it.each(['share', 'reply'] as const)('opens a %s again after a restart that never stored it', async (kind) => {
      const source = sources[kind]('typed elsewhere');
      const before = newApp();
      const first = boot(useAppBootstrap, before.pinia);
      source.deliver();
      await vi.waitFor(() => expect(before.composer.request?.body).toBe('typed elsewhere'));
      await flushPromises();
      expect(source.acks()).toBe(0);
      first.unmount();

      const after = newApp();
      mounted.push(mount(ComposerHost, { global: { plugins: [after.pinia, router] } }));
      boot(useAppBootstrap, after.pinia);
      await vi.waitFor(() => expect(source.acks()).toBe(1));
      expect(after.composer.request?.body).toBe('typed elsewhere');
      expect(after.composer.instance).toBe(1);
      expect(useConfirm().state.pending).toBeNull();
    });
  });

  describe('a notification response that was not ACKed comes back without a restart', () => {
    async function bootWithOpenDraft() {
      const pinia = createPinia();
      const composer = useComposerStore(pinia);
      const connection = useConnectionStore(pinia);
      vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue('loaded');
      const gate = nativeRouteGate();
      boot(useAppBootstrap, pinia);
      mounted.push(mount(ComposerHost, { global: { plugins: [pinia, router] } }));
      composeForm.shouldConfirmClose.mockImplementation(() => composer.request?.body === 'unsent draft');
      await composer.open({ mode: 'new', body: 'unsent draft' });
      await flushPromises();
      return { composer, connection, gate };
    }

    it('asks again about a reply whose question another dialog took away, once that dialog closes', async () => {
      const { composer, connection, gate } = await bootWithOpenDraft();
      composeForm.persistDraft.mockResolvedValue('saved-draft');
      const dialog = useConfirm();
      gate.respond('preempted-reply', notificationReply('preempted', 'keep this reply'));
      await vi.waitFor(() => expect(dialog.state.pending).not.toBeNull());
      const other = dialog.ask({ title: 'Another question', confirmLabel: 'OK' });
      await gate.settled();
      expect(gate.retained()).toEqual(['preempted-reply']);
      expect(useToast().state.toasts.map(toast => toast.message)).toContain(REPLY_WAITING);
      // The toast says it; the dialog closing brings it back, not the banner.
      expect(connection.backendErrorFor('notifications')).toBeNull();
      // Nothing comes back while the other question is still open.
      expect(gate.activations()).toBe(1);

      dialog.answer(false);
      await other;
      await vi.waitFor(() => expect(dialog.state.pending).not.toBeNull());
      expect(gate.activations()).toBe(2);
      expect(composer.request?.body).toBe('unsent draft');
      dialog.answer(true);
      await gate.settled();
      expect(composer.request).toMatchObject({ mode: 'reply', body: 'keep this reply' });
      expect(gate.retained()).toEqual([]);
      expect(connection.backendErrorFor('notifications')).toBeNull();
    });

    it('offers a reply again once the draft that could not be saved is out of the way, not before', async () => {
      const { composer, connection, gate } = await bootWithOpenDraft();
      composeForm.persistDraft.mockResolvedValueOnce(null).mockResolvedValue('saved-draft');
      const dialog = useConfirm();
      gate.respond('unsaved-reply', notificationReply('unsaved', 'reply typed into the notification'));
      await vi.waitFor(() => expect(dialog.state.pending).not.toBeNull());
      dialog.answer(true);
      await gate.settled();
      expect(composer.request?.body).toBe('unsent draft');
      expect(gate.retained()).toEqual(['unsaved-reply']);
      // The composer's own toast says the draft stays open; no banner on top.
      expect(useToast().state.toasts.map(toast => toast.message)).toContain(SAVE_FAILED_STAYS_OPEN);
      expect(connection.backendErrorFor('notifications')).toBeNull();

      // Another dialog closing changes nothing for a draft that cannot be saved.
      const other = dialog.ask({ title: 'Another question', confirmLabel: 'OK' });
      dialog.answer(true);
      await other;
      await flushPromises();
      expect(gate.activations()).toBe(1);

      // The user saves the draft from the toast; the composer closes and the reply opens.
      const saveFailed = useToast().state.toasts.find(toast => toast.message === SAVE_FAILED_STAYS_OPEN)!;
      await saveFailed.action!.handler();
      await vi.waitFor(() => expect(gate.retained()).toEqual([]));
      expect(gate.activations()).toBe(2);
      expect(composer.request).toMatchObject({ mode: 'reply', body: 'reply typed into the notification' });
    });

    it('lets a held reply wait out a composer the user opened in place of the draft', async () => {
      const { composer, gate } = await bootWithOpenDraft();
      composeForm.persistDraft.mockResolvedValueOnce(null).mockResolvedValue('saved-draft');
      const dialog = useConfirm();
      gate.respond('unsaved-reply', notificationReply('unsaved', 'reply typed into the notification'));
      await vi.waitFor(() => expect(dialog.state.pending).not.toBeNull());
      dialog.answer(true);
      await gate.settled();
      expect(gate.retained()).toEqual(['unsaved-reply']);

      // The user forwards something instead; the draft saves on the way out.
      const forward = composer.openWithOutcome({ mode: 'forward', threadId: 'other-thread' });
      await vi.waitFor(() => expect(dialog.state.pending).not.toBeNull());
      dialog.answer(true);
      await expect(forward).resolves.toBe('opened');
      await new Promise(resolve => setTimeout(resolve, 20));
      await gate.settled();
      expect(gate.activations()).toBe(1);
      expect(composer.request).toMatchObject({ mode: 'forward', threadId: 'other-thread' });

      composer.close();
      await vi.waitFor(() => expect(gate.retained()).toEqual([]));
      expect(composer.request).toMatchObject({ mode: 'reply', body: 'reply typed into the notification' });
    });

    it('delivers a reply whose action threw again from the banner Retry', async () => {
      const pinia = createPinia();
      const composer = useComposerStore(pinia);
      const connection = useConnectionStore(pinia);
      vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded')
        .mockRejectedValueOnce(new Error('database is locked'))
        .mockResolvedValue('loaded');
      const gate = nativeRouteGate();
      storeOnOpen(composer);
      boot(useAppBootstrap, pinia);
      await flushPromises();
      gate.respond('thrown-reply', notificationReply('thrown', 'still here'));
      await gate.settled();
      expect(gate.retained()).toEqual(['thrown-reply']);
      // Nothing brings this one back by itself, so the banner offers Retry.
      expect(backendErrorLabel(connection.backendErrorFor('notifications'))).toBe(REPLY_WAITS_FOR_RETRY);
      expect(gate.activations()).toBe(1);

      connection.requestRetry();
      await vi.waitFor(() => expect(gate.retained()).toEqual([]));
      expect(gate.activations()).toBe(2);
      expect(composer.request).toMatchObject({ mode: 'reply', body: 'still here' });
      expect(connection.backendErrorFor('notifications')).toBeNull();
    });

    it.each(['satchel.read', 'satchel.archive'])('retries a failed %s after a pause, up to its cap', async (actionId) => {
      const pinia = createPinia();
      const connection = useConnectionStore(pinia);
      vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue('loaded');
      const mutation = vi.fn(async () => false);
      const realActions = threadActionModule.useThreadActions;
      vi.spyOn(threadActionModule, 'useThreadActions').mockImplementation(() => ({
        ...realActions(), setRead: mutation, archive: mutation,
      }));
      const gate = nativeRouteGate();
      boot(useAppBootstrap, pinia);
      await flushPromises();
      vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
      onTestFinished(() => { vi.useRealTimers(); });

      gate.respond('failing-action', { type: 'notification-tap', threadId: 'failing-thread', actionId });
      await gate.settled();
      expect(mutation).toHaveBeenCalledTimes(1);
      // A routine retry is no failure to show; the banner stays free.
      expect(connection.backendErrorFor('notifications')).toBeNull();
      // No tight cycle: nothing comes back before the pause is over.
      await vi.advanceTimersByTimeAsync(NOTIFICATION_RETRY_DELAY_MS - 1);
      await gate.settled();
      expect(mutation).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(1);
      await gate.settled();
      expect(mutation).toHaveBeenCalledTimes(2);
      await vi.advanceTimersByTimeAsync(2 * NOTIFICATION_RETRY_DELAY_MS);
      await gate.settled();
      // The third delivery gives up and says so.
      expect(mutation).toHaveBeenCalledTimes(3);
      expect(gate.retained()).toEqual([]);
      expect(useToast().state.toasts.map(toast => toast.message)).toContain(ACTION_FAILED);
      expect(connection.backendErrorFor('notifications')).toBeNull();
      await vi.advanceTimersByTimeAsync(10 * NOTIFICATION_RETRY_DELAY_MS);
      await gate.settled();
      expect(mutation).toHaveBeenCalledTimes(3);
      expect(gate.activations()).toBe(3);
    });

    it('holds a timed retry back while a dialog is open, so it cannot take the question away', async () => {
      const pinia = createPinia();
      vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue('loaded');
      const mutation = vi.fn(async () => false);
      const realActions = threadActionModule.useThreadActions;
      vi.spyOn(threadActionModule, 'useThreadActions').mockImplementation(() => ({ ...realActions(), setRead: mutation }));
      const gate = nativeRouteGate();
      boot(useAppBootstrap, pinia);
      await flushPromises();
      vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
      onTestFinished(() => { vi.useRealTimers(); });
      gate.respond('failing-read', { type: 'notification-tap', threadId: 'failing-thread', actionId: 'satchel.read' });
      await gate.settled();
      const dialog = useConfirm();
      const question = dialog.decide({ title: 'Delete for good?', confirmLabel: 'Delete' });

      await vi.advanceTimersByTimeAsync(NOTIFICATION_RETRY_DELAY_MS);
      await gate.settled();
      expect(gate.activations()).toBe(1);
      dialog.answer(true);
      await expect(question).resolves.toBe('confirmed');
      await gate.settled();
      expect(gate.activations()).toBe(2);
      expect(mutation).toHaveBeenCalledTimes(2);
    });

    it('holds a timed retry back for a dialog that opens while its lease is reserved', async () => {
      const pinia = createPinia();
      vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue('loaded');
      const mutation = vi.fn(async () => false);
      const realActions = threadActionModule.useThreadActions;
      vi.spyOn(threadActionModule, 'useThreadActions').mockImplementation(() => ({ ...realActions(), setRead: mutation }));
      const gate = nativeRouteGate();
      const native = vi.mocked(backendMobileNotificationsFrontendReady).getMockImplementation()!;
      let reserved: (() => void) | null = null;
      let holdReservation = false;
      vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id, ready) => {
        if (id === null && holdReservation) await new Promise<void>(resolve => { reserved = resolve; });
        return native(id, ready);
      });
      boot(useAppBootstrap, pinia);
      await flushPromises();
      vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
      onTestFinished(() => { vi.useRealTimers(); });
      gate.respond('failing-read', { type: 'notification-tap', threadId: 'failing-thread', actionId: 'satchel.read' });
      await gate.settled();
      expect(mutation).toHaveBeenCalledTimes(1);

      holdReservation = true;
      await vi.advanceTimersByTimeAsync(NOTIFICATION_RETRY_DELAY_MS);
      await vi.waitFor(() => expect(reserved).not.toBeNull());
      // The question arrives while the new lease is on its way.
      const dialog = useConfirm();
      const question = dialog.decide({ title: 'Delete for good?', confirmLabel: 'Delete' });
      holdReservation = false;
      reserved!();
      await gate.settled();
      expect(gate.activations()).toBe(1);
      expect(mutation).toHaveBeenCalledTimes(1);
      expect(dialog.state.pending).not.toBeNull();

      dialog.answer(true);
      await expect(question).resolves.toBe('confirmed');
      await vi.waitFor(() => expect(gate.activations()).toBe(2));
      await gate.settled();
      expect(mutation).toHaveBeenCalledTimes(2);
    });
  });

  it.each(['satchel.read', 'satchel.archive'])('keeps a failed %s unacknowledged and retries it on replay', async (actionId) => {
    const pinia = createPinia();
    const threads = useThreadsStore(pinia);
    // The startup load replaces the list, so the row arrives the way a cold one does.
    vi.spyOn(threads, 'ensureThreadLoaded').mockImplementation(async (id) => {
      if (!threads.find(id)) threads.threads = [...threads.threads, inboxThread(id)];
      return undefined as never;
    });
    const read = vi.spyOn(threads, 'setThreadsRead')
      .mockRejectedValueOnce(new Error('database is locked'))
      .mockResolvedValue([]);
    const write = actionId === 'satchel.read' ? read : vi.mocked(backendTransitionThreads);
    if (write !== read) write.mockRejectedValueOnce(new Error('database is locked'));
    let generation = 0;
    vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id) => id ?? ++generation);
    const first = boot(useAppBootstrap, pinia);
    await flushPromises();
    const callback = vi.mocked(listen).mock.calls.find(([name]) => name === 'mobile:notification-route')![1];
    const payload = { listenerId: 1, type: 'notification-tap', threadId: 'failing-thread', actionId, responseId: 'failed-action' };
    await callback({ payload } as never);
    expect(write).toHaveBeenCalledOnce();
    expect(backendMobileNotificationResponseHandled).not.toHaveBeenCalledWith('failed-action');
    first.unmount();
    const second = boot(useAppBootstrap, pinia);
    await flushPromises();
    const replay = vi.mocked(listen).mock.calls.filter(([name]) => name === 'mobile:notification-route').at(-1)![1];
    await replay({ payload: { ...payload, listenerId: 2 } } as never);
    expect(write).toHaveBeenCalledTimes(2);
    expect(backendMobileNotificationResponseHandled).toHaveBeenCalledExactlyOnceWith('failed-action');
    second.unmount();
  });

  it.each(['satchel.read', 'satchel.archive'])('ACKs %s for a mail the backend no longer has and says so', async (actionId) => {
    const pinia = createPinia();
    const threads = useThreadsStore(pinia);
    const read = vi.spyOn(threads, 'setThreadsRead');
    const wrapper = boot(useAppBootstrap, pinia);
    await flushPromises();
    const callback = vi.mocked(listen).mock.calls.find(([name]) => name === 'mobile:notification-route')![1];
    await callback({ payload: {
      listenerId: 1, type: 'notification-tap', threadId: 'ghost', actionId, responseId: 'ghost-response',
    } } as never);
    expect(backendGetThread).toHaveBeenCalledWith('ghost');
    expect(read).not.toHaveBeenCalled();
    expect(backendTransitionThreads).not.toHaveBeenCalled();
    expect(backendDismissMobileNotifications).toHaveBeenCalledWith(['ghost']);
    expect(useToast().state.toasts.map(toast => toast.message))
      .toContain('Satchel no longer has the email from this notification.');
    expect(backendMobileNotificationResponseHandled).toHaveBeenCalledExactlyOnceWith('ghost-response');
    wrapper.unmount();
  });

  it('retries an archive whose thread could not be loaded, then gives up and says so', async () => {
    const pinia = createPinia();
    vi.mocked(backendGetThread).mockRejectedValue(new Error(JSON.stringify({ key: 'backend.errors.threadPersistenceFailed' })));
    let generation = 0;
    vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id) => id ?? ++generation);
    const payload = { type: 'notification-tap', threadId: 'locked', actionId: 'satchel.archive', responseId: 'locked-response' };
    const failure = 'The action from the notification could not be completed. Try it again in Satchel.';
    for (let lease = 1; lease <= 3; lease += 1) {
      const wrapper = boot(useAppBootstrap, pinia);
      await flushPromises();
      const callback = vi.mocked(listen).mock.calls.filter(([name]) => name === 'mobile:notification-route').at(-1)![1];
      await callback({ payload: { ...payload, listenerId: lease } } as never);
      expect(backendGetThread).toHaveBeenCalledTimes(lease);
      // Transient: kept for the next lease, until the third delivery gives up.
      expect(backendMobileNotificationResponseHandled).toHaveBeenCalledTimes(lease === 3 ? 1 : 0);
      expect(useToast().state.toasts.some(toast => toast.message === failure)).toBe(lease === 3);
      wrapper.unmount();
    }
    expect(backendDismissMobileNotifications).not.toHaveBeenCalled();
  });

  it('never gives up a reply, whose text exists nowhere else', async () => {
    const pinia = createPinia();
    const composer = useComposerStore(pinia);
    await composer.open({ mode: 'new', body: 'open draft' });
    composer.setReplaceGuard(async () => 'unsaved');
    vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue('loaded');
    let generation = 0;
    vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id) => id ?? ++generation);
    for (let lease = 1; lease <= 4; lease += 1) {
      const wrapper = boot(useAppBootstrap, pinia);
      await flushPromises();
      const callback = vi.mocked(listen).mock.calls.filter(([name]) => name === 'mobile:notification-route').at(-1)![1];
      await callback({ payload: { listenerId: lease, type: 'notification-tap', threadId: 'reply-thread',
        actionId: 'satchel.reply', inputValue: 'my reply', responseId: 'held-reply' } } as never);
      wrapper.unmount();
    }
    expect(backendMobileNotificationResponseHandled).not.toHaveBeenCalled();
  });

  it('ignores malformed routes without ACK or navigation', async () => {
    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    const callback = vi.mocked(listen).mock.calls.find(([name]) => name === 'mobile:notification-route')![1];
    const valid = { listenerId: 1, type: 'notification-tap', threadId: 'thread', actionId: 'tap', responseId: 'response' };
    for (const payload of [null, {}, { ...valid, responseId: null }, { ...valid, responseId: '' }, { ...valid, responseId: ' ' },
      { ...valid, responseId: 'x'.repeat(129) }, { ...valid, threadId: 42 }, { ...valid, threadId: ' ' },
      { ...valid, type: 'other' }, { ...valid, actionId: 'unknown' }, { ...valid, actionId: 42 }, { ...valid, listenerId: 999 }]) {
      await callback({ payload } as never);
    }
    expect(router.currentRoute.value.name).toBe('inbox');
    expect(backendMobileNotificationResponseHandled).not.toHaveBeenCalled();
    wrapper.unmount();
  });

  it.each(['reservation', 'activation', 'retirement'])(
    'reports %s failures until a new listener activates without clearing another owner', async (phase) => {
      const pinia = createPinia();
      const connection = useConnectionStore(pinia);
      const failure = new Error(JSON.stringify({ key: 'backend.errors.unexpected' }));
      let nextId = 0;
      let failed = false;
      vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id, ready) => {
        const operation = id === null ? 'reservation' : ready ? 'activation' : 'retirement';
        if (operation === phase && !failed) {
          failed = true;
          throw failure;
        }
        return id ?? ++nextId;
      });
      const first = boot(useAppBootstrap, pinia);
      await flushPromises();
      if (phase === 'retirement') first.unmount();
      await vi.waitFor(() => expect(connection.backendErrorFor('notifications')).toBe(failure.message));
      // A cleanup success must not hide a failed activation.
      await flushPromises();
      expect(connection.backendErrorFor('notifications')).toBe(failure.message);
      connection.reportBackendError('another-owner', new Error('independent failure'));
      first.unmount();
      const second = boot(useAppBootstrap, pinia);
      await flushPromises();
      await vi.waitFor(() => expect(connection.backendErrorFor('notifications')).toBeNull());
      expect(connection.backendErrorFor('another-owner')).toBe('independent failure');
      second.unmount();
    },
  );

  it.each(['reservation', 'activation'])('retries the notification lease from the connection banner after a %s failure', async (phase) => {
    const pinia = createPinia();
    const connection = useConnectionStore(pinia);
    const read = vi.fn(async () => true);
    const realActions = threadActionModule.useThreadActions;
    vi.spyOn(threadActionModule, 'useThreadActions').mockImplementation(() => ({ ...realActions(), setRead: read }));
    vi.spyOn(useThreadsStore(pinia), 'ensureThreadLoaded').mockResolvedValue(undefined as never);
    let nextId = 0;
    let failed = false;
    vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id, ready) => {
      const operation = id === null ? 'reservation' : ready ? 'activation' : 'retirement';
      if (operation === phase && !failed) {
        failed = true;
        throw new Error('native bridge busy');
      }
      return id ?? ++nextId;
    });
    const wrapper = boot(useAppBootstrap, pinia);
    await vi.waitFor(() => expect(connection.backendErrorFor('notifications')).toBe('native bridge busy'));

    connection.requestRetry();
    await vi.waitFor(() => expect(connection.backendErrorFor('notifications')).toBeNull());
    const leaseId = phase === 'reservation' ? 1 : 2;
    expect(backendMobileNotificationsFrontendReady).toHaveBeenLastCalledWith(leaseId, true);
    const routes = vi.mocked(listen).mock.calls.filter(([name]) => name === 'mobile:notification-route');
    expect(routes).toHaveLength(1);
    const deliver = (listenerId: number) => routes[0]![1]({ payload: {
      listenerId, type: 'notification-tap', threadId: 'retry-thread', actionId: 'satchel.read', responseId: `lease-${listenerId}`,
    } } as never);
    if (phase === 'activation') await deliver(1);
    await deliver(leaseId);
    expect(read).toHaveBeenCalledOnce();
    expect(backendMobileNotificationResponseHandled).toHaveBeenCalledExactlyOnceWith(`lease-${leaseId}`);
    wrapper.unmount();
  });

  it('keeps resume, navigation and focus listeners when the notification lease fails', async () => {
    const pinia = createPinia();
    const connection = useConnectionStore(pinia);
    vi.mocked(backendMobileNotificationsFrontendReady).mockRejectedValue(new Error('native bridge missing'));
    const addListener = vi.spyOn(window, 'addEventListener');
    const wrapper = boot(useAppBootstrap, pinia);
    await vi.waitFor(() => expect(connection.backendErrorFor('notifications')).toBe('native bridge missing'));
    await flushPromises();
    const registered = vi.mocked(listen).mock.calls.map(([name]) => name);
    expect(registered).toContain('mobile:resumed');
    expect(registered).toContain('mobile:notification-navigation');
    expect(addListener.mock.calls.some(([name]) => name === 'focus')).toBe(true);
    wrapper.unmount();
  });

  it('retires a reservation that resolves after disposal without disturbing a new listener', async () => {
    let reserve!: (id: number) => void;
    vi.mocked(backendMobileNotificationsFrontendReady).mockImplementation(async (id) => id ?? 2);
    vi.mocked(backendMobileNotificationsFrontendReady).mockImplementationOnce(() => new Promise(resolve => { reserve = resolve; }));
    const first = boot(useAppBootstrap);
    await vi.waitFor(() => expect(reserve).toBeDefined());
    first.unmount();
    const second = boot(useAppBootstrap);
    await flushPromises();
    reserve(1);
    await flushPromises();
    await flushPromises();
    expect(backendMobileNotificationsFrontendReady).toHaveBeenCalledWith(1, false);
    expect(backendMobileNotificationsFrontendReady).not.toHaveBeenCalledWith(1, true);
    expect(backendMobileNotificationsFrontendReady).toHaveBeenCalledWith(2, true);
    expect(vi.mocked(listen).mock.calls.filter(([name]) => name === 'mobile:notification-route')).toHaveLength(1);
    second.unmount();
  });

  it('removes a late route registration and never activates its retired lease', async () => {
    let registered!: (dispose: () => void) => void;
    const dispose = vi.fn();
    vi.mocked(listen).mockImplementation(async (name) => {
      if (name === 'mobile:notification-route') return new Promise(resolve => { registered = resolve; });
      return () => {};
    });
    const wrapper = boot(useAppBootstrap);
    await vi.waitFor(() => expect(registered).toBeDefined());
    wrapper.unmount();
    registered(dispose);
    await flushPromises();
    expect(dispose).toHaveBeenCalledOnce();
    expect(backendMobileNotificationsFrontendReady).toHaveBeenCalledWith(1, false);
    expect(backendMobileNotificationsFrontendReady).not.toHaveBeenCalledWith(1, true);
  });

  it('restores Undo Send into a draft and reopens the composer', async () => {
    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    await flushPromises();
    const registration = vi.mocked(listen).mock.calls.find(([name]) => name === 'outbox:undo-window');
    expect(registration).toBeDefined();
    const handler = registration![1] as (event: unknown) => void;
    handler({ payload: { queued_id: 'queued-send', undo_seconds: 5 } });
    // Startup buffers app events until the stores are ready.
    await vi.waitFor(() => expect(
      useToast().state.toasts.some((toast) => toast.action?.present === 'fab'),
    ).toBe(true));
    const undo = useToast().state.toasts.find((toast) => toast.action?.present === 'fab');
    await undo!.action!.handler();
    expect(backendUndoOutboxSend).toHaveBeenCalledWith('queued-send');
    expect(useComposerStore().request?.draftId).toBe('restored-draft');
    wrapper.unmount();
  });

  it('points an Undo whose draft changed after queueing to the Outbox', async () => {
    vi.mocked(backendUndoOutboxSend).mockRejectedValueOnce(
      new BackendError('backend.errors.queuedDraftNotRestorable'),
    );
    const wrapper = boot(useAppBootstrap);
    await flushPromises();
    await flushPromises();
    const registration = vi.mocked(listen).mock.calls.find(([name]) => name === 'outbox:undo-window');
    const handler = registration![1] as (event: unknown) => void;
    handler({ payload: { queued_id: 'queued-send', undo_seconds: 5 } });
    await vi.waitFor(() => expect(
      useToast().state.toasts.some((toast) => toast.action?.present === 'fab'),
    ).toBe(true));
    const undo = useToast().state.toasts.find((toast) => toast.action?.present === 'fab');
    expect(await undo!.action!.handler()).toBe(false);
    const failure = useToast().state.toasts.find((toast) => toast.tone === 'error');
    expect(failure?.message).toContain('Outbox');
    expect(failure?.action?.label).toBe('Outbox');
    await failure!.action!.handler();
    expect(router.currentRoute.value.name).toBe('outbox');
    wrapper.unmount();
  });

  it('delivers the native UI strings from both entries', async () => {
    const app = boot(useAppBootstrap);
    await vi.waitFor(() => expect(backendSetUiStrings).toHaveBeenCalled());
    app.unmount();

    vi.mocked(backendSetUiStrings).mockClear();

    const popout = boot(useComposeWindowBootstrap);
    await vi.waitFor(() => expect(backendSetUiStrings).toHaveBeenCalled());
    popout.unmount();
  });

  it('toasts a mobile outbox failure that clears and later fails again with the same id', async () => {
    const failedItem = {
      id: 'ob-repeat',
      account_id: 'acc-1',
      action_type: 'send_message',
      status: 'failed',
      subject: 'Quarter review',
      to: ['alice@example.com'],
      last_error: 'smtp refused',
      updated_at: '2026-12-16T09:00:00Z',
    };
    vi.mocked(backendListOutbox).mockResolvedValueOnce([failedItem as never]);
    const pinia = createPinia();
    const ui = useUiStore(pinia);
    ui.isMobile = true;
    const wrapper = boot(useAppBootstrap, pinia);
    const outbox = useOutboxStore(pinia);

    // 1. Standing failure at cold start is suppressed on mobile.
    await vi.waitFor(() => expect(outbox.loadedOnce).toBe(true));
    await flushPromises();
    expect(useToast().state.toasts).toHaveLength(0);

    // 2. Item clears (retried/healthy), pruning it from the standing seed.
    outbox.items = [];
    await flushPromises();

    // 3. The same item fails again: must surface a toast now.
    outbox.items = [failedItem as never];
    await vi.waitFor(() => expect(useToast().state.toasts.length).toBeGreaterThan(0));
    wrapper.unmount();
  });
});
