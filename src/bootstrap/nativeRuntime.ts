import type { EffectScope } from 'vue';
import type { Pinia } from 'pinia';
import type { Router } from 'vue-router';
import { listen, type Event } from '@tauri-apps/api/event';
import type { DataRepairProgress } from '@/services/backend/generated/app/sync/maintenance/DataRepairProgress';
import type { CalendarReminderPayload } from '@/types/calendar';
import type { IosNotificationResponses } from '@/mobile/iosNotificationResponses';
import type { NotificationActionPayload } from '@/utils/notificationNavigation';
import { t, tc } from '@/i18n/runtime';
import { bootstrapPersistence } from '@/persistence/bootstrap';
import {
  backendConsumePendingMobileNotification,
  backendGetNotificationPreferences,
  backendImportIcsPath,
  backendPendingCrashReports,
  backendRuntimeCapabilities,
  backendSetBackgroundSync,
  backendSyncGroupware,
  backendTakePendingNotificationThread,
  backendTakePendingOpenWith,
  backendUndoOutboxSend,
  type BackendNotificationTarget,
} from '@/services/backend';
import { useAccountsStore } from '@/stores/accounts';
import { useAccountQuotaStore } from '@/stores/accountQuota';
import { useAliasesStore } from '@/stores/aliases';
import { useAppUpdateStore } from '@/stores/appUpdate';
import { useComposerStore } from '@/stores/composer';
import { useConnectionStore } from '@/stores/connection';
import { useContactsStore } from '@/stores/contacts';
import { useDraftsStore } from '@/stores/drafts';
import { useFollowUpsStore } from '@/stores/followUps';
import { useInvitesStore } from '@/stores/invites';
import { useMailboxesStore } from '@/stores/mailboxes';
import { useMessagesStore } from '@/stores/messages';
import { useOutboxStore } from '@/stores/outbox';
import { useSignaturesStore } from '@/stores/signatures';
import { useThreadsStore } from '@/stores/threads';
import { useUiStore } from '@/stores/ui';
import { useToast } from '@/composables/useToast';
import { useMailEvents } from '@/composables/useMailEvents';
import { runImapSyncOnce } from '@/composables/useMailSync';
import { useMessageLinks } from '@/composables/useMessageLinks';
import { ensureNotificationPermission } from '@/composables/useNotifications';
import { useThreadActions } from '@/composables/useThreadActions';
import { openView } from '@/router/mailViews';
import { createMobileResume } from '@/mobile/resume';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { ensureBackendErrorMessages } from '@/utils/backendErrors';
import { createCoalescingRunner } from '@/utils/coalescingRunner';
import { drainPendingIcsPaths } from '@/utils/icsOpenWith';
import { installMailtoOpenHandler } from '@/utils/mailtoOpenUrl';
import { installMessageLinkOpenHandler } from '@/utils/messageLinks';
import { queuedDraftNeedsOutbox } from '@/utils/outboxState';
import { createStartupEventBuffer } from '@/utils/startupEventBuffer';
import { installDraftFlushOnExit, installNativeUiStrings } from './nativeLifecycle';
import type { Disposer } from './index';

export interface NativeRuntimeHandle {
  flushStartupEvents: () => Promise<void>;
  startBackgroundWork: () => Promise<void>;
  retryNotifications: () => Promise<void>;
}

const IMAP_SYNC_FAST_MS = 5000;
// Fast Inbox freshness is handled by the native per-account supervisors. This
// slower complete pass reconciles secondary folders without continuously
// competing with the Inbox poll for the account lock.
const IMAP_SYNC_IDLE_MS = 5 * 60_000;
const SIGNATURE_DISCOVERY_INTERVAL_MS = 7 * 24 * 60 * 60_000;
const GROUPWARE_SYNC_MS = 5 * 60_000;
const MAIL_REFRESH_WINDOW_MS = 300;

export async function startNativeRuntime(options: {
  router: Router;
  pinia?: Pinia;
  scope: EffectScope;
  coreStoresLoad: Promise<void>;
  isDisposed: () => boolean;
  registerDisposer: (dispose: Disposer) => void;
}): Promise<NativeRuntimeHandle> {
  const { router, pinia, scope, isDisposed, registerDisposer } = options;

  const accountsStore = useAccountsStore(pinia);
  const accountQuotaStore = useAccountQuotaStore(pinia);
  const mailboxesStore = useMailboxesStore(pinia);
  const threadsStore = useThreadsStore(pinia);
  const messagesStore = useMessagesStore(pinia);
  const followUpsStore = useFollowUpsStore(pinia);
  const aliasesStore = useAliasesStore(pinia);
  const signaturesStore = useSignaturesStore(pinia);
  const draftsStore = useDraftsStore(pinia);
  const invitesStore = useInvitesStore(pinia);
  const outboxStore = useOutboxStore(pinia);
  const connectionStore = useConnectionStore(pinia);
  const contactsStore = useContactsStore(pinia);
  const ui = useUiStore(pinia);
  const composer = useComposerStore(pinia);
  const appUpdates = useAppUpdateStore(pinia);
  const threadActions = useThreadActions({ router, pinia });
  const messageLinks = useMessageLinks(router);

  appUpdates.start();
  registerDisposer(() => appUpdates.stop());

  installNativeUiStrings(scope, pinia);
  installDraftFlushOnExit(registerDisposer, isDisposed);

  let imapAutoSyncTimer: number | null = null;
  let imapAutoSyncRunning = false;
  let groupwareSyncTimer: number | null = null;
  let mailRefreshWindowTimer: number | null = null;
  let mailRefreshRequestedInWindow = false;
  let mobileNavigationInFlight: Promise<void> | null = null;
  let iosNotifications: IosNotificationResponses | null = null;

  const startupEvents = createStartupEventBuffer();
  registerDisposer(() => startupEvents.dispose());

  function openWaitingForReply() {
    void openView(router, 'later');
  }

  const mailRefreshRunner = createCoalescingRunner(
    async () => {
      const reloads: Promise<unknown>[] = [threadsStore.refreshHead(), mailboxesStore.load()];
      const openThreadId = threadsStore.activeThreadId;
      messagesStore.markThreadsStale(openThreadId);
      if (openThreadId) {
        reloads.push(messagesStore.refreshThread(openThreadId));
      }
      await Promise.all(reloads);
    },
    () => true,
  );

  function requestMailRefresh() {
    if (mailRefreshWindowTimer !== null) {
      mailRefreshRequestedInWindow = true;
      return;
    }
    mailRefreshWindowTimer = window.setTimeout(() => {
      mailRefreshWindowTimer = null;
      if (!mailRefreshRequestedInWindow) return;
      mailRefreshRequestedInWindow = false;
      void mailRefreshRunner.run();
    }, MAIL_REFRESH_WINDOW_MS);
    void mailRefreshRunner.run();
  }

  const pendingThreadIds = new Set<string>();
  let threadBatchTimer: ReturnType<typeof setTimeout> | null = null;
  let threadBatchRunning = false;
  let threadResyncPending = false;

  async function flushThreadUpdates() {
    threadBatchTimer = null;
    if (threadBatchRunning || isDisposed()) return;
    threadBatchRunning = true;
    const ids = [...pendingThreadIds];
    pendingThreadIds.clear();
    const resync = threadResyncPending;
    threadResyncPending = false;
    try {
      if (resync) await Promise.all([threadsStore.refreshHead({ revalidateCachedRows: true }), connectionStore.refresh()]);
      else await threadsStore.refreshThreads(ids);
      requestMailRefresh();
    } finally {
      threadBatchRunning = false;
      if (pendingThreadIds.size || threadResyncPending) scheduleThreadUpdates();
    }
  }

  function scheduleThreadUpdates() {
    if (!threadBatchTimer && !threadBatchRunning) threadBatchTimer = setTimeout(() => void flushThreadUpdates(), 100);
  }

  const disposeMailEvents = useMailEvents({
    onThreadsUpdated: (ids) => {
      ids.forEach((id) => pendingThreadIds.add(id));
      scheduleThreadUpdates();
    },
    onResync: () => {
      threadResyncPending = true;
      scheduleThreadUpdates();
    },
  });
  registerDisposer(() => {
    disposeMailEvents();
    if (threadBatchTimer) clearTimeout(threadBatchTimer);
    pendingThreadIds.clear();
    if (mailRefreshWindowTimer !== null) {
      window.clearTimeout(mailRefreshWindowTimer);
      mailRefreshWindowTimer = null;
    }
    mailRefreshRunner.cancelPending();
    if (imapAutoSyncTimer !== null) {
      window.clearTimeout(imapAutoSyncTimer);
      imapAutoSyncTimer = null;
    }
    if (groupwareSyncTimer !== null) {
      window.clearTimeout(groupwareSyncTimer);
      groupwareSyncTimer = null;
    }
    iosNotifications?.dispose();
  });

  const openNotificationTarget = async (target: BackendNotificationTarget) =>
    (await import('@/utils/notificationTarget')).openNotificationTarget(router, composer, target);

  const handleNotificationAction = async (notification: NotificationActionPayload, threadId: string) =>
    (await import('@/mobile/notificationActions')).handleNotificationAction(
      { router, composer, threads: threadsStore, actions: threadActions },
      notification,
      threadId,
    );

  function consumePendingMobileNavigation(): Promise<void> {
    if (mobileNavigationInFlight) return mobileNavigationInFlight;

    mobileNavigationInFlight = (async () => {
      await import('@/mobile/notificationActions');
      const pending = await backendConsumePendingMobileNotification();
      const threadId = pending.threadId?.trim();
      if (threadId) {
        const { actionId, messageId, chat } = pending;
        await handleNotificationAction({ actionId, messageId, chat }, threadId);
      }
    })().finally(() => {
      mobileNavigationInFlight = null;
    });
    return mobileNavigationInFlight;
  }

  const mobileResume = createMobileResume({
    isMobile: () => document.documentElement.dataset.runtimeMobile === 'true',
    consumePendingNavigation: consumePendingMobileNavigation,
    loadThreads: () => threadsStore.refreshHead({ revalidateCachedRows: true }),
    activeThreadId: () => threadsStore.activeThreadId,
    loadMessages: (threadId) => messagesStore.refreshThread(threadId),
    loadSecondaryStores: () => [
      accountsStore.load(),
      mailboxesStore.load(),
      connectionStore.refresh(),
    ],
    runServerSync: runImapSyncOnce,
  });

  async function restoreBackgroundNotifications() {
    try {
      const prefs = await backendGetNotificationPreferences();
      await backendSetBackgroundSync(prefs.enabled);
      if (prefs.enabled) {
        void ensureNotificationPermission().catch((error) => {
          console.warn('notification permission unavailable', error);
        });
      }
    } catch (error) {
      console.warn('background sync unavailable', error);
    }
  }

  function registerMobileLifecycleListeners() {
    const mobileVisibilityHandler = () => {
      if (document.visibilityState === 'visible') {
        void mobileResume.refreshMailState();
      }
    };
    window.addEventListener('focus', mobileVisibilityHandler);
    document.addEventListener('visibilitychange', mobileVisibilityHandler);
    registerDisposer(() => {
      window.removeEventListener('focus', mobileVisibilityHandler);
      document.removeEventListener('visibilitychange', mobileVisibilityHandler);
    });
    const registrations: { name: string; register: () => Promise<Disposer> }[] = [
      { name: 'mobile:resumed', register: () => listen('mobile:resumed', () => void mobileResume.refreshMailState()) },
      {
        name: 'mobile:notification-navigation',
        register: () => listen('mobile:notification-navigation', () => void consumePendingMobileNavigation()),
      },
    ];
    for (const entry of registrations) {
      entry.register().then(registerDisposer, (error) => {
        console.warn(`event listener ${entry.name} failed to register`, error);
      });
    }
  }

  async function connectNotificationRoutes(): Promise<void> {
    if (!iosNotifications) {
      try {
        const { platform } = await backendRuntimeCapabilities();
        if (platform !== 'ios') {
          connectionStore.clearBackendError('notifications');
          return;
        }
        if (isDisposed()) return;
        const { createIosNotificationResponses } = await import('@/mobile/iosNotificationResponses');
        if (isDisposed()) return;
        iosNotifications ??= createIosNotificationResponses({
          t,
          composer,
          connection: connectionStore,
          handleNotificationAction,
          adoptDisposer: registerDisposer,
          isDisposed,
        });
      } catch (error) {
        connectionStore.reportBackendError('notifications', error);
        console.warn('mobile notification bridge failed', error);
        return;
      }
    }
    await iosNotifications.connect();
  }

  async function connectShareTarget(): Promise<void> {
    try {
      const { platform } = await backendRuntimeCapabilities();
      if ((platform !== 'android' && platform !== 'ios') || isDisposed()) return;
      const { installShareTarget } = await import('@/mobile/shareTarget');
      if (isDisposed()) return;
      await installShareTarget({
        composer,
        afterStartup: (task) => startupEvents.push(task),
        warn: (message) => useToast().warning(message),
        adoptDisposer: registerDisposer,
      });
    } catch (error) {
      console.warn('share target failed to start', error);
    }
  }

  async function registerStartupEvents() {
    const toast = useToast();
    const bufferStartupEvent = <T>(handler: (event: Event<T>, receivedAt: number) => unknown) =>
      (event: Event<T>) => {
        const receivedAt = Date.now();
        startupEvents.push(() => handler(event, receivedAt));
      };
    const registrations: { name: string; register: () => Promise<Disposer> }[] = [
      {
        name: 'drafts:changed',
        register: () => listen<{ discard_error?: string; thread_id?: string | null } | null>('drafts:changed', bufferStartupEvent(({ payload }) => {
          void draftsStore.load();
          requestMailRefresh();
          if (payload?.thread_id && payload.thread_id !== threadsStore.activeThreadId && messagesStore.hasThread(payload.thread_id)) {
            void messagesStore.refreshThread(payload.thread_id);
          }
          if (payload?.discard_error) {
            void ensureBackendErrorMessages().finally(() => {
              toast.error(t('drafts.deleteFailed', { error: backendErrorLabel(payload.discard_error) }));
            });
          }
        })),
      },
      {
        name: 'outbox:undo-window',
        register: () => listen<{
          queued_id: string;
          undo_seconds?: number;
        }>('outbox:undo-window', bufferStartupEvent(async (event, receivedAt) => {
          const id = event.payload?.queued_id;
          const seconds = Math.max(1, event.payload?.undo_seconds ?? 5);
          if (!id) return;
          const remaining = receivedAt + seconds * 1000 - Date.now();
          if (remaining <= 0) return;
          toast.info(t('app.mail.undoWindow', { seconds }), {
            timeout: remaining,
            action: {
              label: t('app.mail.undo'),
              present: 'fab',
              handler: async () => {
                try {
                  const draft = await backendUndoOutboxSend(id);
                  await Promise.all([draftsStore.load(), outboxStore.load()]);
                  await composer.openDraft(draft.id);
                  toast.success(t('app.mail.sendCancelled'));
                } catch (err) {
                  toast.error(t('app.mail.cancelFailed', {
                    error: backendErrorLabel(err),
                  }), queuedDraftNeedsOutbox(err) ? {
                    action: {
                      label: t('nav.folders.outbox'),
                      handler: () => router.push({ name: 'outbox' }),
                    },
                  } : {});
                  return false;
                }
              },
            },
          });
        })),
      },
      {
        name: 'mail:focus-thread',
        register: () => listen<BackendNotificationTarget>('mail:focus-thread', bufferStartupEvent(async (event) => {
          if (event.payload?.thread_id) await openNotificationTarget(event.payload);
        })),
      },
      {
        name: 'tray:navigate',
        register: () => listen<{
          destination?: 'inbox' | 'calendar' | 'compose' | 'settings' | 'calendar_settings';
        }>('tray:navigate', bufferStartupEvent(async (event) => {
          switch (event.payload?.destination) {
            case 'calendar':
              await router.push({ name: 'calendar' });
              break;
            case 'compose':
              composer.openNew();
              break;
            case 'settings':
              ui.openSettings();
              break;
            case 'calendar_settings':
              ui.openSettings('calendar');
              break;
            case 'inbox':
            default:
              await router.push({ name: 'inbox' });
              break;
          }
        })),
      },
      {
        name: 'account:permissions-changed',
        register: () => listen(
          'account:permissions-changed',
          bufferStartupEvent(async () => { await accountsStore.load(); }),
        ),
      },
      {
        name: 'account:auth-required',
        register: () => listen<{ account_id: string; error?: string }>(
          'account:auth-required',
          bufferStartupEvent(async (event) => {
            const accountId = event.payload?.account_id;
            if (!accountId) return;
            await accountsStore.load();
          }),
        ),
      },
    ];
    const outcomes = await Promise.allSettled(registrations.map((entry) => entry.register()));
    outcomes.forEach((outcome, index) => {
      if (outcome.status === 'fulfilled') registerDisposer(outcome.value);
      else console.warn(`event listener ${registrations[index]!.name} failed to register`, outcome.reason);
    });
    if (isDisposed()) return;
    const pending = await backendTakePendingNotificationThread();
    if (pending) startupEvents.push(() => openNotificationTarget(pending));
  }

  await registerStartupEvents().catch((error) => console.warn('startup event registration failed', error));
  if (isDisposed()) {
    return {
      flushStartupEvents: async () => {},
      startBackgroundWork: async () => {},
      retryNotifications: async () => {},
    };
  }

  void restoreBackgroundNotifications();
  registerMobileLifecycleListeners();
  void connectNotificationRoutes();
  void connectShareTarget();

  await consumePendingMobileNavigation().catch((error) => {
    console.warn('pending mobile notification action failed', error);
  });

  async function startBackgroundWork() {
    if (isDisposed()) return;
    const lastDiscovery = bootstrapPersistence.lastSignatureDiscoveryAt.read();
    if (!Number.isFinite(lastDiscovery) || Date.now() - lastDiscovery >= SIGNATURE_DISCOVERY_INTERVAL_MS) {
      const scans = accountsStore.accounts.flatMap((account) => {
        const identities = [
          account.email,
          ...aliasesStore.aliasesFor(account.id).map((alias) => alias.email),
        ];
        return identities.map((identityEmail) =>
          signaturesStore.discover(account.id, identityEmail),
        );
      });
      const results = await Promise.allSettled(scans);
      if (isDisposed()) return;
      const suggestionIds = new Set(
        results.flatMap((result) =>
          result.status === 'fulfilled' ? result.value.map((item) => item.id) : [],
        ),
      );
      if (suggestionIds.size > 0) {
        bootstrapPersistence.lastSignatureDiscoveryAt.write(Date.now());
        useToast().info(
          tc('app.signatures.discovered', suggestionIds.size),
          { action: { label: t('common.show'), handler: () => ui.openSettings('signatures') } },
        );
      }
    }

    const runGroupwareSync = async () => {
      try {
        await backendSyncGroupware();
        if (isDisposed()) return;
        await Promise.all([contactsStore.load(), invitesStore.load()]);
      } catch {
        // Configuration and authentication errors are surfaced in account settings.
      } finally {
        if (!isDisposed()) groupwareSyncTimer = window.setTimeout(() => {
          void runGroupwareSync();
        }, GROUPWARE_SYNC_MS);
      }
    };
    void runGroupwareSync();

    try {
      const crashes = await backendPendingCrashReports();
      if (crashes.length > 0 && !isDisposed()) {
        const { showCrashReport } = await import('@/composables/showCrashReport');
        if (!isDisposed()) showCrashReport(crashes.at(-1)!.raw);
      }
    } catch (err) {
      console.warn('crash report check failed', err);
    }
    if (isDisposed()) return;

    const toast = useToast();
    const mod = await import('@tauri-apps/api/event').catch((err) => {
      console.warn('event module unavailable', err);
      return null;
    });

    if (mod && !isDisposed()) {
      const importIcsPath = async (path: string) => {
        try {
          const invite = await backendImportIcsPath(path);
          await invitesStore.load();
          toast.success(
            t('app.ics.imported', { name: invite.summary || invite.uid }),
            {
              action: {
                label: t('common.show'),
                handler: () => router.push({ name: 'inbox' }),
              },
            },
          );
        } catch (err) {
          toast.error(t('app.ics.importFailed', {
            error: backendErrorLabel(err),
          }));
        }
      };

      const DATA_REPAIR_TOAST_GROUP = 'data-repair';
      let dataRepairNoticeShown = false;
      const registrations: { name: string; register: () => Promise<Disposer> }[] = [
        {
          name: 'mail:incoming',
          register: () => mod.listen('mail:incoming', () => {
            requestMailRefresh();
          }),
        },
        {
          name: 'outbox:sent',
          register: () => mod.listen<{ action_type?: string }>('outbox:sent', (event) => {
            const type = event.payload?.action_type;
            if (type && type !== 'send_message') return;
            toast.success(t('app.mail.sent'));
          }),
        },
        {
          name: 'data-repair:progress',
          register: () => mod.listen<DataRepairProgress>('data-repair:progress', (event) => {
            const running = event.payload?.running === true;
            if (running === dataRepairNoticeShown) return;
            dataRepairNoticeShown = running;
            if (!running) {
              toast.dismissGroup(DATA_REPAIR_TOAST_GROUP);
              return;
            }
            toast.info(t('app.dataRepair.running'), {
              timeout: 0,
              groupKey: DATA_REPAIR_TOAST_GROUP,
            });
          }),
        },
        {
          name: 'snooze:released',
          register: () => mod.listen('snooze:released', () => {
            requestMailRefresh();
          }),
        },
        {
          name: 'followup:due',
          register: () => mod.listen<{ count?: number }>('followup:due', (event) => {
            void threadsStore.refreshHead();
            void followUpsStore.load();
            const dueCount = event.payload?.count ?? 1;
            toast.info(tc('app.followUps.due', dueCount), {
              action: {
                label: t('common.show'),
                handler: openWaitingForReply,
              },
            });
          }),
        },
        {
          name: 'calendar:reminder',
          register: () => mod.listen<CalendarReminderPayload>('calendar:reminder', async (event) => {
            if (!event.payload?.event_id) return;
            const { showCalendarReminder } = await import('@/utils/calendarReminderToast');
            showCalendarReminder(event.payload, (name) => router.push({ name }));
          }),
        },
        {
          name: 'notification:action',
          register: async () =>
            (await import('@/mobile/notificationActions')).listenForPluginActions(handleNotificationAction),
        },
        {
          name: 'mailto:open',
          register: () => installMailtoOpenHandler((target) => {
            composer.openEmail(target.recipients, { subject: target.subject, body: target.body });
          }),
        },
        {
          name: 'satchel-link:open',
          register: () => installMessageLinkOpenHandler((link) => void messageLinks.open(link)),
        },
        {
          name: 'ics:open-with',
          register: () => mod.listen('ics:open-with', async () => {
            await drainPendingIcsPaths(backendTakePendingOpenWith, importIcsPath);
          }),
        },
      ];

      const outcomes = await Promise.allSettled(registrations.map((entry) => entry.register()));
      outcomes.forEach((outcome, index) => {
        const name = registrations[index]!.name;
        if (outcome.status === 'fulfilled') registerDisposer(outcome.value);
        else console.warn(`event listener ${name} failed to register`, outcome.reason);
      });

      if (!isDisposed()) {
        try {
          await drainPendingIcsPaths(backendTakePendingOpenWith, importIcsPath);
        } catch (err) {
          console.warn('pending ics paths could not be drained', err);
        }
      }
    }
    if (isDisposed()) return;

    const scheduleNext = (delayMs: number) => {
      if (isDisposed()) return;
      if (imapAutoSyncTimer !== null) {
        window.clearTimeout(imapAutoSyncTimer);
      }
      imapAutoSyncTimer = window.setTimeout(() => {
        void runAutoSync();
      }, delayMs);
    };

    const runAutoSync = async () => {
      if (imapAutoSyncRunning) {
        scheduleNext(IMAP_SYNC_FAST_MS);
        return;
      }

      imapAutoSyncRunning = true;
      try {
        const summary = await runImapSyncOnce();
        if (isDisposed()) return;
        connectionStore.applySyncSummary(summary);
        void accountQuotaStore.load();
        if (summary.messages_synced > 0) {
          await Promise.all([threadsStore.refreshHead({ revalidateCachedRows: true }), mailboxesStore.load()]);
        }
        connectionStore.reportSyncFailures(summary.failures);
        if (summary.backfill_pending_accounts > 0) {
          scheduleNext(IMAP_SYNC_FAST_MS);
        } else {
          scheduleNext(IMAP_SYNC_IDLE_MS);
        }
      } catch (err) {
        connectionStore.reportBackendError('sync', err);
        scheduleNext(IMAP_SYNC_FAST_MS);
      } finally {
        imapAutoSyncRunning = false;
      }
    };

    void runAutoSync();
  }

  return {
    flushStartupEvents: () => startupEvents.flush(),
    startBackgroundWork,
    retryNotifications: () => (iosNotifications ? iosNotifications.redeliver() : connectNotificationRoutes()),
  };
}
