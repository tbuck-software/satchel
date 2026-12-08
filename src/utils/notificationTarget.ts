import type { Router } from 'vue-router';
import type { BackendNotificationTarget } from '@/services/backend';
import type { useComposerStore } from '@/stores/composer';

/**
 * A click on a desktop banner. `reply` opens the reply composer for exactly
 * the announced message, `chat` the chat conversation when Chats is on; no
 * text ever travels with it.
 */
export async function openNotificationTarget(
  router: Router,
  composer: ReturnType<typeof useComposerStore>,
  target: BackendNotificationTarget,
) {
  const id = target.thread_id;
  if (target.action === 'chat' && router.hasRoute('chats')) {
    await router.push({ name: 'chats', query: { thread: id } });
    return;
  }
  await router.push({ name: 'thread', params: { id } });
  if (target.action === 'reply' && target.message_id) {
    await composer.openWithOutcome({ mode: 'reply', threadId: id, replyToMessageId: target.message_id });
  }
}
