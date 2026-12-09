import { defineStore } from 'pinia';
import { reactive, ref } from 'vue';
import {
  backendCommandsAvailable,
  backendDiscardChatReplyDrafts,
  backendGetChatMeta,
  backendListThreads,
  backendSendChatMessage,
  backendUnlockChatKey,
  type BackendChatMeta,
  type BackendSendMessageResult,
} from '@/services/backend';
import { toThreadModel } from '@/utils/threadList';
import type { Thread } from '@/types/mail';
import { useAccountsStore } from './accounts';
import { orderedLoad } from './internal/orderedLoad';

export type ChatMeta = BackendChatMeta;

/** What the sender saw and agreed to before a chat reply goes out. */
export interface ChatSendChoices {
  /** Exactly these recipients; the backend refuses any others. */
  expectedRecipients: string[];
  /** Recipients that differ from the last reply were confirmed. */
  confirmRecipients: boolean;
  /** Plain text in a chat that was encrypted was confirmed. */
  allowPlaintext: boolean;
  /** Encrypted but unsigned, after declining to unlock the key. */
  allowUnsigned: boolean;
}

/** One page is the whole list: a person has dozens of chats, not thousands. */
const CHAT_PAGE = 200;

/**
 * Labs → Chats. The list is the thread list scoped to chat threads
 * (`mailbox_kind: "chat"`); the messages stay in the message store. Only the
 * Chats view imports this store, so nothing of it loads while the flag is off.
 */
export const useChatsStore = defineStore('chats', () => {
  const accounts = useAccountsStore();
  const items = ref<Thread[]>([]);
  const loaded = ref(false);
  const drafts = reactive(new Map<string, string>());
  const loader = orderedLoad();
  const { loading, loadFailed } = loader;

  async function load() {
    if (!backendCommandsAvailable()) {
      loaded.value = true;
      return;
    }
    await loader.load(
      () => backendListThreads({ mailbox_kind: 'chat', limit: CHAT_PAGE }),
      (page) => { items.value = page.threads.map((row) => toThreadModel(row, accounts.accounts)); },
    );
    loaded.value = true;
  }

  /** Unsent notification replies already put into a composer. */
  const taken = new Map<string, Set<string>>();

  async function meta(threadId: string): Promise<ChatMeta> {
    const next = await backendGetChatMeta(threadId);
    const seen = taken.get(threadId) ?? new Set<string>();
    const fresh = next.reply_drafts.filter((reply) => !seen.has(reply.id));
    if (fresh.length) {
      drafts.set(threadId, [drafts.get(threadId), ...fresh.map((reply) => reply.text)].filter(Boolean).join('\n'));
      fresh.forEach((reply) => seen.add(reply.id));
      taken.set(threadId, seen);
    }
    return next;
  }

  /** The replies the composer holds now. */
  function takenIds(threadId: string): string[] {
    return [...(taken.get(threadId) ?? [])];
  }

  /** The backend keeps a taken reply until it is sent or cleared. */
  function discard(replyIds: string[]) {
    // A failed discard only means the line is offered again after a restart.
    if (replyIds.length) void backendDiscardChatReplyDrafts(replyIds).catch(() => {});
  }

  /** Clear what a successful send covered; a reply kept meanwhile stays. */
  function settleSent(threadId: string, submitted: string, replyIds: string[]) {
    const now = drafts.get(threadId);
    if (now === submitted) drafts.delete(threadId);
    else if (submitted && now?.startsWith(`${submitted}\n`)) drafts.set(threadId, now.slice(submitted.length + 1));
    discard(replyIds);
  }

  function setDraft(threadId: string, text: string) {
    if (text) {
      drafts.set(threadId, text);
      return;
    }
    drafts.delete(threadId);
    discard(takenIds(threadId));
  }

  async function send(threadId: string, text: string, choices: ChatSendChoices): Promise<BackendSendMessageResult> {
    const result = await loader.mutate(() => backendSendChatMessage(threadId, text, {
      expected_recipients: choices.expectedRecipients,
      confirm_recipients: choices.confirmRecipients,
      allow_plaintext: choices.allowPlaintext,
      allow_unsigned: choices.allowUnsigned,
    }));
    void load();
    return result;
  }

  /** Read locally the moment the chat is read; the thread action saves it. */
  function markRead(threadId: string) {
    const chat = items.value.find((item) => item.id === threadId);
    if (chat) chat.unreadCount = 0;
  }

  /** Unlock the own key for signing; without a passphrase, try what is stored. */
  async function unlockKey(keyId: string, passphrase?: string): Promise<void> {
    await backendUnlockChatKey(keyId, passphrase);
  }

  return { items, loaded, loading, loadFailed, drafts, load, meta, send, unlockKey, markRead, setDraft, takenIds, settleSent };
});
