<script setup lang="ts">
import { Check, ChevronRight, MailOpen } from 'lucide';
import AppIcon from '@/components/ui/AppIcon.vue';
import CardButton from '@/components/ui/CardButton.vue';
import IconButton from '@/components/ui/IconButton.vue';
import SmartBucketIcon from '@/components/mail/SmartBucketIcon.vue';
import type { SmartInboxBucketSummary } from '@/utils/threadList';

/** One smart bucket as a row of the list; its height is `--bucket-h`, bound on the scroller. */
defineProps<{
  bucket: SmartInboxBucketSummary;
  keyboardFocused: boolean;
  /** Whether every thread of the bucket is done already: nothing left to check off. */
  allDone?: (threadIds: readonly string[]) => boolean;
}>();

const emit = defineEmits<{
  open: [];
  action: [payload: { threadIds: string[]; action: 'done' | 'read' }];
}>();
</script>

<template>
<!-- The row's button holds the identity; the actions beside it are
     siblings, so a key on one never reaches the other. -->
<section
  class="group/bucket mx-2 flex h-[var(--bucket-h)] cursor-pointer items-center gap-3 rounded-xl px-3 transition-colors hover:bg-hover"
  :class="{ 'list-target--keyboard-focused': keyboardFocused }"
  @click.self="emit('open')"
>
  <CardButton
    class="flex h-full min-w-0 flex-1 cursor-pointer items-center gap-3 border-0 bg-transparent text-left"
    :data-list-target-key="`bucket:${bucket.id}`"
    @click="emit('open')"
  >
    <SmartBucketIcon :bucket-key="bucket.key" :tone="bucket.tone" />

    <span class="block min-w-0 flex-1">
      <span class="flex min-w-0 items-baseline gap-2">
        <span class="truncate text-md font-semibold text-primary">{{ bucket.label }}</span>
        <span class="shrink-0 text-xs font-semibold text-tertiary tabular-nums">{{ bucket.count }}</span>
        <span
          v-if="bucket.unreadCount > 0"
          class="inline-flex h-[18px] min-w-[18px] items-center justify-center rounded-full bg-accent-primary px-[6px] text-3xs font-bold text-on-accent tabular-nums"
        >
          {{ bucket.unreadCount }}
        </span>
      </span>
      <span class="mt-0.5 block min-w-0 truncate text-xs text-tertiary">{{ bucket.previewText }}</span>
    </span>
  </CardButton>

  <div class="bucket-actions flex shrink-0 items-center gap-1">
    <IconButton
      :title="$t('thread.list.markAllRead')"
      :aria-label="$t('thread.list.markAllRead')"
      @click="emit('action', { threadIds: bucket.threadIds, action: 'read' })"
    >
      <AppIcon :icon="MailOpen" />
    </IconButton>
    <IconButton
      v-if="!allDone?.(bucket.threadIds)"
      :title="$t('thread.list.checkAll')"
      :aria-label="$t('thread.list.checkAll')"
      @click="emit('action', { threadIds: bucket.threadIds, action: 'done' })"
    >
      <AppIcon :icon="Check" />
    </IconButton>
  </div>

  <!-- The row opens a page of its own, and says so even at rest. -->
  <AppIcon :icon="ChevronRight" class="pointer-events-none shrink-0 text-tertiary" />
</section>
</template>

<style scoped>
/* Hidden at rest, and inert while hidden: on touch the row opens, it does not
   trade taps with buttons the finger cannot see. */
.bucket-actions {
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--duration-fast) var(--ease-out);
}

.bucket-actions:focus-within {
  opacity: 1;
  pointer-events: auto;
}

@media (hover: hover) {
  .group\/bucket:hover .bucket-actions {
    opacity: 1;
    pointer-events: auto;
  }
}
</style>

<style scoped src="./threadListTarget.css"></style>
