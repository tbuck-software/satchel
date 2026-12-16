import { computed, ref } from 'vue';
import { defineStore } from 'pinia';
import type { BackendContact } from '@/types/contacts';
import type { BackendOutboxItem } from '@/types/outbox';
import type { BackendTopic, TopicPickerTarget } from '@/types/topics';
import type { ComposerRequest } from '@/types/composer';
import type { FollowUpDto as WireFollowUpDto } from '@/services/backend/generated/app/commands/followups/FollowUpDto';
import type { SmartFolderDto as WireSmartFolderDto } from '@/services/backend/generated/app/commands/smart_folders/SmartFolderDto';
import type { TopicMembershipReceiptDto } from '@/services/backend/generated/app/commands/topics/TopicMembershipReceiptDto';
import type { OptionalWireFields } from '@/services/backend/wireTypes';

export type AppUpdateStatus = 'hidden' | 'available' | 'downloading' | 'ready' | 'failed';
export type ShellFollowUp = OptionalWireFields<WireFollowUpDto, 'message_id' | 'note' | 'subject' | 'snippet' | 'resolved_at'>;
export type ShellSmartFolder = OptionalWireFields<WireSmartFolderDto, 'icon'>;

/**
 * Shared reactive state atoms read by the first-paint shell (`App`, `Sidebar`,
 * `InboxView`, `Avatar`, `SyncButton`, `MailboxTree`, `ThreadListItem`).
 *
 * The full feature stores (`composer`, `topics`, `contacts`, `outbox`,
 * `appUpdate`, `followUps`, `smartFolders`) bind directly to these exact `ref`
 * instances, so mutations stay synchronous and per-Pinia-instance isolated
 * while keeping those seven stores and their backend modules out of the
 * initial bundle.
 */
export const useShellSignalsStore = defineStore('shellSignals', () => {
  // Composer
  const composerRequest = ref<ComposerRequest | null>(null);
  const composerInstance = ref(0);
  const composerHostAsked = ref(0);
  const composerOpen = computed(() => composerRequest.value !== null);

  // Topics
  const topicItems = ref<BackendTopic[]>([]);
  const topicMemberships = ref<Record<string, string[]>>({});
  const topicPickerTarget = ref<TopicPickerTarget | null>(null);
  const activeTopicId = ref('');
  let topicsWriteEpoch = 0;
  function bumpTopicsWriteEpoch() {
    topicsWriteEpoch += 1;
  }
  function getTopicsWriteEpoch() {
    return topicsWriteEpoch;
  }
  const activeTopics = computed(() => topicItems.value.filter((topic) => topic.status === 'active'));
  const finishedTopics = computed(() => topicItems.value.filter((topic) => topic.status !== 'active'));

  function openTopicDetail(id: string) {
    activeTopicId.value = id;
  }

  function closeTopicDetail() {
    activeTopicId.value = '';
  }

  function closeTopicPicker() {
    topicPickerTarget.value = null;
  }

  let topicsAddItems: ((topicId: string, threadIds: string[]) => Promise<TopicMembershipReceiptDto[]>) | null = null;
  function registerTopicsAddItems(
    handler: (topicId: string, threadIds: string[]) => Promise<TopicMembershipReceiptDto[]>,
  ) {
    topicsAddItems = handler;
  }
  function getTopicsAddItems() {
    return topicsAddItems;
  }

  // Contacts (for Avatar lookup)
  const contactItems = ref<BackendContact[]>([]);
  const contactsByEmail = computed(() => {
    const map = new Map<string, BackendContact>();
    for (const contact of contactItems.value) {
      map.set(contact.email.trim().toLowerCase(), contact);
    }
    return map;
  });

  function findContactByEmail(email?: string | null): BackendContact | null {
    const normalized = email?.trim().toLowerCase();
    if (!normalized) return null;
    return contactsByEmail.value.get(normalized) ?? null;
  }

  // Outbox counts
  const outboxItems = ref<BackendOutboxItem[]>([]);
  const outboxFailedSendCount = computed(() => outboxItems.value.filter((item) =>
    item.action_type === 'send_message' && ['failed', 'delivered', 'delivery_unknown'].includes(item.status),
  ).length);
  const outboxFailedChangeCount = computed(() => outboxItems.value.filter((item) =>
    item.action_type !== 'send_message' && item.status === 'failed',
  ).length);

  // App update badge
  const appUpdateStatus = ref<AppUpdateStatus>('hidden');
  const appUpdateProgress = ref(0);
  const appUpdateVisible = computed(() => appUpdateStatus.value !== 'hidden');

  // Follow-ups
  const followUpItems = ref<ShellFollowUp[]>([]);
  const followUpByThread = computed(() => {
    const result = new Map<string, ShellFollowUp>();
    for (const item of followUpItems.value) {
      const previous = result.get(item.thread_id);
      if (!previous || item.status === 'due' || item.due_at < previous.due_at) {
        result.set(item.thread_id, item);
      }
    }
    return result;
  });

  function followUpForThread(threadId: string) {
    return followUpByThread.value.get(threadId) ?? null;
  }

  // Smart folders
  const smartFolderItems = ref<ShellSmartFolder[]>([]);
  const smartFoldersLoading = ref(false);
  const smartFoldersLoadFailed = ref(false);

  return {
    composerRequest,
    composerInstance,
    composerHostAsked,
    composerOpen,
    topicItems,
    topicMemberships,
    topicPickerTarget,
    activeTopicId,
    activeTopics,
    finishedTopics,
    openTopicDetail,
    closeTopicDetail,
    closeTopicPicker,
    bumpTopicsWriteEpoch,
    getTopicsWriteEpoch,
    registerTopicsAddItems,
    getTopicsAddItems,
    contactItems,
    contactsByEmail,
    findContactByEmail,
    outboxItems,
    outboxFailedSendCount,
    outboxFailedChangeCount,
    appUpdateStatus,
    appUpdateProgress,
    appUpdateVisible,
    followUpItems,
    followUpByThread,
    followUpForThread,
    smartFolderItems,
    smartFoldersLoading,
    smartFoldersLoadFailed,
  };
});
