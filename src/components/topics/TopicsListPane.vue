<script setup lang="ts">
import { useI18n } from 'vue-i18n';
import { Check, ChevronLeft, Plus } from 'lucide';
import AppIcon from '@/components/ui/AppIcon.vue';
import Avatar from '@/components/common/Avatar.vue';
import CardButton from '@/components/ui/CardButton.vue';
import CountBadge from '@/components/ui/CountBadge.vue';
import IconButton from '@/components/ui/IconButton.vue';
import PaneHeader from '@/components/ui/PaneHeader.vue';
import SectionHeading from '@/components/ui/SectionHeading.vue';
import { useShellSignalsStore } from '@/stores/shellSignals';
import { formatListTime } from '@/utils/listTime';

const emit = defineEmits<{
  back: [];
  create: [];
  openTopic: [id: string];
}>();

const { t } = useI18n();
const signals = useShellSignalsStore();

/** Description stand-in when a topic has none, mirroring the mail row's subject line. */
function topicMetaLabel(topic: { item_count: number; note_count: number }): string {
  const items = t('inbox.topics.items', topic.item_count);
  const notes = t('inbox.topics.notes', topic.note_count);
  return `${items} · ${notes}`;
}
</script>

<template>
  <PaneHeader :title="$t('inbox.topics.title')" :count="signals.activeTopics.length">
    <template #leading>
      <IconButton :title="$t('common.back')" @click="emit('back')">
        <AppIcon :icon="ChevronLeft" size="lg" />
      </IconButton>
    </template>
    <template #actions>
      <IconButton :title="$t('inbox.topics.new')" @click="emit('create')">
        <AppIcon :icon="Plus" />
      </IconButton>
    </template>
  </PaneHeader>

  <div class="topics-view row-start-4">
    <!-- Rows share the mail rows' visual language: same avatar footprint,
         unread dot, type scale and compact time. A topic is read like a mail. -->
    <CardButton
      v-for="topic in signals.activeTopics"
      :key="topic.id"
      class="group relative mb-1 grid h-[72px] w-full cursor-pointer select-none grid-cols-[auto_minmax(0,1fr)] items-center gap-3 overflow-hidden rounded-xl border-0 px-3 text-left transition-colors"
      :class="
        signals.activeTopicId === topic.id
          ? 'bg-surface shadow-sm'
          : 'bg-transparent hover:bg-hover'
      "
      @click="emit('openTopic', topic.id)"
    >
      <!-- Staged like the folder chips: icon, else newest sender, else initials. -->
      <span v-if="topic.icon" class="topic-avatar-emoji" aria-hidden="true">{{ topic.icon }}</span>
      <Avatar
        v-else
        :name="topic.last_sender_name || topic.last_sender_email || topic.name"
        :email="topic.last_sender_email"
        :size="38"
        aria-hidden="true"
      />
      <span class="flex min-h-0 min-w-0 flex-col justify-center">
        <span class="grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-start gap-2">
          <span class="flex min-w-0 items-center gap-1.5">
            <span
              v-if="topic.unread_count > 0"
              class="h-1.5 w-1.5 shrink-0 rounded-full bg-accent-primary"
              aria-hidden="true"
            />
            <span
              class="block min-w-0 truncate text-md transition-colors"
              :class="
                signals.activeTopicId === topic.id || topic.unread_count > 0
                  ? 'font-strong text-primary'
                  : 'font-medium text-secondary'
              "
            >
              {{ topic.name }}
            </span>
          </span>
          <span class="whitespace-nowrap pt-0.5 text-right text-xs leading-[1.4] text-tertiary tabular-nums">
            {{ formatListTime(topic.updated_at) }}
          </span>
        </span>
        <span class="mt-0.5 flex min-w-0 items-center gap-[7px]">
          <span
            class="min-w-0 truncate text-sm"
            :class="
              signals.activeTopicId === topic.id || topic.unread_count > 0
                ? 'font-medium text-[color-mix(in_srgb,var(--text-primary)_78%,var(--text-secondary))]'
                : 'font-medium text-[color-mix(in_srgb,var(--text-secondary)_82%,var(--text-tertiary))]'
            "
          >
            {{ topic.description || topicMetaLabel(topic) }}
          </span>
          <span
            v-if="topic.due_date && topic.due_date <= new Date().toISOString()"
            class="topics-folder__due"
          >{{ $t('inbox.topics.due') }}</span>
          <CountBadge v-if="topic.item_count > 1" :value="topic.item_count" />
        </span>
      </span>
    </CardButton>

    <p v-if="signals.activeTopics.length === 0" class="topics-view__empty">
      {{ $t('inbox.topics.empty') }}
    </p>

    <template v-if="signals.finishedTopics.length > 0">
      <SectionHeading :label="$t('common.done')" :count="signals.finishedTopics.length" class="topics-view__heading" />
      <CardButton
        v-for="topic in signals.finishedTopics"
        :key="topic.id"
        class="group relative mb-1 grid h-[56px] w-full cursor-pointer select-none grid-cols-[auto_minmax(0,1fr)] items-center gap-3 overflow-hidden rounded-xl border-0 px-3 text-left opacity-75 transition-colors"
        :class="
          signals.activeTopicId === topic.id
            ? 'bg-surface shadow-sm'
            : 'bg-transparent hover:bg-hover'
        "
        @click="emit('openTopic', topic.id)"
      >
        <span class="topic-avatar-done" aria-hidden="true">
          <AppIcon :icon="Check" />
        </span>
        <span class="grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-center gap-2">
          <span class="block min-w-0 truncate text-md font-medium text-secondary">{{ topic.name }}</span>
          <span class="whitespace-nowrap text-right text-xs leading-[1.4] text-tertiary tabular-nums">
            {{ formatListTime(topic.updated_at) }}
          </span>
        </span>
      </CardButton>
    </template>
  </div>
</template>

<style scoped>
.topics-view {
  min-height: 0;
  overflow-y: auto;
  padding: 4px 8px;
}

.topic-avatar-emoji {
  display: grid;
  place-items: center;
  width: 38px;
  height: 38px;
  border-radius: var(--radius-full);
  background: color-mix(in srgb, var(--accent-purple) 16%, transparent);
  font-size: 18px;
  line-height: 1;
  flex-shrink: 0;
}

.topic-avatar-done {
  display: grid;
  place-items: center;
  width: 38px;
  height: 38px;
  border-radius: var(--radius-full);
  background: color-mix(in srgb, var(--accent-green) 14%, transparent);
  color: var(--accent-green);
  flex-shrink: 0;
}

.topics-view__empty {
  margin: 0;
  padding: 18px 16px;
  font-size: var(--font-size-sm);
  color: var(--text-tertiary);
}

.topics-view__heading {
  padding: 14px 14px 4px;
}

.topics-folder__due {
  flex-shrink: 0;
  padding: 1px 7px;
  border-radius: var(--radius-full);
  background: color-mix(in srgb, var(--accent-amber) 16%, transparent);
  color: var(--accent-amber);
  font-size: var(--font-size-xs);
  font-weight: var(--weight-bold);
}
</style>
