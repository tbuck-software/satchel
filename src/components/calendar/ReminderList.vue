<script setup lang="ts">
import { computed } from 'vue';
import { useI18n } from 'vue-i18n';
import { Plus, X } from 'lucide';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import IconButton from '@/components/ui/IconButton.vue';
import {
  ALL_DAY_PRESETS,
  REMINDER_PRESETS,
  reminderRow,
  rowMinutes,
  unusedReminder,
  type ReminderRow,
} from '@/utils/reminders';
import { allDayReminderLabel, reminderLabel } from '@/utils/reminderLabel';

const props = defineProps<{
  modelValue: ReminderRow[];
  allDay: boolean;
  /** Reminders the event's calendar keeps. */
  limit: number;
  disabled?: boolean;
}>();

const emit = defineEmits<{ 'update:modelValue': [rows: ReminderRow[]] }>();

const { t } = useI18n();

const options = computed(() => [
  ...(props.allDay
    ? ALL_DAY_PRESETS.map((minutes) => ({ value: String(minutes), label: allDayReminderLabel(minutes) }))
    : REMINDER_PRESETS.map((minutes) => ({ value: String(minutes), label: reminderLabel(minutes) }))),
  { value: 'custom', label: t('calendar.reminders.custom') },
]);

function change(index: number, patch: Partial<ReminderRow>) {
  emit('update:modelValue', props.modelValue.map((row, at) => (at === index ? { ...row, ...patch } : row)));
}

function value(event: Event): string {
  return (event.target as HTMLInputElement | HTMLSelectElement).value;
}

function add() {
  const used = props.modelValue.map((row) => rowMinutes(row, props.allDay));
  emit('update:modelValue', [...props.modelValue, reminderRow(unusedReminder(used, props.allDay), props.allDay)]);
}

function remove(index: number) {
  emit('update:modelValue', props.modelValue.filter((_, at) => at !== index));
}
</script>

<template>
  <fieldset class="reminders">
    <legend>{{ $t('calendar.reminders.label') }}</legend>
    <p v-if="!modelValue.length" class="reminders__hint">{{ $t('calendar.reminders.none') }}</p>
    <div v-for="(row, index) in modelValue" :key="row.key" class="reminders__row" data-testid="reminder-row">
      <div class="reminders__fields">
        <select
          :value="row.choice"
          :disabled="disabled"
          :aria-label="$t('calendar.reminders.rowLabel', { n: index + 1 })"
          data-testid="reminder-choice"
          @change="change(index, { choice: value($event) })"
        >
          <option v-for="option in options" :key="option.value" :value="option.value">{{ option.label }}</option>
        </select>
        <div v-if="row.choice === 'custom' && allDay" class="reminders__custom">
          <input
            :value="row.days"
            :disabled="disabled"
            :aria-label="$t('calendar.reminders.daysBefore', 2)"
            type="number"
            min="0"
            max="28"
            inputmode="numeric"
            data-testid="reminder-days"
            @input="change(index, { days: value($event) })"
          />
          <span>{{ $t('calendar.reminders.daysBefore', Number(row.days)) }}</span>
          <input
            :value="row.time"
            :disabled="disabled"
            :aria-label="$t('calendar.reminders.time')"
            type="time"
            data-testid="reminder-time"
            @input="change(index, { time: value($event) })"
          />
        </div>
        <div v-else-if="row.choice === 'custom'" class="reminders__custom">
          <input
            :value="row.amount"
            :disabled="disabled"
            :aria-label="$t('calendar.reminders.customAmount')"
            type="number"
            min="0"
            inputmode="numeric"
            data-testid="reminder-amount"
            @input="change(index, { amount: value($event) })"
          />
          <select
            :value="row.unit"
            :disabled="disabled"
            :aria-label="$t('calendar.reminders.customUnit')"
            data-testid="reminder-unit"
            @change="change(index, { unit: value($event) as ReminderRow['unit'] })"
          >
            <option value="minutes">{{ $t('calendar.reminders.unitMinutes') }}</option>
            <option value="hours">{{ $t('calendar.reminders.unitHours') }}</option>
            <option value="days">{{ $t('calendar.reminders.unitDays') }}</option>
          </select>
        </div>
      </div>
      <IconButton size="sm" :title="$t('calendar.reminders.remove')" :disabled="disabled" @click="remove(index)">
        <AppIcon size="sm" :icon="X" />
      </IconButton>
    </div>
    <AppButton
      v-if="modelValue.length < limit"
      class="reminders__add"
      variant="ghost"
      size="sm"
      :disabled="disabled"
      data-testid="reminder-add"
      @click="add"
    >
      <AppIcon size="sm" :icon="Plus" />
      {{ $t('calendar.reminders.add') }}
    </AppButton>
    <p v-else class="reminders__hint">
      {{ limit === 1 ? $t('calendar.reminders.outlookLimit') : $t('calendar.reminders.limit', { max: limit }) }}
    </p>
  </fieldset>
</template>

<style scoped>
.reminders {
  display: grid;
  gap: var(--space-sm);
  min-width: 0;
  margin: 0;
  border: 0;
  padding: 0;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

.reminders legend {
  margin-bottom: var(--space-xs);
  padding: 0;
}

.reminders__row {
  display: flex;
  align-items: flex-start;
  gap: var(--space-sm);
}

.reminders__fields {
  display: grid;
  flex: 1 1 auto;
  gap: var(--space-xs);
  min-width: 0;
}

.reminders__custom {
  display: flex;
  align-items: center;
  gap: var(--space-sm);
}

.reminders__custom input[type='number'] {
  width: 5.5rem;
}

.reminders select,
.reminders input {
  min-width: 0;
  border: var(--border-default);
  border-radius: var(--radius-sm);
  background: var(--bg-raised);
  padding: var(--space-sm) var(--space-md);
  color: var(--text-primary);
  font-family: inherit;
  font-size: var(--font-size-sm);
}

.reminders select:focus-visible,
.reminders input:focus-visible {
  outline: var(--border-focus);
  outline-offset: var(--focus-outline-offset);
}

.reminders__add {
  justify-self: start;
}

.reminders__hint {
  margin: 0;
  color: var(--text-tertiary);
}
</style>
