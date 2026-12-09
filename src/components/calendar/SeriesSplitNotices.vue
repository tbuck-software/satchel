<script setup lang="ts">
/** Series changes that are not finished, with what was last seen of both halves. */
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';
import type { SeriesSplitStatus } from '@/composables/useCalendarSplitNotices';

defineProps<{ splits: SeriesSplitStatus[] }>();
defineEmits<{ stop: [id: string]; dismiss: [id: string] }>();

const TITLES = {
  pending: 'calendar.split.pending',
  attention: 'calendar.split.attention',
  stopped: 'calendar.split.stopped',
} as const;

const ORIGINAL: Record<string, string> = {
  uncut: 'calendar.split.original.uncut',
  changed: 'calendar.split.original.changed',
  cut: 'calendar.split.original.cut',
  cut_elsewhere: 'calendar.split.original.cutElsewhere',
  gone: 'calendar.split.original.gone',
  unknown: 'calendar.split.original.unknown',
};

const CONTINUATION: Record<string, string> = {
  present: 'calendar.split.continuation.present',
  changed: 'calendar.split.continuation.changed',
  absent: 'calendar.split.continuation.absent',
  unknown: 'calendar.split.continuation.unknown',
  none: 'calendar.split.continuation.none',
};

function halves(split: SeriesSplitStatus): string[] {
  return [
    ORIGINAL[split.original] ?? 'calendar.split.original.unknown',
    CONTINUATION[split.continuation] ?? 'calendar.split.continuation.unknown',
  ];
}
</script>

<template>
  <div v-if="splits.length > 0" class="series-splits">
    <AppBanner
      v-for="split in splits"
      :key="split.id"
      variant="card"
      :tone="split.progress === 'attention' ? 'warning' : 'info'"
      :title="$t(TITLES[split.progress], { name: split.title })"
    >
      <span v-for="key in halves(split)" :key="key" class="series-splits__half">{{ $t(key) }}</span>
      <span v-if="split.progress === 'attention'" class="series-splits__half">
        {{ $t('calendar.split.locked') }}
      </span>
      <template #actions>
        <AppButton v-if="split.progress === 'stopped'" size="sm" variant="soft" @click="$emit('dismiss', split.id)">
          {{ $t('calendar.split.dismiss') }}
        </AppButton>
        <AppButton v-else size="sm" variant="soft" @click="$emit('stop', split.id)">
          {{ $t(split.progress === 'attention' ? 'calendar.split.unlock' : 'calendar.split.stop') }}
        </AppButton>
      </template>
    </AppBanner>
  </div>
</template>

<style scoped>
.series-splits {
  display: flex;
  flex-direction: column;
  gap: var(--space-sm);
  flex-shrink: 0;
  max-height: 40%;
  overflow-y: auto;
}

.series-splits__half {
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
}
</style>
