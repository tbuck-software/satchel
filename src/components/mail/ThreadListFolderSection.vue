<script setup lang="ts">
import Avatar from '@/components/common/Avatar.vue';
import FolderPreviewCard from '@/components/mail/FolderPreviewCard.vue';
import SmartBucketIcon from '@/components/mail/SmartBucketIcon.vue';
import TopicsFolderCard from '@/components/topics/TopicsFolderCard.vue';
import type { SmartInboxBucketSummary } from '@/utils/threadList';
import type { SmartInboxBucketPreviewItem } from '@/stores/threads';
import type { BackendTopic } from '@/types/topics';

/**
 * The smart-folder section: the topics folder, when there is one, and a card
 * per bucket. The list sets this row's height; the cards' own come from
 * `--folder-card-h` and `--folder-card-gap`, bound on the list's scroller.
 */
defineProps<{
  folders: SmartInboxBucketSummary[];
  topics?: BackendTopic[];
  /** An empty topics folder stays out of the section entirely. */
  topicsVisible: boolean;
  /** Names on a card's preview line: two on the desktop, one on the phone. */
  previewLimit: number;
  keyboardNavigationActive?: boolean;
  focusedTargetKey?: string;
}>();

const emit = defineEmits<{
  openTopics: [];
  createTopic: [];
  openBucket: [bucketId: string];
}>();

function folderChips(folder: { previewItems: SmartInboxBucketPreviewItem[] }) {
  return folder.previewItems.map((preview) => ({
    id: preview.id,
    unread: preview.unreadCount > 0,
    title: `${preview.senderName}: ${preview.subject}`,
    senderName: preview.senderName,
    senderEmail: preview.senderEmail,
  }));
}
</script>

<template>
<section
  class="border-b border-border/50 bg-list px-5"
  :aria-label="$t('thread.list.smartGroups')"
>
  <div class="-mx-3 grid min-w-0 gap-[var(--folder-card-gap)]">
    <TopicsFolderCard
      v-if="topicsVisible && topics"
      :topics="topics"
      :preview-limit="previewLimit"
      target-key="topics"
      :keyboard-focused="keyboardNavigationActive && focusedTargetKey === 'topics'"
      @open="emit('openTopics')"
      @create="emit('createTopic')"
    />
    <FolderPreviewCard
      v-for="folder in folders"
      :key="folder.id"
      :label="folder.label"
      :count="folder.count"
      :unread-count="folder.unreadCount"
      :chips="folderChips(folder)"
      :preview-limit="previewLimit"
      :target-key="`bucket:${folder.id}`"
      :keyboard-focused="keyboardNavigationActive && focusedTargetKey === `bucket:${folder.id}`"
      :aria-label="folder.unreadCount > 0
        ? $t('thread.list.folderAriaUnread', { label: folder.label, count: folder.count, unread: folder.unreadCount })
        : $t('thread.list.folderAria', { label: folder.label, count: folder.count })"
      @click="emit('openBucket', folder.id)"
    >
      <template #icon>
        <SmartBucketIcon
          :bucket-key="folder.key"
          :tone="folder.tone"
          :size="36"
          shape="glyph"
        />
      </template>
      <template #chip="{ chip }">
        <Avatar :name="chip.senderName" :email="chip.senderEmail" :size="18" />
        <span class="min-w-0 truncate">{{ chip.senderName }}</span>
      </template>
    </FolderPreviewCard>
  </div>
</section>
</template>
