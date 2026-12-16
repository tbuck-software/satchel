<script setup lang="ts">
import { computed, defineAsyncComponent, ref, shallowRef, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import type { Thread } from '@/types/mail';
import type { AnchorBox } from '@/utils/popoverPlacement';
import ContextMenu from '@/components/ui/ContextMenu.vue';
import MenuItem from '@/components/ui/MenuItem.vue';
import { useThreadActions } from '@/composables/useThreadActions';
import { useShortcutHints } from '@/composables/useShortcutHints';
import { useToast } from '@/composables/useToast';
import { useThreadsStore } from '@/stores/threads';
import { useUiStore } from '@/stores/ui';
import { useShellSignalsStore } from '@/stores/shellSignals';
import { localeFormatter } from '@/utils/listTime';
import { transportErrorLabel } from '@/utils/transportLabels';
import { offersNotSpam } from '@/utils/threadList';

const SenderFilingMenu = defineAsyncComponent(() => import('@/components/mail/SenderFilingMenu.vue'));

const props = defineProps<{
  open: boolean;
  thread: Thread;
  anchor: AnchorBox | null;
  returnTo: WeakRef<HTMLElement> | null;
  primaryEmail: string;
}>();

const emit = defineEmits<{
  close: [];
}>();

const { t } = useI18n();
const threadActions = useThreadActions();
const threadsStore = useThreadsStore();
const signals = useShellSignalsStore();
const { hint } = useShortcutHints();
const toast = useToast();
const ui = useUiStore();

const senderMenuAnchor = ref<AnchorBox | null>(null);
const senderMenuMounted = ref(false);
const senderMenuTrigger = shallowRef<WeakRef<HTMLElement> | null>(null);

watch(() => props.open, (isOpen) => {
  if (!isOpen) senderMenuAnchor.value = null;
});

const isUnread = computed(() => props.thread.unreadCount > 0);
const isDone = computed(() => props.thread.workflowState === 'done');
const inLater = computed(() => threadsStore.workflowFilter === 'later');
const followUp = computed(() =>
  inLater.value && props.thread.workflowState === 'waiting'
    ? signals.followUpForThread(props.thread.id)
    : null,
);

function closeMenu() {
  senderMenuAnchor.value = null;
  emit('close');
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

const showNotSpam = computed(() => offersNotSpam(props.thread, threadsStore.mailboxFilter));

async function togglePinned() {
  closeMenu();
  await threadActions.setPinned(actionThreadIds(), !props.thread.isStarred);
}

async function toggleAside() {
  closeMenu();
  const ids = actionThreadIds();
  if (props.thread.workflowState === 'aside') await threadActions.moveToInbox(ids);
  else await threadActions.setAside(ids);
}

async function markDone() {
  closeMenu();
  await threadActions.toggleDone(actionThreadIds());
}

async function markNotSpam() {
  closeMenu();
  await threadActions.markNotSpam(actionThreadIds());
}

async function toggleRead() {
  closeMenu();
  await threadActions.setRead(actionThreadIds(), isUnread.value);
}

function copyLink() {
  closeMenu();
  void import('@/composables/useMessageLinks').then(({ useMessageLinks }) => useMessageLinks().copy(props.thread.id));
}

function fileTo() {
  closeMenu();
  const selected = threadsStore.selectedThreadIds;
  const itemIds = selected.includes(props.thread.id) ? [...selected] : [props.thread.id];
  void import('@/stores/topics').then(({ useTopicsStore }) => useTopicsStore().openPicker({ itemType: 'thread', itemIds }));
}

async function toggleThreadPriority() {
  closeMenu();
  threadsStore.adoptListedThreads([props.thread.id]);
  await threadActions.togglePriority(props.thread.id);
}

async function cancelFollowUp() {
  closeMenu();
  const { useFollowUpsStore } = await import('@/stores/followUps');
  await useFollowUpsStore().cancel(props.thread.id);
}

function pickFollowUp() {
  const anchor = props.anchor;
  closeMenu();
  ui.openReminderPicker([], {
    anchor,
    choice: { title: followUp.value ? t('thread.followUp.change') : t('thread.followUp.set'), onChoose: (date) => void applyFollowUp(date) },
  });
}

function pickSnooze() {
  const anchor = props.anchor;
  closeMenu();
  ui.openReminderPicker(actionThreadIds(), { anchor });
}

async function applyFollowUp(date: string) {
  try {
    const { useFollowUpsStore } = await import('@/stores/followUps');
    await useFollowUpsStore().schedule(props.thread.id, date);
    toast.success(t('thread.followUp.scheduled', {
      date: localeFormatter('followUpScheduled', { day: '2-digit', month: 'short' })
        .format(new Date(date)),
    }));
  } catch (err) {
    toast.error(t('thread.followUp.failed', { detail: transportErrorLabel(err) }));
  }
}
</script>

<template>
  <ContextMenu
    :open="props.open"
    :anchor="props.anchor"
    :return-to="props.returnTo"
    :label="$t('thread.row.menuLabel')"
    @close="closeMenu"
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
        @select="pickSnooze"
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
        @select="pickFollowUp"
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
    :open="props.open && senderMenuAnchor !== null"
    :anchor="senderMenuAnchor"
    :return-to="senderMenuTrigger"
    :label="$t('thread.row.senderMenuLabel', { email: props.primaryEmail })"
    nested
    :width="224"
    @close="senderMenuAnchor = null"
  >
    <SenderFilingMenu
      :account-id="props.thread.accountId"
      :email="props.primaryEmail"
      @close="closeMenu"
    />
  </ContextMenu>
</template>
