import type { Router } from 'vue-router';
import type { BackendNotificationTarget } from '@/services/backend';
import type { useComposerStore } from '@/stores/composer';

/** How long a click waits for Labs to register the chat route before using the thread. */
const CHATS_WAIT_MS = 3000;

/**
 * A cold start can deliver the click before Labs has read its flags and added
 * `/chats`. Wait for that, bounded; false when Chats is off or too slow.
 */
async function chatsRouteReady(router: Router): Promise<boolean> {
  if (router.hasRoute('chats')) return true;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timeout = new Promise<false>((resolve) => {
    timer = setTimeout(() => resolve(false), CHATS_WAIT_MS);
  });
  const ready = (async () => {
    const [{ useLabsStore }, { whenLabsActivated }] = await Promise.all([
      import('@/stores/labs'),
      import('@/labs/activation'),
    ]);
    const labs = useLabsStore();
    await labs.loadOnce();
    if (!labs.isEnabled('chats')) return false;
    await whenLabsActivated('chats');
    return router.hasRoute('chats');
  })().catch(() => false);
  try {
    return await Promise.race([ready, timeout]);
  } finally {
    clearTimeout(timer);
  }
}

/**
 * A click on a desktop banner. `calendar` opens the reminded event, `reply` opens the reply composer for exactly
 * the announced message, `chat` the chat conversation when Chats is on; no
 * text ever travels with it.
 */
export async function openNotificationTarget(
  router: Router,
  composer: ReturnType<typeof useComposerStore>,
  target: BackendNotificationTarget,
) {
  const id = target.thread_id;
  if (target.action === 'calendar') {
    // Strings and store load with the first calendar click, not at startup.
    const { openCalendarEvent } = await import('@/utils/calendarReminderToast');
    openCalendarEvent(id, (name) => router.push({ name }), target.message_id);
    return;
  }
  if (target.action === 'chat' && await chatsRouteReady(router)) {
    await router.push({ name: 'chats', query: { thread: id } });
    // An already open chat would not read a line just kept for it.
    const { useChatsStore } = await import('@/stores/chats');
    await useChatsStore().meta(id).catch(() => {});
    return;
  }
  await router.push({ name: 'thread', params: { id } });
  if (target.action === 'reply' && target.message_id) {
    await composer.openWithOutcome({ mode: 'reply', threadId: id, replyToMessageId: target.message_id });
  }
}
