<script setup lang="ts">
import AppButton from '@/components/ui/AppButton.vue';
import IconButton from '@/components/ui/IconButton.vue';
import { computed, nextTick, onBeforeUnmount, onMounted, provide, ref, shallowRef, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { Check, ChevronLeft, ChevronsUpDown, Clock } from 'lucide';
import { useAccountsStore } from '@/stores/accounts';
import { useConnectionStore } from '@/stores/connection';
import { useMessagesStore } from '@/stores/messages';
import { useSettingsStore } from '@/stores/settings';
import { useMailboxesStore } from '@/stores/mailboxes';
import { useThreadsStore } from '@/stores/threads';
import { useTopicsStore } from '@/stores/topics';
import { useUiStore } from '@/stores/ui';
import { useComposerStore } from '@/stores/composer';
import { useDraftActions } from '@/composables/useDraftActions';
import { useThreadReply } from '@/composables/useThreadReply';
import { useThreadActions } from '@/composables/useThreadActions';
import { useSenderSweep } from '@/composables/useSenderSweep';
import { useTaskEditor } from '@/composables/useTaskEditor';
import { useMessageLinks } from '@/composables/useMessageLinks';
import { useAttachmentActions } from '@/composables/useAttachmentActions';
import { perfStart } from '@/utils/perf';
import { scheduleIdleWork } from '@/utils/idleWork';
import { saveTextExport } from '@/utils/saveTextExport';
import { showInFolderAction } from '@/utils/showInFolderAction';
import ErrorState from '@/components/ui/ErrorState.vue';
import AppBanner from '@/components/ui/AppBanner.vue';
import { useShortcutHints } from '@/composables/useShortcutHints';
import { offersNotSpam } from '@/utils/threadList';
import ThreadMessageList from './ThreadMessageList.vue';
import ThreadSelectionSummary from './ThreadSelectionSummary.vue';
import ThreadPaneSkeleton from './ThreadPaneSkeleton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import ListRowButton from '@/components/ui/ListRowButton.vue';
import { threadActionTargets } from '@/composables/threadActionTargets';
import ThreadToolbar from './ThreadToolbar.vue';
import ThreadPrintSheet from './ThreadPrintSheet.vue';
import ThreadMobileActions from './ThreadMobileActions.vue';
import ThreadReplyBar from './ThreadReplyBar.vue';
import TopicChip from '@/components/topics/TopicChip.vue';
import TopicMembershipState from '@/components/topics/TopicMembershipState.vue';
import { useRouter } from 'vue-router';
import PluginSlotHost from '@/components/plugins/PluginSlotHost.vue';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { isOwnEmail } from '@/utils/mailIdentity';
import { threadMessageVisibility } from '@/utils/threadMessageVisibility';
import { formatListTime, formatMessageTimestamp } from '@/utils/listTime';
import { draftPreviewText } from '@/utils/draftPreview';
import {
  buildThreadExportDescriptor,
  selectThreadExportMessages,
} from '@/utils/threadExport';
import { registerThreadMessageKeyboardNavigation } from '@/composables/useThreadMessageKeyboardNavigation';
import { registerThreadReaderCommands } from '@/composables/useThreadReaderCommands';
import { useToast } from '@/composables/useToast';
import { useReaderSelectAll } from '@/composables/useReaderSelectAll';
import { useReaderFind } from '@/composables/useReaderFind';
import ThreadFindBar from '@/components/mail/ThreadFindBar.vue';
import { FIND_AUTO_DOWNLOAD_MAX_BYTES, findTextOf, isTextMime } from '@/utils/attachmentText';
import { shownAttachments } from '@/utils/messageAttachments';
import { refreshToastClearance } from '@/composables/useToastClearance';
import { usePrompt } from '@/composables/usePrompt';
import { useConfirm } from '@/composables/useConfirm';
import type { Message } from '@/types/mail';
import { inlineMessageMenuIds, THREAD_MESSAGE_MENU, type MessageMenu } from './threadMessageMenu';
import { defineAsyncSurface } from '@/composables/useFocusReturn';
import { anchorFromEvent } from '@/utils/eventAnchor';
import { chooseCopyFormat, copyFormat, readCopySelection, useMessageCopy, type CopySelection } from '@/composables/useMessageCopy';
import { copyScopeMessages, summarizeCopyScope, type CopyFormat, type CopyScope } from '@/utils/threadCopy';

const ThreadMenuSheet = defineAsyncSurface(() => import('./ThreadMenuSheet.vue'));

const props = defineProps<{
  threadId?: string;
  showBack?: boolean;
  /** Keep only the latest real message and the drafts visible initially. */
  collapseToLatest?: boolean;
  /** Where this thread sits in the list that opened it, 1-based. */
  position?: number;
  total?: number;
}>();

const emit = defineEmits<{
  back: [];
  previous: [];
  next: [];
}>();

const messagesStore = useMessagesStore();
const settings = useSettingsStore();
const mailboxesStore = useMailboxesStore();
const threadsStore = useThreadsStore();
const threadActions = useThreadActions();
const messageLinks = useMessageLinks();
const draftActions = useDraftActions();
const threadReply = useThreadReply();
const attachmentActions = useAttachmentActions();
const accountsStore = useAccountsStore();
const connection = useConnectionStore();
const topicsStore = useTopicsStore();
const router = useRouter();
const ui = useUiStore();
const composer = useComposerStore();
const toast = useToast();
const prompt = usePrompt();
const confirmDialog = useConfirm();
const { d, locale, t } = useI18n();
const expandedThread = ref(false);
const printActive = ref(false);
const printSubject = ref('');
const printMessages = ref<Message[]>([]);
let printRequest: symbol | null = null;
const PRINT_CLEANUP_FALLBACK_MS = 60_000;
let printCleanupTimer: number | null = null;
let printPreviousTitle: string | null = null;

const thread = computed(() => (props.threadId ? threadsStore.find(props.threadId) : undefined));
const threadTopics = computed(() => {
  if (!props.threadId) return [];
  return topicsStore
    .topicIdsFor('thread', props.threadId)
    .map((id) => topicsStore.byId(id))
    .filter((topic): topic is NonNullable<typeof topic> => topic !== undefined);
});
const messages = computed(() => (props.threadId ? messagesStore.getByThread(props.threadId) : [])
  .filter(message => !message.isDraft || !draftActions.isBusy(message.id)));
const messagesLoading = computed(() =>
  props.threadId ? messagesStore.isLoading?.(props.threadId) ?? false : false,
);
/*
 * A few earlier messages arrive as folded rows in place: a button that hides
 * one message costs the same click and shows less than the row would.
 */
const INLINE_FOLDED_LIMIT = 3;
const messageVisibility = computed(() =>
  threadMessageVisibility(messages.value, {
    expanded: expandedThread.value,
    inlineFoldedLimit: INLINE_FOLDED_LIMIT,
    collapseToLatest: Boolean(props.collapseToLatest),
    isOwnMessage: (message) => isOwnEmail(accountsStore.accounts, message.from.email),
  }),
);
const hiddenMessageCount = computed(() => messageVisibility.value.hiddenMessageCount);
// An unsent draft is not a message of the conversation; it gets its own count.
const sentMessageCount = computed(() => messages.value.filter((message) => !message.isDraft).length);
const draftMessageCount = computed(() => messages.value.length - sentMessageCount.value);
const visibleMessages = computed(() => messageVisibility.value.visibleMessages);
const draftMessages = computed(() => messageVisibility.value.draftMessages);

const threadAccount = computed(() =>
  accountsStore.accounts.find((account) => account.id === thread.value?.accountId),
);
const canReply = computed(() => accountsStore.capabilitiesFor(threadAccount.value).can_reply);
/**
 * The newest unsent draft. While it exists it is the reply: the foot shows
 * it, and Reply (`r`) opens it — see useThreadReply.
 */
const resumableDraft = computed(() => messages.value.filter((message) => message.isDraft && !message.contentError).at(-1));
// While the composer answers this thread it is the reply; a launcher under it
// would offer the same answer a second time.
const composingHere = computed(() => {
  const request = composer.request;
  if (!props.threadId || !request || request.threadId !== props.threadId) return false;
  return request.mode === 'reply' || request.mode === 'reply-all';
});
const showReplyFoot = computed(() => canReply.value && !ui.isMobile && !composingHere.value);
const footDraft = computed(() => (showReplyFoot.value ? resumableDraft.value ?? null : null));
const footDraftView = computed(() => {
  const draft = footDraft.value;
  if (!draft) return null;
  return {
    preview: draftPreviewText(draft).replace(/\s+/g, ' '),
    savedAt: formatListTime(draft.timestamp),
    busy: draftActions.isBusy(draft.id),
  };
});
const listedDrafts = computed(() => draftMessages.value.filter((message) => message.id !== footDraft.value?.id));

/*
 * The phone's one overflow menu opens from More in the bottom bar: the thread's actions
 * and the newest message's, which that message reports here. Which other
 * messages keep a ⋯ beside their sender is inlineMessageMenuIds' rule.
 */
const sentMessageIds = computed(() => messages.value.filter((message) => !message.isDraft).map((message) => message.id));
const threadMenuMessage = shallowRef<MessageMenu | null>(null);
provide(THREAD_MESSAGE_MENU, {
  hostId: computed(() => (ui.isMobile ? sentMessageIds.value.at(-1) ?? '' : '')),
  inlineIds: computed(() => inlineMessageMenuIds(sentMessageIds.value)),
  menu: threadMenuMessage,
});
const threadMenuOpen = ref(false);
const threadMenuUsed = ref(false);
watch(threadMenuOpen, (open) => { if (open) threadMenuUsed.value = true; });
/** Selected, but its load waits for the selection to settle. */
const awaitingMessages = ref(false);
const initialMessagesLoading = computed(() =>
  (messagesLoading.value || awaitingMessages.value)
  && (
    messages.value.length === 0
    || [...visibleMessages.value, ...draftMessages.value]
      .some((message) => message.bodyLoaded === false)
  ),
);
/**
 * A failed message load empties the thread, which otherwise renders as a blank
 * canvas under the header — the same lie the empty thread list used to tell.
 */
const messagesError = computed(() =>
  messages.value.length === 0 ? connection.backendErrorFor('messages') : null,
);
const renderedMessageIds = computed(() => [
  ...visibleMessages.value,
  ...draftMessages.value,
].map((message) => message.id));
// The draft the reply foot stands for has no card to move to.
const messageTargets = computed(() => [
  ...messages.value.filter((message) => !message.isDraft),
  ...messages.value.filter((message) => message.isDraft && message.id !== footDraft.value?.id),
]);
const focusedMessageId = ref('');
const messageKeyboardActive = ref(false);
/**
 * Messages opened or folded by hand. Everything else follows the default: the
 * messages shown before the thread is expanded are open, the earlier ones
 * arrive folded — moving through a long thread must not render all of it.
 */
const messageOpenOverrides = ref<Map<string, boolean>>(new Map());
const defaultOpenMessageIds = computed(() => {
  const initial = threadMessageVisibility(messages.value, {
    expanded: false,
    collapseToLatest: Boolean(props.collapseToLatest),
    isOwnMessage: (message) => isOwnEmail(accountsStore.accounts, message.from.email),
  });
  return new Set([...initial.visibleMessages, ...initial.draftMessages].map((message) => message.id));
});

function isMessageOpen(messageId: string): boolean {
  return messageOpenOverrides.value.get(messageId) ?? defaultOpenMessageIds.value.has(messageId);
}

/* A draft is a card, not a message: it has no folded form. */
const foldableMessages = computed(() => messageTargets.value.filter((message) => !message.isDraft));
const collapsedMessageIds = computed(() => new Set(
  foldableMessages.value.filter((message) => !isMessageOpen(message.id)).map((message) => message.id),
));

function setMessagesOpen(messageIds: string[], open: boolean) {
  const next = new Map(messageOpenOverrides.value);
  for (const id of messageIds) {
    next.set(id, open);
    // An opened message waits for the observer before it mounts a renderer.
    if (open) viewportStates.delete(id);
  }
  messageOpenOverrides.value = next;
}

/*
 * Renderers mount only for open messages near the viewport (one screen above
 * and below). Without an IntersectionObserver every open message counts.
 */
const scrollRoot = ref<HTMLElement | null>(null);
const viewportStates = new Map<string, boolean>();
const viewportVersion = shallowRef(0);
let viewportObserver: IntersectionObserver | null = null;

function isNearViewport(messageId: string): boolean {
  void viewportVersion.value;
  if (typeof IntersectionObserver === 'undefined') return true;
  if (messageId === focusedMessageId.value) return true;
  return viewportStates.get(messageId) ?? defaultOpenMessageIds.value.has(messageId);
}

const bodyMountedIds = computed(() => new Set(
  renderedMessageIds.value.filter((id) => isMessageOpen(id) && isNearViewport(id)),
));

function observeMessages() {
  if (!scrollRoot.value || typeof IntersectionObserver === 'undefined') return;
  viewportObserver?.disconnect();
  viewportObserver = new IntersectionObserver((entries) => {
    let changed = false;
    for (const entry of entries) {
      const id = (entry.target as HTMLElement).dataset.threadMessageId;
      if (!id || viewportStates.get(id) === entry.isIntersecting) continue;
      viewportStates.set(id, entry.isIntersecting);
      changed = true;
    }
    if (changed) viewportVersion.value += 1;
  }, { root: scrollRoot.value, rootMargin: '100% 0px' });
  for (const element of scrollRoot.value.querySelectorAll<HTMLElement>('[data-thread-message-id]')) {
    viewportObserver.observe(element);
  }
}

watch(
  () => `${renderedMessageIds.value.join('\u0000')}\u0001${[...collapsedMessageIds.value].join('\u0000')}`,
  observeMessages,
  { flush: 'post' },
);
onMounted(observeMessages);
onBeforeUnmount(() => viewportObserver?.disconnect());

/*
 * The reply bar follows the end of the thread and, once the thread is taller
 * than the pane, sticks to the foot of the scroll area, so its own box is the
 * room the last message scrolls up into; its measured height is the scroll
 * padding that keeps a message revealed from the keyboard from stopping
 * underneath it. In a short thread it moves whenever the content above it
 * changes height, and the toast stack has to hear about that to stay off it.
 *
 * With an unsent draft the bar is that draft, tinted, with its first line:
 * the way back in stays in sight however far up you read, and the thread
 * loses its card for it. Reply all and Forward stay in the toolbar menu and
 * on their keys.
 */
/** The reader offers the reply itself — the foot, a draft card, or the open composer. */
const replyInReader = computed(() =>
  showReplyFoot.value || (canReply.value && (Boolean(resumableDraft.value) || composingHere.value)));
const replyFoot = ref<HTMLElement | null>(null);
const readingColumn = ref<HTMLElement | null>(null);
useReaderSelectAll({ root: readingColumn, focusedMessageId, enabled: () => !ui.modalOpen });

/** Polls for something a reveal is waiting to mount; null once the wait runs out. */
function untilFound<T>(get: () => T | null | undefined, timeout = 2000): Promise<T | null> {
  const started = performance.now();
  return new Promise((resolve) => {
    const poll = () => {
      const value = get();
      if (value) resolve(value);
      else if (performance.now() - started > timeout) resolve(null);
      else requestAnimationFrame(poll);
    };
    poll();
  });
}

/** Opens the message and its quoted history so a match inside it is on the page. */
async function revealForFind(messageId: string) {
  expandedThread.value = true;
  setMessagesOpen([messageId], true);
  // The focused message always keeps its renderer mounted.
  focusedMessageId.value = messageId;
  await nextTick();
  const element = await untilFound(() => readingColumn.value
    ?.querySelector<HTMLElement>(`[data-thread-message-id="${CSS.escape(messageId)}"]`));
  if (!element) return;
  element.scrollIntoView?.({ block: 'nearest' });
  await untilFound(() => element.querySelector('[data-reader-body]'));
  for (const details of element.querySelectorAll<HTMLDetailsElement>('details.quote-part')) details.open = true;
}

async function attachmentText(id: string, generation: number | null, download: boolean): Promise<string | null> {
  const data = download
    ? await attachmentActions.downloadAttachment(id)
    : await attachmentActions.downloadAttachmentWithin(id, FIND_AUTO_DOWNLOAD_MAX_BYTES);
  return findTextOf(data, generation, () => {
    if (props.threadId) void messagesStore.refreshThread(props.threadId);
  });
}

// Counted in the messages' own text, so folded and not yet mounted ones count too.
const find = useReaderFind(readingColumn, {
  async messages() {
    const sent = messages.value.filter((message) => !message.isDraft);
    let loaded: readonly Message[] = sent;
    if (props.threadId) {
      try {
        loaded = await messagesStore.messagesForExport(props.threadId, sent.map((message) => message.id));
      } catch {
        // A body that will not load is searched as far as it got.
      }
    }
    // Folded messages have not listed their files yet.
    return (await messagesStore.withListedAttachments(loaded)).map((message) => ({
      id: message.id,
      html: message.bodyHtml,
      text: message.bodyText ?? '',
      attachments: shownAttachments(message).map((attachment) => {
        const generation = message.remoteUidValidity ?? null;
        return {
          id: attachment.id,
          name: attachment.filename,
          generation,
          read: isTextMime(attachment.contentType)
            ? (download: boolean) => attachmentText(attachment.id, generation, download)
            : undefined,
        };
      }),
    }));
  },
  reveal: revealForFind,
});
watch(
  () => messages.value.map((message) =>
    `${message.id}:${message.remoteUidValidity}:${message.bodyLoaded}:${message.attachments.length}`).join('|'),
  () => find.refreshSource(),
);
const findBar = ref<InstanceType<typeof ThreadFindBar> | null>(null);
/** False while several threads are selected: the reader is hidden then and Cmd+F belongs to the palette. */
function openFind(): boolean {
  if (showSelectionSummary.value) return false;
  find.open();
  findBar.value?.focus();
  // The bar mounts on the next tick; `focus` above only reaches one already there.
  void nextTick(() => findBar.value?.focus());
  return true;
}
function dismissFind() {
  find.close();
  // Back to the message the reader was on, so the next key lands in the conversation.
  void nextTick(() => {
    const column = readingColumn.value;
    const target = column?.querySelector<HTMLElement>(`[data-thread-message-id="${CSS.escape(focusedMessageId.value)}"]`)
      ?? column?.querySelector<HTMLElement>('[data-thread-message-id]');
    target?.focus({ preventScroll: true });
  });
}
function closeFind(): boolean {
  if (!find.isOpen.value) return false;
  dismissFind();
  return true;
}
// Back closes the bar before it leaves the conversation.
onBeforeUnmount(ui.registerBackNavigation({ isOpen: () => find.isOpen.value, dismiss: dismissFind }));
const replyFootHeight = ref(0);
let replyFootObserver: ResizeObserver | null = null;

function defaultFocusedMessageId(): string {
  const targets = messageTargets.value;
  return targets.filter((message) => !message.isDraft && !message.isRead).at(-1)?.id
    ?? targets.at(-1)?.id
    ?? '';
}

function ensureFocusedMessage(): string {
  if (messageTargets.value.some((message) => message.id === focusedMessageId.value)) {
    return focusedMessageId.value;
  }
  focusedMessageId.value = defaultFocusedMessageId();
  return focusedMessageId.value;
}

async function revealFocusedMessage() {
  await nextTick();
  const target = Array.from(document.querySelectorAll<HTMLElement>('[data-thread-message-id]'))
    .find((element) => element.dataset.threadMessageId === focusedMessageId.value);
  if (!target) return;
  target.focus({ preventScroll: true });
  target.scrollIntoView({ block: 'nearest' });
}

function moveMessageFocus(delta: 1 | -1): boolean {
  const targets = messageTargets.value;
  if (targets.length === 0) return false;

  // Reveals the earlier messages, folded; opening one is Enter or `o`.
  expandedThread.value = true;
  const currentId = ensureFocusedMessage();
  const currentIndex = Math.max(0, targets.findIndex((message) => message.id === currentId));
  const nextIndex = Math.min(targets.length - 1, Math.max(0, currentIndex + delta));
  focusedMessageId.value = targets[nextIndex]?.id ?? focusedMessageId.value;
  messageKeyboardActive.value = true;
  void revealFocusedMessage();
  return true;
}

function openThreadDraft(messageId: string) {
  const message = messages.value.find(candidate => candidate.id === messageId && candidate.isDraft);
  if (!message) return;
  if (message.contentError) {
    toast.error(backendErrorLabel(message.contentError));
    return;
  }
  void composer.openDraft(messageId);
}

function toggleFocusedMessage(activateKeyboard = true): boolean {
  const messageId = ensureFocusedMessage();
  if (!messageId) return false;
  // A draft card does not fold; acting on it means going back into it.
  if (messageTargets.value.find((message) => message.id === messageId)?.isDraft) {
    openThreadDraft(messageId);
    return true;
  }

  expandedThread.value = true;
  setMessagesOpen([messageId], !isMessageOpen(messageId));
  messageKeyboardActive.value = activateKeyboard;
  if (activateKeyboard) void revealFocusedMessage();
  return true;
}

function toggleAllMessages(): boolean {
  const ids = foldableMessages.value.map((message) => message.id);
  if (ids.length === 0) return false;

  expandedThread.value = true;
  setMessagesOpen(ids, ids.every((id) => !isMessageOpen(id)));
  ensureFocusedMessage();
  messageKeyboardActive.value = true;
  void revealFocusedMessage();
  return true;
}

function openFocusedMessage(): boolean {
  const messageId = ensureFocusedMessage();
  if (!messageId) return false;
  const message = messageTargets.value.find((candidate) => candidate.id === messageId);
  if (message?.isDraft) openThreadDraft(message.id);
  else toggleFocusedMessage();
  return true;
}

function focusMessageFromPointer(messageId: string) {
  focusedMessageId.value = messageId;
  dismissMessageKeyboardFocus();
}

function toggleMessageFromPointer(messageId: string) {
  focusedMessageId.value = messageId;
  toggleFocusedMessage(false);
}

watch(messageTargets, () => { ensureFocusedMessage(); }, { immediate: true });

function dismissMessageKeyboardFocus() {
  if (!messageKeyboardActive.value) return;
  messageKeyboardActive.value = false;
  const focused = document.activeElement as HTMLElement | null;
  if (focused?.matches('[data-thread-message-id]')) focused.blur();
}

onMounted(() => {
  window.addEventListener('pointerdown', dismissMessageKeyboardFocus, true);
  window.addEventListener('pointermove', dismissMessageKeyboardFocus, { passive: true });
});

// While this reader shows a thread, a change made elsewhere does not pull its
// row out of the list (ADR 0022); the header below says where it went.
watch(() => props.threadId, (next, previous) => {
  if (previous) threadsStore.closeReader(previous);
  if (next) threadsStore.showInReader(next);
}, { immediate: true });
onBeforeUnmount(() => {
  if (props.threadId) threadsStore.closeReader(props.threadId);
});
const leftList = computed(() =>
  Boolean(thread.value)
  && threadsStore.activeThreadLeftList
  && threadsStore.activeThreadId === props.threadId,
);
const leftListTitle = computed(() => {
  const current = thread.value;
  if (!current) return '';
  if (current.workflowState === 'waiting') return t('thread.result.inLater');
  if (current.workflowState === 'snoozed' && current.snoozeUntil) {
    return t('thread.row.back', { time: formatMessageTimestamp(current.snoozeUntil) });
  }
  return t(`thread.state.${current.workflowState}`);
});
const leftListComesBack = computed(() => thread.value?.workflowState === 'waiting');
const leftListCanReturn = computed(() =>
  Boolean(thread.value) && thread.value?.workflowState !== 'inbox' && thread.value?.workflowState !== 'todo',
);
async function keepInInbox() {
  if (!thread.value) return;
  await threadActions.moveToInbox([thread.value.id]);
}

onBeforeUnmount(() => {
  window.removeEventListener('pointerdown', dismissMessageKeyboardFocus, true);
  window.removeEventListener('pointermove', dismissMessageKeyboardFocus);
});

onBeforeUnmount(registerThreadMessageKeyboardNavigation({
  move: moveMessageFocus,
  open: openFocusedMessage,
  toggleFocused: toggleFocusedMessage,
  toggleAll: toggleAllMessages,
}));


// Open messages near the viewport need their body and inline images. A
// refresh keeps loaded bodies, so this only fires for what is actually new.
watch(
  [
    () => props.threadId,
    messagesLoading,
    awaitingMessages,
    () => [...visibleMessages.value, ...draftMessages.value]
      .filter((message) => bodyMountedIds.value.has(message.id) || message.id === footDraft.value?.id)
      .filter((message) => (
        (message.bodyLoaded === false && !messagesStore.isBodyLoading(message.id))
        || (message.bodyLoaded !== false && messagesStore.needsDetails(message.id))
      ))
      .map((message) => message.id)
      .join('\u0000'),
  ],
  ([threadId, loading, awaiting, key]) => {
    if (!threadId || loading || awaiting || !key) return;
    void messagesStore.loadAttachmentsForMessages(threadId, key.split('\u0000'));
  },
  { flush: 'post' },
);
/**
 * The sender a block applies to: the latest incoming message. Our own reply
 * or a draft at the end of the thread would otherwise block ourselves.
 */
const latestSenderAddress = computed(() => [...messages.value]
  .reverse()
  .find((message) => !message.isDraft && !isOwnEmail(accountsStore.accounts, message.from.email))
  ?.from.email?.trim() ?? '');
const hasOwnMessage = computed(() => messages.value
  .some((message) => !message.isDraft && isOwnEmail(accountsStore.accounts, message.from.email)));
const ownDomains = computed(() => new Set(accountsStore.accounts
  .map((account) => account.email.split('@').at(-1)?.trim().toLowerCase() ?? '')
  .filter(Boolean)));


// The draft card ends the column itself, so the column's height moves it the
// same way it moves the foot: messages loading above it push it down.
watch([replyFoot, readingColumn, () => Boolean(resumableDraft.value)], ([element, column, draft]) => {
  replyFootObserver?.disconnect();
  replyFootObserver = null;
  replyFootHeight.value = element?.offsetHeight ?? 0;
  if ((!element && !draft) || typeof ResizeObserver === 'undefined') return;
  replyFootObserver = new ResizeObserver(() => {
    if (element) replyFootHeight.value = element.offsetHeight;
    refreshToastClearance();
  });
  if (element) replyFootObserver.observe(element);
  if (column) replyFootObserver.observe(column);
});
onBeforeUnmount(() => replyFootObserver?.disconnect());

/** Who the reply would go to: the last sender who is not one of our own. */
const replyRecipientName = computed(() => {
  const incoming = [...visibleMessages.value]
    .reverse()
    .find((message) => !isOwnEmail(accountsStore.accounts, message.from.email));
  const from = incoming?.from ?? visibleMessages.value.at(-1)?.from;
  return from?.name?.trim() || from?.email || '';
});
/**
 * A draft's addressee, by the name the thread already knows them under: a
 * saved draft often carries the bare address, or the address as its name.
 */
function draftRecipientName(draft: Message): string {
  const to = draft.to[0];
  if (!to) return replyRecipientName.value;
  const address = to.email.trim().toLowerCase();
  const nameOf = (person: { name?: string; email: string }) => {
    const name = person.name?.trim() ?? '';
    return name.toLowerCase() === address ? '' : name;
  };
  const known = messages.value
    .flatMap((message) => [message.from, ...message.to])
    .find((person) => person.email.trim().toLowerCase() === address && nameOf(person));
  return nameOf(to) || (known && nameOf(known)) || to.email;
}
const moveTargets = computed(() => {
  if (!thread.value) return [];
  const currentNames = new Set(thread.value.mailboxNames.map((name) => name.trim().toLowerCase()));
  return mailboxesStore.mailboxes
    .filter((mailbox) => mailbox.account_id === thread.value?.accountId)
    .filter((mailbox) => !currentNames.has(mailbox.name.trim().toLowerCase()))
    .map((mailbox) => ({ id: mailbox.id, label: mailbox.name }))
    .sort((left, right) => left.label.localeCompare(right.label, locale.value, { sensitivity: 'base' }));
});
let markReadTimer: ReturnType<typeof setTimeout> | null = null;
let settleTimer: ReturnType<typeof setTimeout> | null = null;
let cancelPrefetch: (() => void) | null = null;
let releaseThread: (() => void) | null = null;
/** Selection changes closer together than this are scanning, not reading. */
const SELECTION_SETTLE_MS = 100;
const PREFETCH_AFTER_REST_MS = 400;

function clearThreadTimers() {
  if (markReadTimer) clearTimeout(markReadTimer);
  if (settleTimer) clearTimeout(settleTimer);
  cancelPrefetch?.();
  markReadTimer = null;
  settleTimer = null;
  cancelPrefetch = null;
}

onBeforeUnmount(() => {
  clearThreadTimers();
  releaseThread?.();
  cleanupPrintView();
});

/** The neighbour one further in the direction the selection last moved. */
function neighbourInTravel(previousId: string | undefined, nextId: string): string | undefined {
  const order = threadsStore.listedThreadOrder;
  const index = order.indexOf(nextId);
  if (index < 0) return undefined;
  const previousIndex = previousId ? order.indexOf(previousId) : -1;
  const direction = previousIndex > index ? -1 : 1;
  return order[index + direction];
}

async function openSelectedThread(threadId: string, previousId: string | undefined) {
  settleTimer = null;
  const endOpen = perfStart(`thread.open:${threadId}`);
  awaitingMessages.value = !messagesStore.hasThread(threadId);
  if (!topicsStore.hasMembershipsFor('thread', threadId)) {
    void topicsStore.loadMembershipsFor('thread', [threadId]);
  }
  await messagesStore.openThread(threadId);
  if (props.threadId !== threadId) return;
  awaitingMessages.value = false;
  endOpen?.();
  const current = threadsStore.find(threadId);
  if (current?.unreadCount) {
    // Dwell before marking read: this watcher also fires for auto-selection
    // (app launch, archive advancing to the next thread, j/k scanning) — an
    // instant mark-read would systematically destroy unread state for
    // threads the user never actually looked at.
    markReadTimer = setTimeout(() => {
      markReadTimer = null;
      if (props.threadId === threadId) {
        void threadActions.setRead([threadId], true);
      }
    }, 800);
  }
  const neighbour = neighbourInTravel(previousId, threadId);
  if (neighbour) {
    // Only once the reader rests: a prefetched neighbour opens without the
    // settle delay, so prefetching while `j` is held would chain one load per key.
    const restTimer = setTimeout(() => {
      cancelPrefetch = scheduleIdleWork(() => {
        cancelPrefetch = null;
        if (props.threadId === threadId) void messagesStore.prefetchThread(neighbour);
      });
    }, PREFETCH_AFTER_REST_MS);
    cancelPrefetch = () => clearTimeout(restTimer);
  }
}

watch(
  () => props.threadId,
  (next, previous) => {
    clearThreadTimers();
    releaseThread?.();
    releaseThread = null;
    expandedThread.value = false;
    focusedMessageId.value = '';
    messageKeyboardActive.value = false;
    messageOpenOverrides.value = new Map();
    viewportStates.clear();
    awaitingMessages.value = false;
    if (!next) {
      return;
    }
    releaseThread = messagesStore.retainThread(next);
    // The list highlight moves at once; the load waits until the selection
    // rests, so holding `j` does not fetch every thread it passes.
    if (!previous || messagesStore.hasThread(next)) {
      void openSelectedThread(next, previous);
      return;
    }
    awaitingMessages.value = true;
    settleTimer = setTimeout(() => void openSelectedThread(next, previous), SELECTION_SETTLE_MS);
  },
  { immediate: true },
);

/** Same path the thread opens on, so a retry cannot drift from the first load. */
async function reloadMessages() {
  if (!props.threadId) return;
  await messagesStore.loadByThread(props.threadId);
}

const actionIds = computed(() => threadActionTargets(threadsStore.selectedThreadIds, props.threadId));
const canDelete = computed(() => threadActions.canTrash(actionIds.value));
const selectionCount = computed(() => threadsStore.selectedThreadIds?.length ?? 0);
const showSelectionSummary = computed(() => selectionCount.value > 1 && !ui.isMobile);
// The reader is hidden under a multi-selection, and another thread has other text: the search ends.
watch([showSelectionSummary, () => props.threadId], () => find.close());
watch(() => props.threadId, () => find.forgetFiles());
const actionUnread = computed(() => actionIds.value.some(id => (threadsStore.find(id)?.unreadCount ?? 0) > 0));
const actionPinned = computed(() => actionIds.value.every(id => threadsStore.find(id)?.isStarred));
/** Done on mail that is done already does nothing; the toolbar offers the way back instead. */
const actionDone = computed(() => (selectionCount.value
  ? threadActions.allDone(actionIds.value)
  : thread.value?.workflowState === 'done'));

function archiveThread() {
  const current = thread.value;
  if (!current || actionDone.value) return;

  // The shared action applies its optimistic list state before its first await. A
  // routed phone detail can therefore close in the same tap while archive and
  // persistence continue in the background (and roll back with a toast on
  // failure).
  void threadActions.archive(actionIds.value);
  if (props.showBack) {
    emit('back');
  }
}

async function moveToInbox() {
  if (!thread.value) return;
  await threadActions.moveToInbox(actionIds.value);
}

/**
 * Discard a draft that sits inside this conversation. The thread keeps its
 * remaining messages, so both the message list and the thread projection
 * (count, snippet, date) have to be re-read afterwards.
 */
async function discardDraft(messageId: string) {
  const threadId = props.threadId;
  if (!threadId) return;
  if (!(await draftActions.discard(messageId))) return;
  await Promise.all([messagesStore.loadByThread(threadId), threadsStore.load()]);
}

async function deleteThread() {
  if (!thread.value) return;
  // Shared with the list and the keyboard path: undo toast on success, error
  // toast on failure. Calling the store directly used to reject unhandled,
  // which rolled the thread back into the list without a word.
  await threadActions.trash(actionIds.value);
}

function snoozeThread(event?: MouseEvent) {
  ui.openReminderPicker(actionIds.value, { anchor: anchorFromEvent(event) });
}

function openFilePicker() {
  if (!thread.value) return;
  topicsStore.openPicker({ itemType: 'thread', itemIds: actionIds.value });
}

function openTopic(topicId: string) {
  void router.push({ name: 'topic', params: { id: topicId } });
}

function removeFromTopic(topicId: string) {
  if (!thread.value) return;
  void threadActions.removeFromTopic([thread.value.id], topicId);
}

// Tags are not offered here: topics are the collections in the UI, tags stay
// a backend and rules matter.
async function organizeThread(kind: 'assignee' | 'sharing') {
  if (!thread.value) return;
  try {
    // The thread may change while the dialog is open; save to the one asked about.
    const threadId = thread.value.id;
    if (kind === 'assignee') {
      const next = await prompt.ask({
        title: t('thread.toolbar.changeAssignee'),
        label: t('thread.organize.assigneePrompt'),
        initialValue: thread.value.assignee ?? '',
        confirmLabel: t('common.save'),
      });
      if (next === null) return;
      await threadsStore.setAssignee(threadId, next);
    } else {
      const next = await prompt.ask({
        title: t('thread.toolbar.changeSharing'),
        label: t('thread.organize.sharingPrompt'),
        initialValue: (thread.value.sharedWith ?? []).join(', '),
        confirmLabel: t('common.save'),
      });
      if (next === null) return;
      await threadsStore.setSharedWith(threadId, next.split(','));
    }
    toast.success(t('thread.organize.saved'));
  } catch (error) {
    toast.error(t('thread.organize.saveFailed', { error: backendErrorLabel(error) }));
  }
}

async function toggleReadState() {
  if (!thread.value) return;
  await threadActions.setRead(actionIds.value, actionUnread.value, { undo: true });
}

function replyThread() {
  if (!canReply.value || !thread.value) return;
  threadReply.reply(thread.value.id);
}

function replyAllThread() {
  if (!canReply.value || !thread.value) return;
  threadReply.reply(thread.value.id, true);
}

function forwardThread() {
  if (!canReply.value || !thread.value) return;
  composer.openForward(thread.value.id);
}

function resendThread() {
  if (!canReply.value || !thread.value) return;
  composer.openResend(thread.value.id);
}

async function toggleMuted() {
  if (!thread.value) return;
  await threadActions.setMuted(actionIds.value, !actionIds.value.every(id => threadsStore.find(id)?.isMuted));
}

async function markSpam() {
  if (!thread.value) return;
  await threadActions.markSpam(actionIds.value);
}

const { hint: shortcutHint } = useShortcutHints();
const canMarkNotSpam = computed(() =>
  actionIds.value.some((id) => {
    const target = threadsStore.find(id);
    return target ? offersNotSpam(target, threadsStore.mailboxFilter) : false;
  }));

async function markNotSpam() {
  if (!thread.value) return;
  await threadActions.markNotSpam(actionIds.value);
}

async function togglePin() {
  if (!thread.value) return;
  if (selectionCount.value) await threadActions.setPinned(actionIds.value, !actionPinned.value);
  else await threadActions.togglePinned(thread.value.id);
}

async function toggleAside() {
  if (!thread.value) return;
  if (!selectionCount.value && thread.value.workflowState === 'aside') {
    await threadActions.moveToInbox(actionIds.value);
  } else {
    await threadActions.setAside(actionIds.value);
  }
}

async function blockSender(scope: 'address' | 'domain' = 'address') {
  if (!thread.value) return;
  const { id: threadId, accountId } = thread.value;
  const sender = latestSenderAddress.value;
  const domain = sender.split('@').at(-1)?.trim().toLowerCase() ?? '';
  const byDomain = scope === 'domain' && Boolean(domain);
  if (!sender || (byDomain && ownDomains.value.has(domain))) {
    toast.error(t('thread.block.ownAddress'));
    return;
  }
  const pattern = byDomain ? `*@${domain}` : sender;
  const confirmed = await confirmDialog.ask({
    title: t(byDomain ? 'thread.block.confirmTitleDomain' : 'thread.block.confirmTitleAddress'),
    body: t(byDomain ? 'thread.block.confirmDomain' : 'thread.block.confirmAddress', { address: sender, domain }),
    confirmLabel: t('thread.block.confirmAction'),
    tone: 'danger',
  });
  if (!confirmed) return;
  try {
    await threadActions.blockSender({
      pattern,
      accountId,
      threadIds: [threadId],
    });
    toast.success(byDomain
      ? t('thread.block.domainBlocked', { domain })
      : t('thread.block.senderBlocked', { address: sender }));
  } catch (err) {
    toast.error(t('thread.block.failed', { error: backendErrorLabel(err) }));
  }
}

const senderSweep = useSenderSweep();
const taskEditor = useTaskEditor();

function addTask() {
  if (thread.value) taskEditor.openForThread(thread.value.id, thread.value.subject);
}

/**
 * A sweep files whole threads, so it is about whoever started this one: the
 * first message that is neither a draft nor the user's own.
 */
function sweepSender() {
  if (!thread.value) return;
  const original = messages.value.find((message) => !message.isDraft
    && message.from.email?.trim()
    && !isOwnEmail(accountsStore.accounts, message.from.email));
  if (!original) {
    void senderSweep.openForThread(thread.value.id);
    return;
  }
  senderSweep.open({ accountId: thread.value.accountId, email: original.from.email.trim(), name: original.from.name });
}

async function moveThread(targetFolderId: string) {
  if (!thread.value) return;
  const target = moveTargets.value.find((item) => item.id === targetFolderId);
  const currentId = thread.value.id;
  threadsStore.focusNeighborThread(currentId);
  await threadActions.moveToFolder(
    actionIds.value,
    targetFolderId,
    target?.label,
  );
}

onBeforeUnmount(registerThreadReaderCommands({
  get threadId() { return thread.value?.id ?? ''; },
  get moveTargets() { return moveTargets.value; },
  get isMuted() { return Boolean(thread.value?.isMuted); },
  move: moveThread,
  toggleMuted,
  markSpam,
  blockSender,
  sweepSender,
  openFind,
  closeFind,
  print: printThread,
  exportThread,
  copy: (scope) => copyThread(scope, copyFormat.value),
}));

function threadMessages(): readonly Message[] {
  return thread.value ? messagesStore.getByThread(thread.value.id) : [];
}

function selectedMessages(scope: 'latest' | 'conversation'): readonly Message[] {
  return selectThreadExportMessages(threadMessages(), scope);
}

function cleanupPrintView() {
  printRequest = null;
  if (typeof window !== 'undefined') {
    window.removeEventListener('afterprint', cleanupPrintView);
    if (printCleanupTimer !== null) {
      window.clearTimeout(printCleanupTimer);
      printCleanupTimer = null;
    }
  }
  if (typeof document !== 'undefined') {
    document.body.classList.remove('satchel-thread-printing');
    if (printPreviousTitle !== null) {
      document.title = printPreviousTitle;
      printPreviousTitle = null;
    }
  }
  printActive.value = false;
  printSubject.value = '';
  printMessages.value = [];
}

function formatPrintDate(value: string) {
  try {
    return new Date(value).toLocaleString(locale.value, { dateStyle: 'medium', timeStyle: 'short', hour12: false });
  } catch {
    return value;
  }
}

function printRecipientLine(message: Message) {
  return (message.to ?? []).map((participant) => participant.email).join(', ');
}

async function printThread(scope: 'latest' | 'conversation') {
  if (typeof window === 'undefined') return;
  const currentThread = thread.value;
  if (!currentThread) return;
  cleanupPrintView();
  const request = Symbol();
  printRequest = request;

  try {
    const ids = selectedMessages(scope).map(message => message.id);
    const complete = await messagesStore.messagesForExport(currentThread.id, ids);
    if (printRequest !== request || thread.value?.id !== currentThread.id) return;
    printSubject.value = currentThread.subject;
    printMessages.value = complete;
    printActive.value = true;
    printPreviousTitle = document.title;
    document.title = currentThread.subject;
    document.body.classList.add('satchel-thread-printing');

    await nextTick();
    if (printRequest !== request) return;
    window.addEventListener('afterprint', cleanupPrintView, { once: true });
    printCleanupTimer = window.setTimeout(cleanupPrintView, PRINT_CLEANUP_FALLBACK_MS);
    // Tauri swaps `window.print` for an IPC call on macOS/iOS that returns a
    // promise; await it so a rejected print reaches the toast below.
    await (window.print() as unknown);
  } catch {
    if (printRequest !== request) return;
    cleanupPrintView();
    toast.error(t('thread.print.failed'));
  }
}

function threadExportOptions() {
  return {
    labels: {
      from: t('common.from'),
      to: t('common.to'),
      cc: t('common.cc'),
      date: t('common.date'),
    },
    formatDate: (date: Date) => d(date, 'dateTime'),
    filenameFallback: t('thread.export.filenameFallback'),
  };
}

/*
 * Copy from the More menu. Each scope row says what it takes, so the counts
 * come from the same messages the copy will: sent ones, drafts left out. The
 * mail's selection is read as the Copy flyout opens; clicking into the menu
 * leaves it in place.
 */
const messageCopy = useMessageCopy();
const copySelection = shallowRef<CopySelection | null>(null);
const copyConversation = computed(() => summarizeCopyScope(threadMessages(), 'conversation'));
const copyLatest = computed(() => summarizeCopyScope(threadMessages(), 'latest'));

function readCopyMenuSelection() {
  copySelection.value = readCopySelection();
}

async function copyThread(scope: CopyScope, format: CopyFormat) {
  const currentThread = thread.value;
  if (!currentThread) return;
  chooseCopyFormat(format);
  if (scope === 'selection') {
    if (copySelection.value) await messageCopy.copySelection(copySelection.value, format);
    return;
  }
  const messages = copyScopeMessages(threadMessages(), scope);
  if (messages.length === 0) return;
  await messageCopy.copyMessages(currentThread.subject, currentThread.id, messages, format);
}

const downloadableAttachments = computed(() =>
  attachmentActions.listDownloadableAttachments(messages.value),
);

async function saveAllAttachments() {
  const attachments = downloadableAttachments.value;
  if (attachments.length === 0) return;

  try {
    const result = await attachmentActions.saveAttachmentsToDirectory(attachments, {
      fallbackFilename: t('thread.attachments.filenameFallback'),
    });
    if (!result) return;
    const { directory, saved, failed } = result;
    const failedNames = failed.map(
      (attachment) => attachment.filename || t('thread.attachments.unnamed'),
    );

    if (saved > 0 && failed.length === 0) {
      toast.success(t('thread.attachments.saved', { count: saved }), {
        action: showInFolderAction(directory, t('thread.attachments.openFolder')),
      });
    } else if (saved > 0) {
      toast.info(t('thread.attachments.savedPartial', {
        saved,
        failed: failed.length,
        names: failedNames.join(', '),
      }), {
        action: showInFolderAction(directory, t('thread.attachments.openFolder')),
      });
    } else {
      toast.error(t('thread.attachments.saveFailedAll'));
    }
  } catch (error) {
    toast.error(t('thread.attachments.saveFailed', { error: backendErrorLabel(error) }));
  }
}

async function exportThread(format: 'eml' | 'markdown' | 'text') {
  const currentThread = thread.value;
  if (!currentThread) return;
  try {
    if (format === 'eml') {
      const latest = selectThreadExportMessages(threadMessages(), 'latest')[0];
      if (latest && await messagesStore.exportMessage(latest.id, currentThread.subject)) {
        toast.success(t('mail.source.exported'));
      }
      return;
    }
    const complete = await messagesStore.messagesForExport(currentThread.id, threadMessages().map(message => message.id));
    const options = buildThreadExportDescriptor(
      format, currentThread.subject, complete, threadExportOptions(),
    );
    const saved = await saveTextExport(options.filename, options.content, options.mime, options.extension);
    if (saved) {
      toast.success(t('thread.export.exported', { filename: options.filename }), {
        action: typeof saved === 'string' ? showInFolderAction(saved) : undefined,
      });
    }
  } catch (error) {
    toast.error(t('thread.export.failed', { error: backendErrorLabel(error) }));
  }
}

function showEntireThread() {
  expandedThread.value = true;
}
</script>

<template>
  <section v-if="thread" class="thread-reader flex flex-col h-full overflow-hidden bg-surface" data-reader-copy>
    <!-- ═══ DESKTOP TOOLBAR ═══ -->
    <!-- The frame narrows the toolbar to the reading column, so its first and
         last controls stand on the column's edges rather than the pane's. -->
    <div v-if="!ui.isMobile" class="thread-toolbar-frame" data-tauri-drag-region>
      <ThreadToolbar
        :thread-id="thread.id"
        :subject="thread.subject"
        :is-unread="actionUnread"
        :selection-count="selectionCount"
        :is-starred="selectionCount ? actionPinned : thread.isStarred"
        :is-aside="!selectionCount && thread.workflowState === 'aside'"
        :is-done="actionDone"
        :is-muted="actionIds.every(id => threadsStore.find(id)?.isMuted)"
        :can-mark-not-spam="canMarkNotSpam"
        :can-delete="canDelete"
        :show-back="showBack"
        :position="props.position ?? 0"
        :total="props.total ?? 0"
        :sender-address="latestSenderAddress"
        :can-reply="canReply"
        :reply-in-reader="replyInReader"
        :can-resend="hasOwnMessage"
        @back="emit('back')"
        @previous="emit('previous')"
        @next="emit('next')"
        @archive="archiveThread"
        @move-to-inbox="void moveToInbox()"
        @toggle-read="void toggleReadState()"
        @toggle-pin="togglePin"
        @set-aside="toggleAside"
        @snooze="snoozeThread"
        @delete="deleteThread"
        @toggle-muted="toggleMuted"
        @spam="markSpam"
        @not-spam="markNotSpam"
        @block="blockSender"
        @sweep="sweepSender"
        @add-task="addTask"
        @print="printThread"
        :attachment-count="downloadableAttachments.length"
        :reader-zoom="settings.readerZoom"
        @zoom="(delta) => settings.setReaderZoom(delta === 0 ? 100 : settings.readerZoom + delta)"
        @save-attachments="void saveAllAttachments()"
        :copy-format="copyFormat"
        :copy-conversation="copyConversation"
        :copy-latest="copyLatest"
        :copy-selection="copySelection"
        @copy-menu="readCopyMenuSelection"
        @copy-format="chooseCopyFormat"
        @copy="(scope, format) => void copyThread(scope, format)"
        @copy-link="void messageLinks.copy(thread.id)"
        @export="exportThread"
        @reply="replyThread"
        @resend="resendThread"
        @forward="forwardThread"
        @all-actions="ui.openOmni()"
        @organize="void organizeThread($event)"
        @file-to="openFilePicker"
      />
    </div>

    <!-- ═══ MOBILE TOP BAR ═══ -->
    <div v-else class="mobile-top-bar" data-tauri-drag-region>
      <IconButton class="mobile-back-btn" :title="$t('common.back')" :aria-label="$t('common.back')" @click="emit('back')">
        <AppIcon :icon="ChevronLeft" size="lg" />
      </IconButton>
      <div class="mobile-top-meta">
        <span class="mobile-top-count">{{ $t('thread.row.messages', { count: sentMessageCount }) }}</span>
      </div>
    </div>

    <div v-if="find.isOpen.value" class="thread-find-row">
      <ThreadFindBar
        ref="findBar"
        v-model="find.query.value"
        :count="find.count.value"
        :index="find.index.value"
        :capped="find.capped.value"
        :attachment-name="find.attachmentName.value"
        :larger-waiting="find.largerWaiting.value"
        :larger-pending="find.largerPending.value"
        @search-larger="find.searchLarger"
        @next="find.next"
        @prev="find.prev"
        @close="dismissFind"
      />
    </div>

    <!-- ═══ SCROLLABLE CONTENT ═══ -->
    <div
      ref="scrollRoot"
      :class="[
        'flex-1 overflow-y-auto',
        ui.isMobile ? 'thread-reading-content--phone' : 'thread-reading-content',
        { 'thread-reading-content--reply': showReplyFoot },
      ]"
      :style="showReplyFoot ? { '--reply-foot-h': `${replyFootHeight}px` } : undefined"
    >
      <!-- Several selected: the toolbar acts on all of them, so the pane shows
           which ones instead of one of them in full. -->
      <div v-if="showSelectionSummary" class="thread-reading-column">
        <ThreadSelectionSummary />
      </div>
      <div v-show="!showSelectionSummary" ref="readingColumn" :class="ui.isMobile ? '' : 'thread-reading-column'">
        <PluginSlotHost
          slot-name="thread_view_panel"
          :context="{ threadId: thread.id, subject: thread.subject }"
        />
        <!-- Thread heading -->
        <div :class="ui.isMobile ? 'mb-1' : 'mb-3'">
          <h1 class="text-2xl font-semibold leading-tight tracking-tight text-primary">{{ thread.normalizedSubject ?? thread.subject }}</h1>
          <!-- Which mailbox this arrived in, how long the thread is and, once
               it is done, that it is. Answered by scrolling or by the list;
               the line saves both. -->
          <div :class="[ui.isMobile ? 'mt-1' : 'mt-1.5', 'flex flex-wrap items-center gap-2.5 text-xs text-secondary']">
            <span v-if="threadAccount" class="inline-flex items-center gap-1.5">
              <span
                class="h-[7px] w-[7px] rounded-full"
                :style="{ background: threadAccount.color }"
                aria-hidden="true"
              />
              {{ threadAccount.displayName }}
            </span>
            <span>{{ $t('thread.row.messages', { count: sentMessageCount }) }}</span>
            <span v-if="draftMessageCount > 0">{{ $t('thread.row.drafts', { count: draftMessageCount }) }}</span>
            <!-- In Later the list row says when it comes back; the reader keeps
                 saying it once the row is out of sight. -->
            <span v-if="thread.workflowState === 'snoozed' && thread.snoozeUntil" class="thread-state thread-state--later">
              <AppIcon :icon="Clock" size="sm" />
              {{ $t('thread.row.back', { time: formatMessageTimestamp(thread.snoozeUntil) }) }}
            </span>
            <div v-if="thread.workflowState === 'done'" class="thread-done">
              <span class="thread-state">
                <AppIcon :icon="Check" size="sm" />
                {{ $t('common.done') }}
              </span>
              <AppButton class="thread-done__return" size="sm" variant="link" @click="keepInInbox">
                {{ $t('thread.actions.moveToInbox') }}
              </AppButton>
            </div>
          </div>
          <p v-if="leftList && thread.workflowState === 'done'" class="thread-done__hint">
            {{ $t('thread.leftList.comesBack') }}
          </p>
          <!-- The thread left this list while it was open — a send filed it,
               another device moved it. It stays until the reader moves on. -->
          <AppBanner
            v-if="leftList && thread.workflowState !== 'done' && !showSelectionSummary"
            class="thread-left-list-banner"
            tone="info"
            :title="leftListTitle"
            :detail="leftListComesBack ? $t('thread.leftList.comesBack') : $t('thread.leftList.staysUntilYouMoveOn')"
          >
            <template v-if="leftListCanReturn" #actions>
              <AppButton size="sm" variant="secondary" @click="keepInInbox">
                {{ $t('thread.actions.moveToInbox') }}
              </AppButton>
            </template>
          </AppBanner>
          <!-- The filter's verdict, with its answer next to it: one key or
               one click and the mark is gone. -->
          <AppBanner
            v-if="(thread.likelySpam || thread.spamMoved) && !showSelectionSummary"
            class="thread-spam-banner"
            tone="warning"
            :title="thread.spamMoved ? $t('thread.spam.movedBannerTitle') : $t('thread.spam.bannerTitle')"
            :detail="thread.spamMoved ? $t('thread.spam.movedBannerDetail') : $t('thread.spam.bannerDetail')"
          >
            <template #actions>
              <AppButton size="sm" variant="secondary" :shortcut="shortcutHint('markNotSpam')" @click="markNotSpam">
                {{ $t('thread.actions.notSpam') }}
              </AppButton>
            </template>
          </AppBanner>
          <TopicMembershipState v-if="threadId" item-type="thread" :item-ids="[threadId]" />
          <div v-if="threadTopics.length > 0" :class="[ui.isMobile ? 'mt-1.5' : 'mt-2', 'flex flex-wrap items-center gap-1.5']">
            <TopicChip
              v-for="topic in threadTopics"
              :key="topic.id"
              :label="topic.name"
              :color="topic.color"
              removable
              @click="openTopic(topic.id)"
              @remove="removeFromTopic(topic.id)"
            />
          </div>
        </div>

        <!-- Messages -->
        <!-- Phone: a row across the column, as tall as a thumb, rather than a
             pill whose text is the only thing that answers a tap. -->
        <div v-if="hiddenMessageCount > 0 && ui.isMobile" class="thread-earlier">
          <ListRowButton class="thread-earlier-row" @click="showEntireThread">
            <!-- Unfold, not a caret: an up caret read as "collapse". -->
            <AppIcon :icon="ChevronsUpDown" size="sm" />
            {{ $t('thread.view.showEarlier', { count: hiddenMessageCount }) }}
          </ListRowButton>
        </div>
        <div v-else-if="hiddenMessageCount > 0" class="mb-5">
          <AppButton
            @click="showEntireThread"
            variant="secondary"
            size="sm"
          >
            {{ $t('thread.view.showEarlier', { count: hiddenMessageCount }) }}
          </AppButton>
        </div>

        <ThreadPaneSkeleton v-if="initialMessagesLoading" compact />
        <ErrorState
          v-else-if="messagesError"
          :title="$t('thread.view.loadFailed')"
          :detail="backendErrorLabel(messagesError)"
          @retry="void reloadMessages()"
        />
        <ThreadMessageList
          v-else
          :messages="visibleMessages"
          :draft-messages="listedDrafts"
          :loading="messagesLoading"
          :can-reply="canReply"
          :draft-busy="draftActions.isBusy"
          :draft-recipient="draftRecipientName"
          :draft-identity="threadAccount?.displayName ?? ''"
          :draft-identity-color="threadAccount?.color ?? null"
          :draft-identity-avatar="threadAccount?.avatar ?? null"
          :collapsed-message-ids="collapsedMessageIds"
          :body-mounted-ids="bodyMountedIds"
          :focused-message-id="focusedMessageId"
          :keyboard-active="messageKeyboardActive"
          :editing-draft-id="composer.request?.draftId ?? null"
          @reply="replyThread"
          @reply-all="replyAllThread"
          @forward="forwardThread"
          @edit-draft="openThreadDraft"
          @retry-draft="void reloadMessages()"
          @discard-draft="void discardDraft($event)"
          @focus-message="focusMessageFromPointer"
          @toggle-collapsed="toggleMessageFromPointer"
        />
      </div>

      <!-- The pane ends where an answer would begin. -->
      <div v-if="showReplyFoot && !showSelectionSummary" ref="replyFoot" class="thread-reply-foot">
        <div class="thread-reply-foot__column">
          <ThreadReplyBar
            :recipient="replyRecipientName"
            :identity="threadAccount?.displayName ?? ''"
            :identity-color="threadAccount?.color ?? null"
            :identity-avatar="threadAccount?.avatar ?? null"
            :draft="footDraftView"
            @reply="replyThread"
            @resume="footDraft && openThreadDraft(footDraft.id)"
            @discard="footDraft && void discardDraft(footDraft.id)"
          />
        </div>
      </div>
    </div>

    <ThreadMobileActions
      :visible="ui.isMobile"
      :can-reply="canReply"
      :is-unread="actionUnread"
      :selection-count="selectionCount"
      :is-done="actionDone"
      @archive="archiveThread"
      @move-to-inbox="void moveToInbox()"
      @reply="replyThread"
      @toggle-read="void toggleReadState()"
      @snooze="snoozeThread"
      :menu-open="threadMenuOpen"
      @more="threadMenuOpen = true"
    />

    <!-- Stays mounted across a viewport change, like the sheet it replaced. -->
    <ThreadMenuSheet
      v-if="threadMenuUsed"
      :open="threadMenuOpen"
      :is-starred="selectionCount ? actionPinned : Boolean(thread.isStarred)"
      :is-aside="!selectionCount && thread.workflowState === 'aside'"
      :message="threadMenuMessage"
      :can-delete="canDelete"
      @dismiss="threadMenuOpen = false"
      @toggle-pin="void togglePin()"
      @set-aside="void toggleAside()"
      @delete="void deleteThread()"
    />
  </section>

  <!-- Empty State -->
  <section v-else-if="!thread" class="h-full flex flex-col items-center justify-center gap-3 bg-surface text-tertiary text-sm">
    <svg width="40" height="40" viewBox="0 0 40 40" fill="none" stroke="currentColor" stroke-width="1" opacity="0.15">
      <rect x="5" y="10" width="30" height="22" rx="4"/>
      <path d="M5 16L20 24L35 16"/>
    </svg>
    <p>{{ $t('thread.view.empty') }}</p>
  </section>

  <ThreadPrintSheet
    :active="printActive"
    :subject="printSubject"
    :messages="printMessages"
    :format-date="formatPrintDate"
    :recipient-line="printRecipientLine"
  />
</template>

<style scoped>
/*
  A finger selects mail text, not the controls around it, as in a native mail
  app: the long press on a button no longer starts a selection, and the
  system's Select All marks the messages rather than the whole screen.
*/
@media (hover: none) {
  .thread-reader {
    -webkit-user-select: none;
    user-select: none;
  }

  .thread-reader :deep([data-reader-body]),
  .thread-reader :deep(.quote-body),
  .thread-reader :deep(input),
  .thread-reader :deep(textarea),
  .thread-reader :deep([contenteditable="true"]) {
    -webkit-user-select: text;
    user-select: text;
  }
}

.thread-spam-banner {
  margin-top: var(--space-sm);
  border: var(--border-muted);
  border-radius: var(--radius-md);
}

.thread-reading-content {
  padding: var(--space-xl) calc(var(--space-5) * 2) var(--space-2xl);
}

/* The column's left edge is the content's side padding, or half of what is
   left beside 48rem once the pane is wider; the toolbar pads itself by
   --space-xl, so the frame adds the difference. */
.thread-find-row {
  display: flex;
  flex-shrink: 0;
  justify-content: flex-end;
  padding: var(--space-xs) var(--space-lg);
}

.thread-toolbar-frame {
  flex-shrink: 0;
  padding-inline: max(
    calc(var(--space-5) * 2 - var(--space-xl)),
    calc((100% - 48rem) / 2 - var(--space-xl))
  );
}

/*
 * 48rem leaves the body (the column less the 54px avatar indent) at about
 * 716px, so the 640–700px tables a lot of HTML mail is built on still fit
 * without sideways scrolling. Plain text keeps its own 60ch measure inside it.
 */
.thread-reading-column {
  width: 100%;
  max-width: 48rem;
  margin: 0 auto;
}

/* The phone's action bar sits right under the scroll area. Without a fade the
   last card ended in a hard cut through its text, which read as clipped
   rather than as more to scroll to. The mask reads only alpha; any opaque
   token does.
   --reader-inline-inset is the side inset, named so a message can step out
   of it: MessageBubble takes its own box to the screen edges and pads its
   parts back in, and EmailRenderer lets designed HTML mail run edge to edge. */
.thread-reading-content--phone {
  --reader-inline-inset: var(--space-lg);
  padding: var(--space-md) var(--reader-inline-inset) var(--space-5);
  -webkit-mask-image: linear-gradient(to bottom, var(--bg-surface) calc(100% - var(--space-xl)), transparent);
  mask-image: linear-gradient(to bottom, var(--bg-surface) calc(100% - var(--space-xl)), transparent);
}

/* The foot's box is the inset at the end of the thread: the last message
   stops above it, and scrolled-to messages stop above it too. */
.thread-reading-content--reply {
  padding-bottom: 0;
  scroll-padding-bottom: var(--reply-foot-h, 0px);
}

/* Sticky inside the scroll area rather than stacked under it. In a short
   thread it is simply the next thing after the last message, one message gap
   below it; once the thread outgrows the pane it holds the bottom edge, the
   content passes beneath it and fades out above it. */
.thread-reply-foot {
  position: sticky;
  bottom: 0;
  z-index: 1;
  padding: var(--space-5) 0 var(--space-5);
  background: linear-gradient(to bottom, transparent, var(--bg-surface) var(--space-lg));
}

/* The bar spans exactly the reading column: its edges stand on the avatar
   axis and the date's, the same lines every message above it keeps. */
.thread-reply-foot__column {
  max-width: 48rem;
  margin: 0 auto;
}

.thread-state {
  display: inline-flex;
  align-items: center;
  gap: var(--space-xs);
}

.thread-state svg {
  color: var(--accent-green);
}

.thread-state--later svg {
  color: var(--text-accent);
}

.thread-done {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  column-gap: var(--space-sm);
  max-width: 100%;
}

.thread-done .thread-done__return {
  min-height: 24px;
  padding-inline: var(--space-xs);
  color: var(--text-accent);
  text-decoration: underline;
  text-underline-offset: 0.18em;
}

.thread-reading-content--phone .thread-done .thread-done__return {
  min-height: var(--touch-target);
}

.thread-done__hint {
  margin: var(--space-2xs) 0 0;
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
}

/* The hairline under it parts the folded history from the open messages the
   way the rule between two messages does. */
.thread-earlier {
  margin-top: var(--space-xs);
  padding-bottom: var(--space-2xs);
  border-bottom: 1px solid var(--border-color-muted);
}

.thread-earlier-row {
  display: flex;
  align-items: center;
  gap: var(--space-sm);
  min-height: var(--touch-target);
  padding-inline: var(--space-2xs);
  color: var(--text-accent);
  font-size: var(--font-size-sm);
  font-weight: var(--weight-medium);
}

.thread-earlier-row:active {
  background: var(--bg-hover);
}

/* ── Mobile top bar ── */
.mobile-top-bar {
  height: 52px;
  flex-shrink: 0;
  display: flex;
  align-items: center;
  gap: var(--space-sm);
  padding: 0 var(--space-sm);
  background: var(--bg-base);
  border-bottom: 1px solid var(--border-color-muted);
}

.mobile-back-btn {
  display: flex;
  align-items: center;
  justify-content: center;
  width: var(--touch-target);
  height: var(--touch-target);
  border-radius: var(--radius-md);
  color: var(--text-secondary);
  background: none;
  border: none;
  cursor: pointer;
  -webkit-tap-highlight-color: transparent;
  transition: background var(--duration-fast) var(--ease-out);
}

.mobile-back-btn:active {
  background: var(--bg-hover);
}



.mobile-top-meta {
  display: flex;
  flex-direction: column;
  min-width: 0;
}

.mobile-top-count {
  font-size: var(--font-size-xs);
  color: var(--text-tertiary);
  font-weight: var(--weight-medium);
}

/* ── Desktop reply dock ── */

/* Quote bar */

/* Fields */

/* ── Mobile reply sheet ── */

/* ── Drag regions ── */
[data-tauri-drag-region] {
  -webkit-app-region: drag;
}

[data-tauri-drag-region] button {
  -webkit-app-region: no-drag;
}
</style>
