<script setup lang="ts">
import { computed, defineAsyncComponent, inject, ref, shallowRef } from 'vue';
import { LIST_HIGHLIGHT_TERMS } from '@/composables/listHighlight';
import { highlightMatches } from '@/utils/highlight';
import { useI18n } from 'vue-i18n';
import type { Thread } from '@/types/mail';
import { formatListTime, formatMessageTimestamp, localeFormatter } from '@/utils/listTime';
import Avatar from '@/components/common/Avatar.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import { BellOff, Bookmark, Check, Clock, FilePen, Inbox, Mail, MailOpen, Minus, Paperclip, Pin, PinOff, ShieldAlert, Trash2 } from 'lucide';
import type { IconNode } from 'lucide';
import AvatarUnreadDot from '@/components/ui/AvatarUnreadDot.vue';
import ListRowMeta from '@/components/ui/ListRowMeta.vue';
import CountBadge from '@/components/ui/CountBadge.vue';
import ThreadListQuickActions from '@/components/mail/ThreadListQuickActions.vue';
import { useThreadActions } from '@/composables/useThreadActions';
import { useShortcutHints } from '@/composables/useShortcutHints';
import { useMessageLinks } from '@/composables/useMessageLinks';
import { useToast } from '@/composables/useToast';
import { useRowSwipe } from '@/composables/useRowSwipe';
import { useThreadsStore } from '@/stores/threads';
import { useUiStore } from '@/stores/ui';
import { useTopicsStore } from '@/stores/topics';
import { useAccountsStore } from '@/stores/accounts';
import { useFollowUpsStore } from '@/stores/followUps';
import { isOwnEmail, participantDisplayName } from '@/utils/mailIdentity';
import { transportErrorLabel } from '@/utils/transportLabels';
import { anchorFromEvent } from '@/utils/eventAnchor';
import type { AnchorBox } from '@/utils/popoverPlacement';
import { startThreadDrag } from '@/utils/appDrag';
import { offersNotSpam } from '@/utils/threadList';
import { defineAsyncSurface } from '@/composables/useFocusReturn';

// Both menus mount on first use (see `contextMenuMounted`), so neither is
// loaded with the list.
// Resolve the items before mounting the menu, which measures and focuses them.
const MenuItem = shallowRef<typeof import('@/components/ui/MenuItem.vue')['default']>();
const ContextMenu = defineAsyncSurface(async () => {
  const [menu, item] = await Promise.all([
    import('@/components/ui/ContextMenu.vue'),
    import('@/components/ui/MenuItem.vue'),
  ]);
  MenuItem.value = item.default;
  return menu.default;
}, { transient: true });
const SenderFilingMenu = defineAsyncComponent(() => import('@/components/mail/SenderFilingMenu.vue'));

defineOptions({ inheritAttrs: false });

const props = defineProps<{
  thread: Thread;
  active: boolean;
  selected: boolean;
  keyboardFocused?: boolean;
  selectionMode: boolean;
  /** 1-based position within the whole list (not just the rendered window). */
  posInSet?: number;
  /** Total number of rows in the list, for virtualised announcements. */
  setSize?: number;
}>();

const emit = defineEmits<{
  activate: [payload: { threadId: string; shiftKey: boolean; metaKey: boolean; ctrlKey: boolean; keyboard?: boolean }];
  check: [payload: { threadId: string; shiftKey: boolean; metaKey: boolean; ctrlKey: boolean }];
}>();

const { t } = useI18n();
const threadActions = useThreadActions();
const messageLinks = useMessageLinks();
const threadsStore = useThreadsStore();
const topicsStore = useTopicsStore();
const accounts = useAccountsStore();
const followUps = useFollowUpsStore();
const { hint } = useShortcutHints();
const toast = useToast();
const ui = useUiStore();
const contextMenuOpen = ref(false);
const contextMenuAnchor = ref<AnchorBox | null>(null);
const senderMenuAnchor = ref<AnchorBox | null>(null);
/*
 * The menus mount on first use and stay for the row's lifetime, so closing
 * still plays their transition. Mounting both up front cost every visible row
 * two Teleports, two Transitions and their watchers for a menu that is rarely
 * opened.
 */
const contextMenuMounted = ref(false);
const senderMenuMounted = ref(false);

const primaryParticipantName = computed(() => {
  const participant = props.thread.participants[0];
  return participant
    ? participantDisplayName(accounts.accounts, participant)
    : t('common.unknown');
});
const primaryParticipantEmail = computed(() => props.thread.participants[0]?.email ?? '');
const primaryParticipantLabel = computed(() => {
  if (!isOwnEmail(accounts.accounts, primaryParticipantEmail.value)) {
    return primaryParticipantName.value;
  }
  const recipient = props.thread.participants.find(
    (participant) => !isOwnEmail(accounts.accounts, participant.email),
  );
  if (!recipient) return primaryParticipantName.value;
  return t('thread.row.senderToRecipient', {
    sender: primaryParticipantName.value,
    recipient: participantDisplayName(accounts.accounts, recipient),
  });
});
const isUnread = computed(() => props.thread.unreadCount > 0);
/** Done mail gets the way back wherever the row offers Done. */
const isDone = computed(() => props.thread.workflowState === 'done');
const {
  swipeTracking,
  swipeSettling,
  isTouchSwiping,
  swipeSurfaceStyle,
  swipeDirection,
  swipeIsLong,
  swipeCandidateSlot,
  swipeCandidateAction,
  swipeAction,
  swipeTone,
  swipeRevealStyle,
  swipeActionLabel,
  onSwipePointerDown,
  onSwipePointerMove,
  onSwipePointerEnd,
  onSwipePointerCancel,
  shouldSuppressClick,
} = useRowSwipe({
  enabled: () => !isLeaving.value && !props.selectionMode,
  actionEnabled: (action) => action !== 'trash' || threadActions.canTrash([props.thread.id]),
  actionLabel: (action) => {
    switch (action) {
      case 'toggle-read': return isUnread.value
        ? t('thread.actions.read')
        : t('thread.actions.unread');
      case 'done': return isDone.value ? t('thread.actions.inbox') : t('common.done');
      case 'pin': return props.thread.isStarred
        ? t('thread.actions.unpin')
        : t('thread.actions.pin');
      case 'aside': return props.thread.workflowState === 'aside'
        ? t('thread.actions.inbox')
        : t('thread.actions.aside');
      case 'trash': return t('common.delete');
      case 'none': return t('thread.actions.none');
      default: return '';
    }
  },
  onCommit: (action) => {
    if (action === 'none') return;
    const ids = actionThreadIds([props.thread.id]);
    switch (action) {
      case 'toggle-read':
        void threadActions.setRead(ids, isUnread.value);
        break;
      case 'done':
        void threadActions.toggleDone(ids);
        break;
      case 'pin':
        void threadActions.setPinned(ids, !props.thread.isStarred);
        break;
      case 'aside':
        if (props.thread.workflowState === 'aside') {
          void threadActions.moveToInbox(ids);
        } else {
          void threadActions.setAside(ids);
        }
        break;
      case 'trash':
        void threadActions.trash(ids);
        break;
    }
  },
});

/** The swipe track's glyph: what letting go does, so a toggle shows its target state. */
const swipeIcon = computed<IconNode>(() => {
  switch (swipeCandidateAction.value) {
    case 'toggle-read': return isUnread.value ? MailOpen : Mail;
    case 'done': return isDone.value ? Inbox : Check;
    case 'pin': return props.thread.isStarred ? PinOff : Pin;
    case 'aside': return props.thread.workflowState === 'aside' ? Inbox : Bookmark;
    case 'trash': return Trash2;
    default: return Minus;
  }
});

/** Playing the check-off exit animation; removal from the list follows. */
const isLeaving = computed(() => threadsStore.leavingThreadIds.includes(props.thread.id));
const isCheckingOff = computed(
  () => threadsStore.leavingThreadStates[props.thread.id] === 'done',
);
const isFilingAside = computed(
  () => threadsStore.leavingThreadStates[props.thread.id] === 'aside',
);
const visibleSnippet = computed(() => props.thread.draftSnippet || props.thread.snippet);
const highlightTerms = inject(LIST_HIGHLIGHT_TERMS, null);
const subjectSegments = computed(() =>
  highlightMatches(props.thread.normalizedSubject ?? props.thread.subject, highlightTerms?.value ?? []));
const snippetSegments = computed(() => highlightMatches(visibleSnippet.value, highlightTerms?.value ?? []));
const inLater = computed(() => threadsStore.workflowFilter === 'later');
const followUp = computed(() =>
  inLater.value && props.thread.workflowState === 'waiting'
    ? followUps.forThread(props.thread.id)
    : null,
);
/** In Later, when the mail comes back or since when it waits — what the row is there for. */
const laterLabel = computed(() => {
  if (!inLater.value || followUp.value) return '';
  const { workflowState, snoozeUntil, workflowChangedAt } = props.thread;
  if (workflowState === 'snoozed' && snoozeUntil) {
    return t('thread.row.back', { time: formatMessageTimestamp(snoozeUntil) });
  }
  if (workflowState === 'waiting' && workflowChangedAt) {
    return t('thread.row.waitingSince', { time: formatMessageTimestamp(workflowChangedAt) });
  }
  return '';
});
const followUpDue = computed(() =>
  followUp.value?.status === 'due'
    || Boolean(followUp.value?.due_at && new Date(followUp.value.due_at).getTime() <= Date.now()),
);
const followUpLabel = computed(() => {
  if (!followUp.value) return '';
  if (followUpDue.value) return t('thread.followUp.due');
  return t('thread.followUp.on', {
    date: localeFormatter('followUpDue', { day: '2-digit', month: 'short' })
      .format(new Date(followUp.value.due_at)),
  });
});

/**
 * Full spoken description of the row. Without this the unread state is
 * conveyed only by font weight and a decorative dot, and the subject/sender
 * are read as three unrelated fragments.
 */
/**
 * The thread's count includes its unsent draft row, as the core counts
 * messages. The reader says "2 messages · 1 draft"; the row's badge has to
 * agree, with the draft shown by its own prefix.
 */
const sentMessageCount = computed(() => props.thread.messageCount - (props.thread.hasDraft ? 1 : 0));

const rowLabel = computed(() => {
  const parts = [
    isUnread.value ? t('thread.actions.unread') : t('thread.actions.read'),
    primaryParticipantLabel.value,
    (props.thread.normalizedSubject ?? props.thread.subject) || t('thread.row.noSubject'),
    formattedTime.value,
  ];
  if (sentMessageCount.value > 1) {
    parts.push(t('thread.row.messages', sentMessageCount.value));
  }
  if (props.thread.hasDraft) parts.push(t('thread.row.hasDraft'));
  if (props.thread.hasAttachments) parts.push(t('thread.row.hasAttachment'));
  if (props.thread.isStarred) parts.push(t('thread.row.pinned'));
  if (followUpLabel.value) parts.push(followUpLabel.value);
  if (laterLabel.value) parts.push(laterLabel.value);
  return parts.join(', ');
});

const formattedTime = computed(() => formatListTime(props.thread.lastMessageAt));

function emitActivate(event: MouseEvent | KeyboardEvent) {
  if (shouldSuppressClick()) return;
  closeContextMenu();
  emit('activate', {
    threadId: props.thread.id,
    shiftKey: 'shiftKey' in event ? event.shiftKey : false,
    metaKey: 'metaKey' in event ? event.metaKey : false,
    ctrlKey: 'ctrlKey' in event ? event.ctrlKey : false,
    keyboard: 'key' in event,
  });
}

/** The avatar checks the row for a bulk action instead of opening it. */
function emitCheck(event: MouseEvent) {
  if (shouldSuppressClick()) return;
  closeContextMenu();
  emit('check', {
    threadId: props.thread.id,
    shiftKey: event.shiftKey,
    metaKey: event.metaKey,
    ctrlKey: event.ctrlKey,
  });
}

// Weak: a row outlives what its menus opened from.
const contextMenuTrigger = shallowRef<WeakRef<HTMLElement> | null>(null);
const senderMenuTrigger = shallowRef<WeakRef<HTMLElement> | null>(null);

function openContextMenu(event: MouseEvent) {
  contextMenuTrigger.value = new WeakRef(event.currentTarget as HTMLElement);
  contextMenuAnchor.value = {
    left: event.clientX,
    top: event.clientY,
    right: event.clientX,
    bottom: event.clientY,
  };
  senderMenuAnchor.value = null;
  contextMenuMounted.value = true;
  contextMenuOpen.value = true;
}

function closeContextMenu() {
  senderMenuAnchor.value = null;
  contextMenuOpen.value = false;
}

function openSenderMenu(event: MouseEvent) {
  const element = event.currentTarget as HTMLElement;
  senderMenuTrigger.value = new WeakRef(element);
  const trigger = element.getBoundingClientRect();
  senderMenuMounted.value = true;
  senderMenuAnchor.value = {
    left: trigger.left,
    top: trigger.top - 6,
    right: trigger.right,
    bottom: trigger.bottom,
  };
}

function targetThreadIds(): string[] {
  const selected = threadsStore.selectedThreadIds;
  return selected.includes(props.thread.id) ? [...selected] : [props.thread.id];
}

function actionThreadIds(ids = targetThreadIds()): string[] {
  threadsStore.adoptListedThreads(ids);
  return ids;
}

const targetsAreDone = computed(() => {
  const ids = targetThreadIds();
  return ids.length === 1 ? isDone.value : threadActions.allDone(ids);
});

async function togglePinned() {
  closeContextMenu();
  await threadActions.setPinned(actionThreadIds(), !props.thread.isStarred);
}

async function toggleAside() {
  closeContextMenu();
  const ids = actionThreadIds();
  if (props.thread.workflowState === 'aside') await threadActions.moveToInbox(ids);
  else await threadActions.setAside(ids);
}

/** Done, or back to the Inbox when every target is done already. */
async function markDone() {
  closeContextMenu();
  await threadActions.toggleDone(actionThreadIds());
}

const showNotSpam = computed(() => offersNotSpam(props.thread, threadsStore.mailboxFilter));

async function markNotSpam() {
  closeContextMenu();
  await threadActions.markNotSpam(actionThreadIds());
}

async function toggleRead() {
  closeContextMenu();
  await threadActions.setRead(actionThreadIds(), isUnread.value);
}

function copyLink() {
  closeContextMenu();
  void messageLinks.copy(props.thread.id);
}

function fileTo() {
  closeContextMenu();
  const selected = threadsStore.selectedThreadIds;
  const itemIds = selected.includes(props.thread.id) ? [...selected] : [props.thread.id];
  topicsStore.openPicker({ itemType: 'thread', itemIds });
}

async function toggleThreadPriority() {
  closeContextMenu();
  threadsStore.adoptListedThreads([props.thread.id]);
  await threadActions.togglePriority(props.thread.id);
}

async function cancelFollowUp() {
  closeContextMenu();
  await followUps.cancel(props.thread.id);
}

/** Both open the reminder picker where the menu was: one set of presets, one date parser. */
function pickFollowUp() {
  const anchor = contextMenuAnchor.value;
  closeContextMenu();
  ui.openReminderPicker([], {
    anchor,
    choice: { title: followUp.value ? t('thread.followUp.change') : t('thread.followUp.set'), onChoose: (date) => void applyFollowUp(date) },
  });
}

function pickSnooze(anchor: AnchorBox | null = contextMenuAnchor.value) {
  closeContextMenu();
  ui.openReminderPicker(actionThreadIds(), { anchor });
}

async function applyFollowUp(date: string) {
  try {
    await followUps.schedule(props.thread.id, date);
    toast.success(t('thread.followUp.scheduled', {
      date: localeFormatter('followUpScheduled', { day: '2-digit', month: 'short' })
        .format(new Date(date)),
    }));
  } catch (err) {
    toast.error(t('thread.followUp.failed', { detail: transportErrorLabel(err) }));
  }
}

function quickAction(action: 'snooze' | 'done', event: MouseEvent) {
  event.stopPropagation();
  if (action === 'snooze') {
    pickSnooze(anchorFromEvent(event));
    return;
  }
  void markDone();
}

function onDragStart(event: DragEvent) {
  if (!event.dataTransfer) return;
  // If multiple selection includes this thread, drag all selected. Otherwise just this one.
  const selectedSet = new Set(threadsStore.selectedThreadIds);
  const ids = selectedSet.has(props.thread.id)
    ? Array.from(selectedSet)
    : [props.thread.id];
  startThreadDrag(event, ids);
}
</script>

<template>
  <article
    v-bind="$attrs"
    class="thread-row group relative h-[var(--thread-row-h,72px)] cursor-pointer select-none overflow-hidden rounded-xl text-left"
    :class="[
      isLeaving ? 'thread-row--leaving' : '',
      isCheckingOff ? 'thread-row--checking-off' : '',
      isFilingAside ? 'thread-row--filing-aside' : '',
      swipeTracking ? 'thread-row--swiping' : '',
      swipeSettling ? 'thread-row--settling' : '',
      props.keyboardFocused ? 'thread-row--keyboard-focused' : '',
    ]"
    role="option"
    :aria-selected="props.selected"
    :aria-current="props.active ? 'true' : undefined"
    :aria-label="rowLabel"
    :aria-posinset="props.posInSet"
    :aria-setsize="props.setSize"
    :tabindex="props.active ? 0 : -1"
    :draggable="!isTouchSwiping"
    @dragstart="onDragStart"
    @click="emitActivate"
    @contextmenu.prevent.stop="openContextMenu"
    @pointerdown="onSwipePointerDown"
    @pointermove="onSwipePointerMove"
    @pointerup="onSwipePointerEnd"
    @pointercancel="onSwipePointerCancel"
    @keydown.enter.self.prevent="emitActivate"
    @keydown.space.self.prevent="emitActivate"
  >
    <div
      class="thread-row__swipe-track"
      :class="[
        `thread-row__swipe-track--${swipeTone}`,
        swipeDirection ? `thread-row__swipe-track--${swipeDirection}` : '',
      ]"
      aria-hidden="true"
    >
      <Transition name="swipe-action" mode="out-in">
        <span
          v-if="swipeCandidateAction && swipeDirection"
          :key="`${swipeDirection}-${swipeCandidateAction}-${swipeIsLong ? 'long' : 'short'}`"
          :data-swipe-action="swipeCandidateAction"
          :data-swipe-slot="swipeCandidateSlot"
          class="thread-row__swipe-action"
          :class="[
            `thread-row__swipe-action--${swipeDirection}`,
            { 'is-armed': swipeAction === swipeCandidateAction },
          ]"
          :style="swipeRevealStyle"
        >
          <span class="thread-row__swipe-icon">
            <AppIcon :icon="swipeIcon" />
          </span>
          <span class="thread-row__swipe-label">{{ swipeActionLabel }}</span>
        </span>
      </Transition>
    </div>

    <div
      data-swipe-surface
      class="thread-row__surface relative grid h-full grid-cols-[auto_minmax(0,1fr)] items-center rounded-xl"
      :class="[
        // The open thread looks the same whether a click or `j` opened it; the
        // cursor's tint is for rows the keys reach without opening them.
        props.selected
          ? 'thread-row__surface--selected'
          : props.active
            ? 'thread-row__surface--open'
            : props.keyboardFocused
              ? 'thread-row__surface--keyboard-focused'
              : 'thread-row__surface--idle',
      ]"
      :style="swipeSurfaceStyle"
    >
    <span v-if="isCheckingOff" class="thread-row__done-cue" aria-hidden="true">
      <span class="thread-row__done-seal">
        <AppIcon :icon="Check" size="lg" />
      </span>
    </span>

    <span
      class="thread-row__avatar relative h-9 w-9 shrink-0 rounded-full"
      data-test="thread-row-check"
      @click.stop="emitCheck"
    >
      <!-- A draft row says so in the avatar's place: a darkened face with the
           pencil on top let the initials show through the glyph. -->
      <!-- Selected: the avatar is the checkbox it already acts as, so it
           shows the check. A tint alone read like a hover. -->
      <span v-if="props.selected" class="thread-row__checked" aria-hidden="true">
        <AppIcon :icon="Check" />
      </span>
      <span v-else-if="props.thread.hasDraft" class="thread-row__draft-avatar" aria-hidden="true" />
      <Avatar
        v-else
        :name="primaryParticipantName"
        :email="primaryParticipantEmail"
        :size="36"
      />
      <AvatarUnreadDot v-if="isUnread" />
      <AppIcon v-if="props.thread.hasDraft && !props.selected" class="thread-row__draft-pencil absolute inset-[8px]" :icon="FilePen" size="lg" />
    </span>

    <div class="relative flex min-h-0 min-w-0 flex-col justify-center">
      <div class="thread-row-header grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-start">
        <span class="flex min-w-0 items-center gap-1.5">
          <span
            v-if="props.thread.hasDraft"
            class="thread-row__draft-label shrink-0 text-sm font-strong"
          >
            {{ $t('thread.row.draftPrefix') }}
          </span>
          <span
            class="block min-w-0 truncate text-md transition-colors"
            :class="isUnread ? 'font-strong text-primary' : props.active ? 'font-medium text-primary' : 'font-medium text-secondary'"
          >
            {{ primaryParticipantLabel }}
          </span>
        </span>
      </div>

      <div class="mt-0.5 flex min-w-0 items-center gap-1.5">
        <span
          class="min-w-0 truncate text-sm transition-colors"
          :class="
            isUnread
              ? 'font-medium text-primary'
              : props.active
                ? 'font-medium text-primary'
                : 'font-medium text-secondary'
          "
        >
          <template v-for="(segment, index) in subjectSegments" :key="index"><mark v-if="segment.marked" class="thread-row__match">{{ segment.text }}</mark><template v-else>{{ segment.text }}</template></template>
        </span>
        <CountBadge v-if="sentMessageCount > 1" :value="sentMessageCount" />
      </div>

      <div class="mt-0.5 flex min-w-0 items-center gap-2">
        <!-- The filter's verdict reads as words, not a colour: it is the one
             thing on the row the user may have to answer. -->
        <span
          v-if="props.thread.likelySpam || props.thread.spamMoved"
          class="spam-label"
          :title="props.thread.spamMoved ? $t('thread.spam.movedHint') : $t('thread.spam.rowHint')"
        >
          <AppIcon :icon="ShieldAlert" size="sm" />
          {{ props.thread.spamMoved ? $t('thread.spam.moved') : $t('thread.spam.likely') }}
        </span>
        <span
          v-if="followUp || laterLabel"
          class="follow-up-label"
          :class="{ 'follow-up-label--due': followUpDue, 'follow-up-label--later': !followUp }"
          :title="followUp ? $d(new Date(followUp.due_at), 'long') : undefined"
        >
          <AppIcon :icon="Clock" size="sm" />
          {{ followUp ? followUpLabel : laterLabel }}
        </span>
        <span class="min-w-0 flex-1 truncate text-xs leading-[1.5] text-tertiary">
          <template v-for="(segment, index) in snippetSegments" :key="index"><mark v-if="segment.marked" class="thread-row__match">{{ segment.text }}</mark><template v-else>{{ segment.text }}</template></template>
        </span>
        <AppIcon v-if="props.thread.isStarred" class="shrink-0" style="color: var(--accent-yellow)" :icon="Pin" size="sm" />
        <AppIcon v-if="props.thread.isMuted" class="shrink-0 text-tertiary" :icon="BellOff" size="sm" />
        <AppIcon v-if="props.thread.hasAttachments" class="shrink-0 text-tertiary" :icon="Paperclip" size="sm" />
      </div>
      <!-- In the text column, so the time sits on the sender line at any row height. -->
      <ListRowMeta class="thread-row__meta" :time="formattedTime">
        <ThreadListQuickActions :done="isDone" @action="quickAction" />
      </ListRowMeta>
    </div>
    </div>
  </article>
  <ContextMenu
    v-if="contextMenuMounted"
    :open="contextMenuOpen"
    :anchor="contextMenuAnchor"
    :return-to="contextMenuTrigger"
    :label="$t('thread.row.menuLabel')"
    @close="closeContextMenu"
  >
    <div class="menu-group" @mouseenter="senderMenuAnchor = null">
      <MenuItem
        :icon="targetsAreDone ? 'inbox' : 'check'"
        :label="targetsAreDone ? $t('thread.actions.moveToInbox') : $t('common.done')"
        :shortcut="hint(targetsAreDone ? 'moveInbox' : 'markDone')"
        @select="markDone"
      />
      <MenuItem
        icon="clock"
        :label="$t('thread.actions.snooze')"
        :shortcut="hint('moveSnoozed')"
        @select="pickSnooze()"
      />
      <MenuItem
        :icon="props.thread.workflowState === 'aside' ? 'inbox' : 'aside'"
        :label="props.thread.workflowState === 'aside' ? $t('thread.actions.moveToInbox') : $t('thread.actions.setAside')"
        :shortcut="hint(props.thread.workflowState === 'aside' ? 'moveInbox' : 'setAside')"
        @select="toggleAside"
      />
      <MenuItem
        :icon="props.thread.isStarred ? 'unpin' : 'pin'"
        :label="props.thread.isStarred ? $t('thread.actions.unpinMenu') : $t('thread.actions.pin')"
        :shortcut="hint('pin')"
        @select="togglePinned"
      />
      <MenuItem
        :icon="isUnread ? 'envelope-open' : 'envelope'"
        :label="isUnread ? $t('thread.actions.markRead') : $t('thread.actions.markUnread')"
        :shortcut="hint('toggleRead')"
        @select="toggleRead"
      />
      <MenuItem
        icon="bell"
        :label="followUp ? $t('thread.followUp.change') : $t('thread.followUp.set')"
        :shortcut="hint('followUp')"
        @select="pickFollowUp()"
      />
      <MenuItem v-if="followUp" icon="check" :label="$t('thread.followUp.done')" @select="cancelFollowUp" />
      <MenuItem v-if="showNotSpam" icon="inbox" :label="$t('thread.actions.notSpam')" :shortcut="hint('markNotSpam')" @select="markNotSpam" />
    </div>

    <div class="menu-group" @mouseenter="senderMenuAnchor = null">
      <MenuItem
        icon="bolt"
        :label="$t('thread.actions.priority')"
        :checked="props.thread.priority >= 2"
        :shortcut="hint('priority')"
        @select="toggleThreadPriority"
      />
      <MenuItem icon="topic" :label="$t('thread.actions.fileTo')" :shortcut="hint('fileTo')" @select="fileTo" />
      <MenuItem icon="link" :label="$t('thread.link.copy')" :shortcut="hint('copyLink')" @select="copyLink" />
    </div>

    <div class="menu-group">
      <MenuItem
        icon="person"
        :label="$t('thread.row.sender')"
        submenu
        :expanded="senderMenuAnchor !== null"
        @mouseenter="openSenderMenu"
        @select="openSenderMenu"
      />
    </div>
  </ContextMenu>

  <ContextMenu
    v-if="senderMenuMounted"
    :open="contextMenuOpen && senderMenuAnchor !== null"
    :anchor="senderMenuAnchor"
    :return-to="senderMenuTrigger"
    :label="$t('thread.row.senderMenuLabel', { email: primaryParticipantEmail })"
    nested
    :width="224"
    @close="senderMenuAnchor = null"
  >
    <SenderFilingMenu
      :account-id="props.thread.accountId"
      :email="primaryParticipantEmail"
      @close="closeContextMenu"
    />
  </ContextMenu>
</template>

<style scoped>
.spam-label {
  display: inline-flex;
  flex: 0 0 auto;
  align-items: center;
  gap: var(--space-2xs);
  color: var(--accent-red-soft);
  font-size: var(--font-size-xs);
  font-weight: var(--weight-strong);
  white-space: nowrap;
}

.follow-up-label {
  display: inline-flex;
  flex: 0 0 auto;
  align-items: center;
  gap: 4px;
  max-width: 132px;
  overflow: hidden;
  color: var(--accent-amber);
  font-size: 11px;
  font-weight: var(--weight-strong);
  white-space: nowrap;
}

.follow-up-label--due {
  color: var(--accent-red);
}

.follow-up-label--later {
  color: var(--text-secondary);
}

.follow-up-label svg {
  flex: 0 0 auto;
}

.thread-row {
  touch-action: pan-y pinch-zoom;
  /* The pane it sits on, opaque, so the swipe track below stays hidden until
     the surface actually moves. */
  background: var(--bg-list);
}

.thread-row__match {
  border-radius: var(--radius-xs);
  /* The accent's tint: the active surface was barely off the row, and the
     same as a selected row's fill, so the hit vanished once focused. */
  background: color-mix(in srgb, var(--accent-primary) 26%, transparent);
  color: var(--text-primary);
  font-weight: var(--weight-semibold);
}

.thread-row__checked {
  display: grid;
  place-items: center;
  width: 36px;
  height: 36px;
  border-radius: var(--radius-full);
  background: var(--accent-primary);
  color: var(--text-on-accent);
}

.thread-row__draft-avatar {
  display: block;
  width: 36px;
  height: 36px;
  border-radius: var(--radius-full);
  background: color-mix(in srgb, var(--accent-primary) 16%, var(--bg-surface));
  box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--accent-primary) 34%, transparent);
}

.thread-row__draft-label {
  /* The text tone of the accent, not its fill: on a selected dark row the
     fill tone sank into the row. */
  color: var(--text-accent);
}

.thread-row__draft-pencil {
  color: var(--text-accent);
}

.thread-row__surface--open .thread-row__avatar {
  --avatar-dot-surface: var(--bg-surface);
}

.thread-row__surface:hover .thread-row__avatar {
  --avatar-dot-surface: var(--bg-hover);
}

.thread-row__surface {
  z-index: 2;
  /* Set by ThreadGroupList from its width, never by a container query here. */
  gap: var(--thread-row-inset, 12px);
  padding-inline: var(--thread-row-inset, 12px);
  /* One variable per state, so the quick actions can fade the text out
     into the very fill the row has. */
  --row-bg: var(--bg-list);
  background: var(--row-bg);
  transition: transform var(--duration-slow) var(--ease-out),
    background-color var(--duration-normal) var(--ease-out);
}

/* The open thread is a sheet lifted off the list, the same treatment the
   active nav item gets. On paper a fill alone is a 1.07:1 step, so the petrol
   ring says "this one" where the sheet alone only says "raised" — the same
   pair marks the open search result. */
/* Hover only where there is a pointer that hovers: a tap leaves WebKit's
   :hover stuck on the row under the finger, which then showed its actions. */
@media (hover: hover) {
  .thread-row:hover .thread-row__surface--idle {
    --row-bg: var(--bg-hover);
  }
}

.thread-row__surface--selected {
  --row-bg: color-mix(in srgb, var(--accent-primary) 14%, var(--bg-list));
}

.thread-row__surface--open {
  --row-bg: var(--bg-surface);
  box-shadow: var(--selection-edge), var(--shadow-sm);
}

/* Moving through checked rows: the check keeps its tint, the cursor adds the ring. */
.thread-row--keyboard-focused .thread-row__surface--selected {
  box-shadow: var(--selection-edge);
}

.thread-row__surface--keyboard-focused {
  --row-bg: color-mix(in srgb, var(--accent-primary) 16%, var(--bg-list));
  box-shadow:
    inset 0 0 0 1px color-mix(in srgb, var(--accent-primary) 44%, transparent),
    var(--shadow-glow);
}

/* The sliding surface paints over the article. Draw tab focus on that
   surface, inside the fixed-height slot, so it is neither hidden nor clipped. */
.thread-row:focus-visible {
  outline: none;
}

.thread-row:focus-visible:not(.thread-row--keyboard-focused) .thread-row__surface {
  outline: var(--border-focus);
  outline-offset: calc(-1 * var(--space-2xs));
}

.thread-row--swiping .thread-row__surface {
  transition: none;
}

.thread-row--settling .thread-row__surface {
  transition-duration: var(--duration-normal);
}

.thread-row__swipe-track {
  position: absolute;
  inset: 0;
  z-index: 1;
  overflow: hidden;
  border-radius: inherit;
  background: var(--bg-inset);
  transition: background-color var(--duration-fast) var(--ease-out);
}

.thread-row__swipe-track--blue { background: var(--swipe-blue); }
.thread-row__swipe-track--green { background: var(--swipe-green); }
.thread-row__swipe-track--amber { background: var(--swipe-amber); }
.thread-row__swipe-track--cyan { background: var(--swipe-cyan); }
.thread-row__swipe-track--red { background: var(--swipe-red); }
.thread-row__swipe-track--neutral { background: var(--bg-inset); }

/* At rest the well stays clear: the dark inset fringes the surface's rounded
   corners and drew a faint box around every row on a phone. It shows once the
   surface actually moves. */
.thread-row:not(.thread-row--swiping):not(.thread-row--settling) .thread-row__swipe-track--neutral {
  background: transparent;
}

.thread-row__swipe-action {
  --swipe-progress: 0;
  position: absolute;
  inset-block: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  min-width: 72px;
  max-width: 224px;
  overflow: hidden;
  padding-inline: 12px;
  color: var(--text-on-accent);
  font-size: 12px;
  font-weight: var(--weight-bold);
  letter-spacing: 0.01em;
  opacity: calc(0.55 + var(--swipe-progress) * 0.45);
  transition: opacity var(--duration-fast) linear,
    width var(--duration-fast) linear;
}

.thread-row__swipe-action--right {
  left: 0;
}

.thread-row__swipe-action--left {
  right: 0;
  flex-direction: row-reverse;
}

.thread-row__swipe-icon {
  display: grid;
  place-items: center;
  width: 31px;
  height: 31px;
  flex: none;
  border: 1.5px solid currentColor;
  border-radius: var(--radius-full);
  background: rgba(255, 255, 255, .08);
  transition: background-color var(--duration-fast) var(--ease-out),
    transform var(--duration-normal) cubic-bezier(0.2, 0.85, 0.3, 1.28);
}

.thread-row__swipe-action.is-armed .thread-row__swipe-icon {
  background: rgba(255, 255, 255, .2);
  transform: scale(1.1);
}

.thread-row__swipe-label {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.swipe-action-enter-active,
.swipe-action-leave-active {
  transition: opacity var(--duration-fast) var(--ease-out),
    transform var(--duration-fast) var(--ease-out);
}

.swipe-action-enter-from,
.swipe-action-leave-to {
  opacity: 0;
  transform: scale(.93);
}

/* Duration must match THREAD_LEAVE_MS in useWorkflow.ts. The first beat confirms
   the action; the second files the row away while ThreadGroupList closes its
   reserved virtual-list slot. */
.thread-row--leaving {
  pointer-events: none;
  transform-origin: 60% 50%;
  animation: thread-row-leave var(--duration-slow) cubic-bezier(0.32, 0, 0.15, 1) forwards;
}

.thread-row--checking-off {
  background: color-mix(in srgb, var(--accent-green) 11%, var(--bg-base));
}

.thread-row--checking-off .thread-row__surface {
  background: color-mix(in srgb, var(--accent-green) 11%, var(--bg-base));
}

.thread-row__done-cue {
  position: absolute;
  inset: 0;
  z-index: 4;
  display: flex;
  align-items: center;
  justify-content: flex-end;
  padding-right: 16px;
  pointer-events: none;
  background: linear-gradient(
    90deg,
    transparent 42%,
    color-mix(in srgb, var(--accent-green) 13%, var(--bg-base)) 100%
  );
  opacity: 0;
  animation: thread-row-done-cue var(--duration-slow) cubic-bezier(0.2, 0.8, 0.2, 1) forwards;
}

.thread-row__done-seal {
  display: grid;
  place-items: center;
  width: 38px;
  height: 38px;
  border-radius: var(--radius-full);
  color: var(--accent-green);
  background: color-mix(in srgb, var(--accent-green) 20%, var(--bg-raised));
  box-shadow:
    0 0 0 1px color-mix(in srgb, var(--accent-green) 26%, transparent),
    0 8px 24px color-mix(in srgb, var(--accent-green) 18%, transparent);
  transform: scale(0.55) rotate(-8deg);
  animation: thread-row-done-seal var(--duration-slow) cubic-bezier(0.2, 0.8, 0.2, 1) forwards;
}

.thread-row__done-seal svg {
  width: 22px;
  height: 22px;
}

.thread-row__done-seal :deep(path) {
  stroke-dasharray: 24;
  stroke-dashoffset: 24;
  animation: thread-row-done-check 170ms 45ms var(--ease-out) forwards;
}
@keyframes thread-row-leave {
  0%, 38% {
    opacity: 1;
    transform: translateX(0) scale(1);
  }
  to {
    opacity: 0;
    transform: translateX(34px) scale(0.985);
  }
}

@keyframes thread-row-leave-left {
  0%, 38% {
    opacity: 1;
    transform: translateX(0) scale(1);
  }
  to {
    opacity: 0;
    transform: translateX(-34px) scale(0.985);
  }
}

.thread-row--filing-aside {
  animation-name: thread-row-leave-left;
}

@keyframes thread-row-done-cue {
  0% { opacity: 0; }
  18%, 58% { opacity: 1; }
  100% { opacity: 0; transform: translateX(12px); }
}

@keyframes thread-row-done-seal {
  0% { opacity: 0; transform: scale(0.55) rotate(-8deg); }
  25%, 58% { opacity: 1; transform: scale(1) rotate(0); }
  100% { opacity: 0; transform: scale(0.92) translateX(8px); }
}

@keyframes thread-row-done-check {
  to { stroke-dashoffset: 0; }
}
.thread-row__meta {
  position: absolute;
  top: 0;
  right: 0;
  bottom: 0;
}

.thread-row-header {
  gap: var(--thread-row-header-gap, 8px);
  padding-right: calc(2 * var(--space-2xl) + var(--space-xs));
}

/* The pointer's shortcut, not the keyboard's: a row that is merely selected or
   focused keeps its time and pin, which the keys never needed covered. Tabbing
   onto the buttons themselves still shows them. */
.thread-row:has(.list-row-meta__actions :focus-visible) {
  --row-actions-visible: 1;
  --row-actions-events: auto;
}

@media (hover: hover) {
  .thread-row:hover {
    --row-actions-visible: 1;
    --row-actions-events: auto;
  }
}
@media (prefers-reduced-motion: reduce) {
  .thread-row--leaving,
  .thread-row__done-cue,
  .thread-row__done-seal,
  .thread-row__done-seal path {
    animation: none;
  }

  .thread-row--leaving {
    opacity: 0;
  }
}
</style>
