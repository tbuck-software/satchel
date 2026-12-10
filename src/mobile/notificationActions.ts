import type { Router } from 'vue-router';
import {
  backendDismissMobileNotifications,
  backendNotificationReplyTarget,
  type BackendNotificationTarget,
} from '@/services/backend';
import { useToast } from '@/composables/useToast';
import type { useThreadActions } from '@/composables/useThreadActions';
import { t } from '@/i18n/runtime';
import type { NotificationActionOutcome } from '@/mobile/iosNotificationResponses';
import { nativeReceipts } from '@/mobile/nativeReceipts';
import type { ComposerRequest, useComposerStore } from '@/stores/composer';
import type { useThreadsStore } from '@/stores/threads';
import {
  MAIL_ACTION_TYPE,
  MAIL_ACTIONS,
  MAIL_OTP_ACTION_TYPE,
  notificationAction,
  notificationReplyText,
  notificationThreadId,
  type NotificationActionPayload,
} from '@/utils/notificationNavigation';
import { openNotificationTarget } from '@/utils/notificationTarget';

/*
 * What a mobile notification's buttons and tap do. Loaded on demand, so none
 * of it is in the startup bundle.
 */

/** What the bootstrap lends the actions. */
export interface NotificationActionHost {
  router: Router;
  composer: ReturnType<typeof useComposerStore>;
  threads: Pick<ReturnType<typeof useThreadsStore>, 'ensureThreadLoaded'>;
  actions: Pick<ReturnType<typeof useThreadActions>, 'archive' | 'setRead'>;
}

/**
 * The backend says the mail is gone. Nothing a retry could change, so the
 * response is final; the notification goes too, and the user learns why
 * nothing happened.
 */
async function settleMissingThread(threadId: string): Promise<NotificationActionOutcome> {
  useToast().info(t('app.notifications.mailGone'));
  await backendDismissMobileNotifications([threadId]).catch(() => {});
  return 'done';
}

/**
 * Act on a notification without making the user open the app first.
 *
 * Filing and marking read finish in place; only replying needs the composer,
 * because a reply the user cannot see before it leaves is not a favour. The
 * text they typed into the notification is carried into it.
 */
export async function handleNotificationAction(
  { router, composer, threads, actions }: NotificationActionHost,
  notification: NotificationActionPayload,
  threadId: string,
): Promise<NotificationActionOutcome> {
  const receipts = nativeReceipts(composer);
  const action = notificationAction(notification);
  const sourceId = typeof notification.responseId === 'string' ? notification.responseId : undefined;
  // A reply stored or declined before a lost ACK: only the ACK is owed.
  if (action === MAIL_ACTIONS.reply && sourceId && receipts.isStored(sourceId)) return 'done';

  if (action === MAIL_ACTIONS.archive) {
    if ((await threads.ensureThreadLoaded(threadId)) === 'missing') return settleMissingThread(threadId);
    if (!(await actions.archive([threadId]))) return 'failed';
    await backendDismissMobileNotifications([threadId]).catch(() => {});
    return 'done';
  }
  if (action === MAIL_ACTIONS.read) {
    if ((await threads.ensureThreadLoaded(threadId)) === 'missing') return settleMissingThread(threadId);
    return (await actions.setRead([threadId], true)) ? 'done' : 'failed';
  }

  let replyToMessageId: string | undefined;
  if (action === MAIL_ACTIONS.reply) {
    await threads.ensureThreadLoaded(threadId);
    let target: BackendNotificationTarget;
    try {
      target = await backendNotificationReplyTarget(
        threadId,
        typeof notification.messageId === 'string' ? notification.messageId : null,
        notification.chat === true,
        notificationReplyText(notification),
      );
    } catch (error) {
      // It may be a chat: no mail composer without an answer.
      console.warn('notification reply target unavailable', error);
      await router.push({ name: 'thread', params: { id: threadId } });
      return 'failed';
    }
    if (target.action === 'chat') {
      // The backend keeps the line now; a replay must not hand it over again.
      receipts.markStored(sourceId);
      await openNotificationTarget(router, composer, target);
      await backendDismissMobileNotifications([threadId]).catch(() => {});
      return 'done';
    }
    replyToMessageId = target.message_id ?? undefined;
  }
  // Reply, or a plain tap on the body: both land in the conversation. The
  // route renders immediately and loads a missing thread by id itself.
  await router.push({ name: 'thread', params: { id: threadId } });
  if (action === MAIL_ACTIONS.reply) {
    // Opened rather than sent: a reply the user cannot re-read before it
    // leaves is not a favour, and the notification field has no formatting,
    // no recipient list and no signature.
    const reply: ComposerRequest = {
      mode: 'reply',
      threadId,
      replyToMessageId,
      body: notificationReplyText(notification),
      unsavedContent: true,
      ...(sourceId ? { sourceId } : {}),
    };
    const opened = await composer.openWithOutcome(reply);
    // Nobody answered the replacement question, or the user agreed but the
    // open draft could not be saved: the reply text exists nowhere else yet.
    if (opened === 'unsaved' || opened === 'interrupted') return opened;
    if (opened !== 'opened') {
      receipts.markStored(sourceId);
      return 'cancelled';
    }
    // 'done' ACKs the response, so the composer has to hold the text on disk first.
    await receipts.whenStored(reply);
    await backendDismissMobileNotifications([threadId]).catch(() => {});
  }
  return 'done';
}

/** Draws the buttons on plugin notifications and listens for them. */
export async function listenForPluginActions(
  respond: (notification: NotificationActionPayload, threadId: string) => unknown,
): Promise<() => Promise<void>> {
  const { onAction, registerActionTypes } = await import('@tauri-apps/plugin-notification');
  // Without a registered type a notification is body-only; it must precede `onAction`.
  await registerActionTypes([
    {
      id: MAIL_ACTION_TYPE,
      actions: [
        { id: MAIL_ACTIONS.archive, title: t('common.done') },
        { id: MAIL_ACTIONS.read, title: t('app.notifications.read') },
        {
          id: MAIL_ACTIONS.reply,
          title: t('common.reply'),
          foreground: true,
          input: true,
          inputButtonTitle: t('ui.send'),
          inputPlaceholder: t('app.notifications.replyPlaceholder'),
        },
      ],
    },
    {
      id: MAIL_OTP_ACTION_TYPE,
      actions: [
        { id: MAIL_ACTIONS.copyOtp, title: t('nativeUi.notifications.copyCode') },
        { id: MAIL_ACTIONS.archive, title: t('common.done') },
        { id: MAIL_ACTIONS.read, title: t('app.notifications.read') },
      ],
    },
  ]);
  const listener = await onAction((notification) => {
    const threadId = notificationThreadId(notification);
    if (threadId) void respond(notification, threadId);
  });
  return () => listener.unregister();
}
