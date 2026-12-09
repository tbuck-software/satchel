<script setup lang="ts">
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import type { ComposerStatus } from '@/composables/useComposerDraftPersistence';
import { X } from 'lucide';

/** What the composer says above its tools: connectivity, the last outcome, schedules. */
defineProps<{
  offline: boolean;
  status: ComposerStatus | null;
  scheduledFor: string | null;
  followUpAt: string | null;
  format: (value: string | null) => string;
}>();

const emit = defineEmits<{ clearSchedule: []; clearFollowUp: [] }>();
</script>

<template>
  <p v-if="offline && !status" class="status status--warning" role="status">{{ $t('compose.status.offline') }}</p>
  <div v-if="status" class="status-block">
    <p
      class="status"
      :class="`status--${status.tone}`"
      :role="status.tone === 'error' ? 'alert' : 'status'"
    >{{ status.text }}</p>
    <details v-if="status.raw" class="status-details">
      <summary>{{ $t('compose.status.technical') }}</summary>
      <pre>{{ status.raw }}</pre>
    </details>
  </div>
  <p v-if="scheduledFor" class="schedule-info">
    {{ $t('compose.schedule.scheduled', { time: format(scheduledFor) }) }}
    <AppButton size="sm" variant="ghost" @click="emit('clearSchedule')"><template #icon><AppIcon :icon="X" /></template>{{ $t('compose.schedule.remove') }}</AppButton>
    <br>
    {{ $t('compose.schedule.keepRunning') }}
  </p>
  <p v-if="followUpAt" class="schedule-info">
    {{ $t('compose.schedule.followUp', { time: format(followUpAt) }) }}
    <AppButton size="sm" variant="ghost" @click="emit('clearFollowUp')"><template #icon><AppIcon :icon="X" /></template>{{ $t('compose.schedule.remove') }}</AppButton>
  </p>
</template>

<style scoped>
.status-block {
  display: flex;
  min-width: 0;
  flex-direction: column;
  gap: var(--space-2xs);
}

.status {
  margin: 0;
  font-size: var(--font-size-sm);
  color: var(--text-secondary);
}

/* Info and success keep the neutral line — a closing window is the success
   signal. Only the two outcomes the user has to act on carry a colour, and
   they use the soft accents: saturated body text vibrates on a grey pane. */
.status--warning {
  color: var(--accent-amber-soft);
}

.status--error {
  color: var(--accent-red-soft);
  font-weight: var(--weight-semibold);
}

.status-details {
  font-size: var(--font-size-xs);
  color: var(--text-tertiary);
}

.status-details summary {
  cursor: pointer;
}

.status-details pre {
  margin: var(--space-2xs) 0 0;
  padding: var(--space-sm);
  border-radius: var(--radius-sm);
  background: var(--bg-raised);
  font-family: var(--font-mono);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.schedule-info {
  margin: 0;
  font-size: var(--font-size-sm);
  color: var(--text-accent);
}

.compose .status,
.compose .schedule-info { font-size: var(--font-size-xs); }
</style>
