<script setup lang="ts">
/** Series changes that are not finished, with what was last read of both halves. */
import { useI18n } from 'vue-i18n';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';
import type { SeriesSplitStatus } from '@/composables/useCalendarSplitNotices';

defineProps<{ splits: SeriesSplitStatus[]; dismissedCount: number; showDismissed: boolean }>();
defineEmits<{ stop: [id: string]; dismiss: [id: string]; toggleDismissed: [] }>();

const { t, locale } = useI18n();

const TITLES = {
  pending: 'calendar.split.pending',
  attention: 'calendar.split.attention',
  stopped: 'calendar.split.stopped',
  dismissed: 'calendar.split.dismissed',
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
};

function format(iso: string | null, options: Intl.DateTimeFormatOptions): string {
  const at = iso ? new Date(iso) : null;
  return at && !Number.isNaN(at.getTime()) ? new Intl.DateTimeFormat(locale.value, options).format(at) : '';
}

function date(split: SeriesSplitStatus): string {
  return format(split.split_at, { dateStyle: 'medium' });
}

function verified(iso: string | null): string {
  const time = format(iso, { dateStyle: 'short', timeStyle: 'short' });
  return time ? t('calendar.split.verified', { time }) : t('calendar.split.notVerified');
}

/** Both halves, each by calendar and split date, with when it was last read. */
function halves(split: SeriesSplitStatus): string[] {
  const calendar = split.calendar;
  const old = t('calendar.split.oldHalf', {
    calendar,
    date: date(split),
    state: t(ORIGINAL[split.original] ?? 'calendar.split.original.unknown'),
  });
  const next =
    split.continuation === 'none'
      ? t('calendar.split.noNewHalf')
      : t('calendar.split.newHalf', {
          calendar,
          date: date(split),
          state: t(CONTINUATION[split.continuation] ?? 'calendar.split.continuation.unknown'),
        });
  return [
    `${old} ${verified(split.original_seen_at)}`,
    split.continuation === 'none' ? next : `${next} ${verified(split.continuation_seen_at)}`,
  ];
}

function tone(split: SeriesSplitStatus): 'warning' | 'info' {
  return split.progress === 'attention' ? 'warning' : 'info';
}
</script>

<template>
  <div v-if="splits.length > 0 || dismissedCount > 0" class="series-splits">
    <AppBanner
      v-for="split in splits"
      :key="split.id"
      variant="card"
      :tone="tone(split)"
      :title="$t(TITLES[split.progress], { name: split.title })"
    >
      <span v-for="line in halves(split)" :key="line" class="series-splits__half">{{ line }}</span>
      <span v-if="split.progress === 'attention'" class="series-splits__half">
        {{ $t('calendar.split.locked') }}
      </span>
      <template v-if="split.progress !== 'dismissed'" #actions>
        <AppButton v-if="split.progress === 'stopped'" size="sm" variant="soft" @click="$emit('dismiss', split.id)">
          {{ $t('calendar.split.dismiss') }}
        </AppButton>
        <AppButton v-else size="sm" variant="soft" @click="$emit('stop', split.id)">
          {{ $t(split.progress === 'attention' ? 'calendar.split.unlock' : 'calendar.split.stop') }}
        </AppButton>
      </template>
    </AppBanner>
    <AppButton v-if="dismissedCount > 0" size="sm" variant="link" @click="$emit('toggleDismissed')">
      {{
        showDismissed
          ? $t('calendar.split.hideDismissed')
          : $t('calendar.split.showDismissed', { count: dismissedCount })
      }}
    </AppButton>
  </div>
</template>

<style scoped>
.series-splits {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: var(--space-sm);
  flex-shrink: 0;
  max-height: 40%;
  overflow-y: auto;
}

.series-splits > :deep(.banner) {
  align-self: stretch;
}

.series-splits__half {
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
}
</style>
