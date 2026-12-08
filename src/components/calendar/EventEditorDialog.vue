<script setup lang="ts">
import AppIcon from '@/components/ui/AppIcon.vue';
import { X } from 'lucide';
import { useDismissable } from '@/composables/useDismissable';
import { useFocusTrap } from '@/composables/useFocusTrap';
import { computed, defineAsyncComponent, nextTick, onBeforeUnmount, ref, watch } from 'vue';
import {
  addDays,
  formatTime,
  parseCalendarBoundary,
  startOfDay,
  toDateInput,
  toDateTimeLocalInput,
  type CalendarEventDraft,
} from '@/utils/calendarGrid';
import AppButton from '@/components/ui/AppButton.vue';
import IconButton from '@/components/ui/IconButton.vue';
import ToggleSwitch from '@/components/ui/ToggleSwitch.vue';
import { useRecurrenceScope } from '@/composables/useRecurrenceScope';
import AppBanner from '@/components/ui/AppBanner.vue';
import { useI18n } from 'vue-i18n';
import { useUiStore } from '@/stores/ui';
import { useCalendarDefaultsStore } from '@/stores/calendarDefaults';
import type { RecurrenceInput } from '@/types/calendar';
import {
  REMINDER_PRESETS,
  isPresetReminder,
  joinReminder,
  splitReminder,
  type ReminderUnit,
} from '@/utils/reminders';
import { reminderLabel } from '@/utils/reminderLabel';

// Free/busy loads with the first timed event someone edits, not with the calendar.
const AvailabilityStrip = defineAsyncComponent(() => import('./AvailabilityStrip.vue'));

export interface EventEditorPayload {
  id: string | null;
  expectedUpdatedAt?: string | null;
  title: string;
  location: string | null;
  description: string | null;
  allDay: boolean;
  startsAt: string;
  endsAt: string;
  attendees: string[];
  sendInvites: boolean;
  /** Minutes before the start; null leaves the stored reminders alone. */
  reminders: number[] | null;
  /** Set for a new event that repeats. */
  recurrence: RecurrenceInput | null;
  /** IANA zone the editor's wall-clock times are in. */
  timeZone: string;
}

type RecurrenceFrequency = 'none' | 'daily' | 'weekly' | 'monthly' | 'yearly';
const WEEKDAYS = ['MO', 'TU', 'WE', 'TH', 'FR', 'SA', 'SU'] as const;

const props = defineProps<{
  draft: CalendarEventDraft | null;
  saving: boolean;
  /**
   * A new event goes to a connected Outlook calendar, where guests are kept
   * only with invitations on (Exchange mails everyone on the list).
   */
  guestsNeedInvites?: boolean;
  /** The account the event belongs to; it is asked about the attendees' free/busy. */
  accountId?: string | null;
  /** The event's Google account has not granted calendar write access yet. */
  writeAccessMissing?: boolean;
}>();

const emit = defineEmits<{
  close: [];
  save: [payload: EventEditorPayload];
  grantWrite: [];
}>();

const { t, locale } = useI18n();
const ui = useUiStore();
const calendarDefaults = useCalendarDefaultsStore();

const title = ref('');
const location = ref('');
const description = ref('');
const allDay = ref(false);
const startInput = ref('');
const endInput = ref('');
const attendees = ref('');
const sendInvites = ref(false);
const error = ref('');
const titleField = ref<HTMLInputElement | null>(null);
const dialogRef = ref<HTMLElement | null>(null);

// Reminder: one lead time. A stored list with more entries stays as it is
// until the user picks something here.
const reminderChoice = ref('none');
// Number inputs hand back numbers once edited, strings before.
const customAmount = ref<string | number>('30');
const customUnit = ref<ReminderUnit>('minutes');
const remindersTouched = ref(false);
const extraReminders = ref(false);

const recurrenceFrequency = ref<RecurrenceFrequency>('none');
const recurrenceInterval = ref<string | number>('1');
const recurrenceDays = ref<string[]>([]);
const recurrenceEnd = ref<'never' | 'until' | 'count'>('never');
const recurrenceUntil = ref('');
const recurrenceCount = ref<string | number>('10');

const weekdayLabels = computed(() => WEEKDAYS.map((code, index) => ({
  code,
  // 2026-01-05 is a Monday.
  label: new Date(2026, 0, 5 + index).toLocaleDateString(locale.value, { weekday: 'short' }),
})));

const reminderOptions = computed(() => [
  { value: 'none', label: t('calendar.reminders.none') },
  ...REMINDER_PRESETS.map((minutes) => ({ value: String(minutes), label: reminderLabel(minutes) })),
  { value: 'custom', label: t('calendar.reminders.custom') },
]);

/** The chosen lead time: null for none, undefined for an unusable custom value. */
const reminderMinutes = computed<number | null | undefined>(() => {
  if (reminderChoice.value === 'none') return null;
  if (reminderChoice.value === 'custom') {
    const amount = String(customAmount.value).trim();
    return amount === '' ? undefined : joinReminder(Number(amount), customUnit.value) ?? undefined;
  }
  return Number(reminderChoice.value);
});

function applyReminders(minutes: number[]) {
  const [first] = minutes;
  extraReminders.value = minutes.length > 1;
  remindersTouched.value = false;
  if (first === undefined) {
    reminderChoice.value = 'none';
  } else if (isPresetReminder(first)) {
    reminderChoice.value = String(first);
  } else {
    const { amount, unit } = splitReminder(first);
    reminderChoice.value = 'custom';
    customAmount.value = String(amount);
    customUnit.value = unit;
  }
}

function touchReminder() {
  remindersTouched.value = true;
  extraReminders.value = false;
}

const recurrenceIntervalUnit = computed(() => {
  const count = Number(recurrenceInterval.value) || 1;
  switch (recurrenceFrequency.value) {
    case 'weekly': return t('calendar.recurrence.unitWeek', { count }, count);
    case 'monthly': return t('calendar.recurrence.unitMonth', { count }, count);
    case 'yearly': return t('calendar.recurrence.unitYear', { count }, count);
    default: return t('calendar.recurrence.unitDay', { count }, count);
  }
});

const isEdit = computed(() => props.draft?.id != null);
const descriptionLocked = computed(() => isEdit.value && props.draft?.descriptionLocked === true);
const guestsDropped = computed(() =>
  !isEdit.value && props.guestsNeedInvites === true && !sendInvites.value && attendees.value.trim() !== '');

function attendeeAddresses(raw: string): string[] {
  return raw
    .split(/[,;\n]+/)
    .map((value) => value.trim())
    .filter(Boolean);
}

const attendeeList = computed(() => attendeeAddresses(attendees.value));

/** The timed slot the form describes, for the availability strip. */
const proposal = computed(() => {
  if (allDay.value) return null;
  const { start, end } = parseInputs(false);
  if (!start || !end || end.getTime() <= start.getTime()) return null;
  return { start, end };
});

/** A saved timed event being edited: its own slot is not a conflict with itself. */
const editingEvent = computed(() => {
  const draft = props.draft;
  return draft?.id && !draft.allDay ? { id: draft.id, start: draft.start, end: draft.end } : null;
});

function moveSlot(start: Date, end: Date) {
  startInput.value = toDateTimeLocalInput(start);
  endInput.value = toDateTimeLocalInput(end);
}

// The title field takes the focus itself, so the trap only keeps Tab off the
// calendar behind the dialog and returns the focus to the day that opened it.
const trap = useFocusTrap(dialogRef, {
  isOpen: () => props.draft !== null,
  moveFocusIn: () => false,
});

watch(
  () => props.draft,
  (draft) => {
    if (!draft) return;
    title.value = draft.title;
    location.value = draft.location;
    description.value = draft.description;
    allDay.value = draft.allDay;
    attendees.value = draft.attendees;
    sendInvites.value = draft.sendInvites;
    syncDateInputs(draft.start, draft.end, draft.allDay);
    // A new event starts with the default reminder; an edit shows what is stored.
    applyReminders(draft.id == null
      ? (calendarDefaults.defaultReminder === null ? [] : [calendarDefaults.defaultReminder])
      : draft.reminders ?? []);
    recurrenceFrequency.value = 'none';
    recurrenceInterval.value = '1';
    recurrenceDays.value = [];
    recurrenceEnd.value = 'never';
    recurrenceUntil.value = '';
    recurrenceCount.value = '10';
    error.value = '';
    void nextTick(() => titleField.value?.focus());
  },
  { immediate: true },
);

watch(allDay, (value) => {
  const { start, end } = parseInputs(!value);
  if (start && end) syncDateInputs(start, end, value);
}, { flush: 'sync' });

/**
 * The phone's reading of a start or end: "Tue, Oct 27 · 11:00". WebKit
 * draws its own date fields as "10/27/2026, 11:00:00 AM", seconds included,
 * whatever the step; the native field stays on top, invisible, so a tap
 * still opens the platform's picker.
 */
function whenLabel(value: string): string {
  if (!value) return '';
  const date = new Date(allDay.value ? `${value}T00:00` : value);
  if (!Number.isFinite(date.getTime())) return value;
  const day = date.toLocaleDateString(locale.value, { weekday: 'short', month: 'short', day: 'numeric' });
  return allDay.value ? day : `${day} · ${formatTime(date)}`;
}

function syncDateInputs(start: Date, end: Date, wholeDay: boolean) {
  if (wholeDay) {
    startInput.value = toDateInput(start);
    // The stored end is exclusive; the form shows the inclusive last day.
    const endDay = startOfDay(end);
    const lastDay = end.getTime() > start.getTime()
      ? (end.getTime() > endDay.getTime() ? endDay : addDays(endDay, -1))
      : start;
    endInput.value = toDateInput(lastDay.getTime() < start.getTime() ? start : lastDay);
  } else {
    startInput.value = toDateTimeLocalInput(start);
    endInput.value = toDateTimeLocalInput(
      end.getTime() > start.getTime() ? end : new Date(start.getTime() + 60 * 60_000),
    );
  }
}

function parseInputs(wholeDay: boolean): { start: Date | null; end: Date | null } {
  let start = parseCalendarBoundary(startInput.value, wholeDay);
  let end = parseCalendarBoundary(endInput.value, wholeDay);
  // datetime-local displays minutes. An untouched field must retain seconds
  // and the original offset choice during a repeated DST hour.
  const draft = props.draft;
  if (!wholeDay && draft?.id && !draft.allDay) {
    if (startInput.value === toDateTimeLocalInput(draft.start)) start = new Date(draft.start);
    if (endInput.value === toDateTimeLocalInput(draft.end)) end = new Date(draft.end);
  }
  if (!startInput.value || !Number.isFinite(start.getTime())) return { start: null, end: null };
  if (!endInput.value || !Number.isFinite(end.getTime())) return { start, end: null };
  if (wholeDay) {
    return { start, end: addDays(end, 1) };
  }
  return { start, end };
}

function submit() {
  if (props.saving) return;
  if (!title.value.trim()) {
    error.value = t('calendar.editor.errors.titleRequired');
    return;
  }
  const { start, end } = parseInputs(allDay.value);
  if (!start || !end) {
    error.value = t('calendar.editor.errors.invalidDates');
    return;
  }
  if (end.getTime() <= start.getTime()) {
    error.value = t('calendar.editor.errors.endBeforeStart');
    return;
  }
  const minutes = reminderMinutes.value;
  if (minutes === undefined) {
    error.value = t('calendar.reminders.invalid');
    return;
  }
  const recurrence = buildRecurrence(start);
  if (recurrence === undefined) return;
  const attendeeList = attendeeAddresses(attendees.value);
  emit('save', {
    id: props.draft?.id ?? null,
    expectedUpdatedAt: props.draft?.expectedUpdatedAt ?? null,
    title: title.value.trim(),
    location: (location.value === props.draft?.location ? location.value : location.value.trim()) || null,
    // A locked description goes back exactly as it came, so nothing changes.
    description: descriptionLocked.value
      ? props.draft?.description || null
      : (description.value === props.draft?.description ? description.value : description.value.trim()) || null,
    allDay: allDay.value,
    startsAt: allDay.value ? toDateInput(start) : start.toISOString(),
    endsAt: allDay.value ? toDateInput(end) : end.toISOString(),
    attendees: attendeeList,
    sendInvites: sendInvites.value && attendeeList.length > 0,
    reminders: isEdit.value && !remindersTouched.value ? null : minutes === null ? [] : [minutes],
    recurrence,
    timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
  });
}

/** The rule for a new event; null for none, undefined (with `error` set) when invalid. */
function buildRecurrence(start: Date): RecurrenceInput | null | undefined {
  if (isEdit.value || recurrenceFrequency.value === 'none') return null;
  const interval = Number(recurrenceInterval.value);
  if (!Number.isInteger(interval) || interval < 1 || interval > 99) {
    error.value = t('calendar.recurrence.invalidInterval');
    return undefined;
  }
  let until: string | null = null;
  let count: number | null = null;
  if (recurrenceEnd.value === 'until') {
    const last = parseCalendarBoundary(recurrenceUntil.value, true);
    if (!recurrenceUntil.value || !Number.isFinite(last.getTime()) || addDays(last, 1).getTime() <= start.getTime()) {
      error.value = t('calendar.recurrence.invalidUntil');
      return undefined;
    }
    until = recurrenceUntil.value;
  } else if (recurrenceEnd.value === 'count') {
    count = Number(recurrenceCount.value);
    if (!Number.isInteger(count) || count < 1 || count > 999) {
      error.value = t('calendar.recurrence.invalidCount');
      return undefined;
    }
  }
  return {
    frequency: recurrenceFrequency.value,
    interval,
    weekdays: recurrenceFrequency.value === 'weekly' ? [...recurrenceDays.value] : [],
    until,
    count,
  };
}

const scopeQuestion = useRecurrenceScope();

function onKeydown(event: KeyboardEvent) {
  // The scope question on top of the editor owns Escape and Enter.
  if (!props.draft || scopeQuestion.state.pending) return;
  if (event.key === 'Escape') {
    event.preventDefault();
    emit('close');
  } else if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
    event.preventDefault();
    submit();
  }
}

if (typeof window !== 'undefined') window.addEventListener('keydown', onKeydown);
onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown));

// Back closes this before whatever it was opened from.
useDismissable(() => props.draft !== null, () => emit('close'));
</script>

<template>
  <Teleport to="body">
    <Transition name="event-editor">
      <div
        v-if="draft"
        class="event-editor-backdrop"
        role="presentation"
        @pointerdown.self="emit('close')"
      >
        <section
          ref="dialogRef"
          class="event-editor"
          role="dialog"
          aria-modal="true"
          aria-labelledby="event-editor-title"
          @keydown.tab="trap.onTab"
        >
          <header class="event-editor__header">
            <!-- On a phone the sheet is a screen: Cancel and the action sit in
                 its navigation bar, as in iOS Calendar, clear of the keyboard. -->
            <AppButton class="event-editor__bar-action" variant="ghost" size="sm" @click="emit('close')">{{ $t('common.cancel') }}</AppButton>
            <h2 id="event-editor-title">{{ isEdit ? $t('calendar.editor.editTitle') : $t('calendar.editor.newTitle') }}</h2>
            <IconButton class="event-editor__close" size="sm" :title="$t('common.close')" @click="emit('close')"><AppIcon size="sm" :icon="X" /></IconButton>
            <AppButton class="event-editor__bar-action" variant="primary" size="sm" :disabled="saving" @click="submit">
              {{ saving ? $t('common.saving') : isEdit ? $t('common.save') : $t('calendar.editor.add') }}
            </AppButton>
          </header>

          <div class="event-editor__form">
            <AppBanner
              v-if="writeAccessMissing"
              tone="info"
              variant="card"
              :title="$t('calendar.writeAccess.title')"
              :detail="$t('calendar.writeAccess.detail')"
            >
              <template #actions>
                <AppButton variant="soft" size="sm" :disabled="saving" @click="emit('grantWrite')">
                  {{ $t('calendar.writeAccess.grant') }}
                </AppButton>
              </template>
            </AppBanner>

            <label class="field">
              <span>{{ $t('calendar.event.title') }}</span>
              <input :disabled="saving" ref="titleField" v-model="title" :placeholder="$t('calendar.editor.titlePlaceholder')" />
            </label>

            <ToggleSwitch :disabled="saving" v-model="allDay">{{ $t('calendar.event.allDay') }}</ToggleSwitch>

            <div class="field-row">
              <label class="field">
                <span>{{ $t('calendar.event.start') }}</span>
                <span v-if="ui.isMobile" class="when">
                  <span class="when__value" aria-hidden="true">{{ whenLabel(startInput) }}</span>
                  <input :disabled="saving" v-model="startInput" class="when__native" :key="allDay ? 'date' : 'datetime-local'" :type="allDay ? 'date' : 'datetime-local'" :step="allDay ? undefined : 60" />
                </span>
                <input :disabled="saving" v-else v-model="startInput" :key="allDay ? 'date' : 'datetime-local'" :type="allDay ? 'date' : 'datetime-local'" :step="allDay ? undefined : 60" />
              </label>
              <label class="field">
                <span>{{ $t('calendar.event.end') }}</span>
                <span v-if="ui.isMobile" class="when">
                  <span class="when__value" aria-hidden="true">{{ whenLabel(endInput) }}</span>
                  <input :disabled="saving" v-model="endInput" class="when__native" :key="allDay ? 'date' : 'datetime-local'" :type="allDay ? 'date' : 'datetime-local'" :step="allDay ? undefined : 60" />
                </span>
                <input :disabled="saving" v-else v-model="endInput" :key="allDay ? 'date' : 'datetime-local'" :type="allDay ? 'date' : 'datetime-local'" :step="allDay ? undefined : 60" />
              </label>
            </div>

            <div v-if="!isEdit" class="field recurrence">
              <label class="field">
                <span>{{ $t('calendar.recurrence.label') }}</span>
                <select v-model="recurrenceFrequency" :disabled="saving" data-testid="recurrence-frequency">
                  <option value="none">{{ $t('calendar.recurrence.none') }}</option>
                  <option value="daily">{{ $t('calendar.recurrence.daily') }}</option>
                  <option value="weekly">{{ $t('calendar.recurrence.weekly') }}</option>
                  <option value="monthly">{{ $t('calendar.recurrence.monthly') }}</option>
                  <option value="yearly">{{ $t('calendar.recurrence.yearly') }}</option>
                </select>
              </label>
              <template v-if="recurrenceFrequency !== 'none'">
                <div class="inline-row">
                  <label class="field field--narrow">
                    <span>{{ $t('calendar.recurrence.every') }}</span>
                    <input v-model="recurrenceInterval" :disabled="saving" type="number" min="1" max="99" inputmode="numeric" />
                  </label>
                  <span class="inline-row__unit">{{ recurrenceIntervalUnit }}</span>
                </div>
                <div v-if="recurrenceFrequency === 'weekly'" class="weekdays" role="group" :aria-label="$t('calendar.recurrence.weekdays')">
                  <label v-for="day in weekdayLabels" :key="day.code" class="weekday">
                    <input v-model="recurrenceDays" type="checkbox" :value="day.code" :disabled="saving" />
                    <span>{{ day.label }}</span>
                  </label>
                </div>
                <div class="inline-row">
                  <label class="field">
                    <span>{{ $t('calendar.recurrence.ends') }}</span>
                    <select v-model="recurrenceEnd" :disabled="saving">
                      <option value="never">{{ $t('calendar.recurrence.endNever') }}</option>
                      <option value="until">{{ $t('calendar.recurrence.endUntil') }}</option>
                      <option value="count">{{ $t('calendar.recurrence.endCount') }}</option>
                    </select>
                  </label>
                  <label v-if="recurrenceEnd === 'until'" class="field">
                    <span>{{ $t('calendar.recurrence.untilDate') }}</span>
                    <input v-model="recurrenceUntil" :disabled="saving" type="date" />
                  </label>
                  <label v-else-if="recurrenceEnd === 'count'" class="field field--narrow">
                    <span>{{ $t('calendar.recurrence.count') }}</span>
                    <input v-model="recurrenceCount" :disabled="saving" type="number" min="1" max="999" inputmode="numeric" />
                  </label>
                </div>
              </template>
            </div>

            <div class="field reminder">
              <label class="field">
                <span>{{ $t('calendar.reminders.label') }}</span>
                <select v-model="reminderChoice" :disabled="saving" data-testid="reminder-choice" @change="touchReminder">
                  <option v-for="option in reminderOptions" :key="option.value" :value="option.value">{{ option.label }}</option>
                </select>
              </label>
              <div v-if="reminderChoice === 'custom'" class="inline-row">
                <label class="field field--narrow">
                  <span>{{ $t('calendar.reminders.customAmount') }}</span>
                  <input v-model="customAmount" :disabled="saving" type="number" min="0" inputmode="numeric" @input="touchReminder" />
                </label>
                <label class="field">
                  <span>{{ $t('calendar.reminders.customUnit') }}</span>
                  <select v-model="customUnit" :disabled="saving" @change="touchReminder">
                    <option value="minutes">{{ $t('calendar.reminders.unitMinutes') }}</option>
                    <option value="hours">{{ $t('calendar.reminders.unitHours') }}</option>
                    <option value="days">{{ $t('calendar.reminders.unitDays') }}</option>
                  </select>
                </label>
              </div>
              <p v-if="isEdit && extraReminders" class="event-editor__hint">{{ $t('calendar.reminders.several') }}</p>
            </div>

            <label class="field">
              <span>{{ $t('calendar.event.location') }}</span>
              <input :disabled="saving" v-model="location" :placeholder="$t('calendar.editor.locationPlaceholder')" />
            </label>

            <label class="field">
              <span>{{ $t('common.description') }}</span>
              <textarea :disabled="saving || descriptionLocked" v-model="description" rows="3" :placeholder="$t('calendar.editor.descriptionPlaceholder')"></textarea>
            </label>
            <p v-if="descriptionLocked" class="event-editor__hint">{{ $t('calendar.editor.descriptionLocked') }}</p>

            <label class="field">
              <span>{{ $t('calendar.event.attendees') }}</span>
              <input :disabled="saving" v-model="attendees" :placeholder="$t('calendar.editor.attendeesPlaceholder')" />
            </label>

            <AvailabilityStrip
              v-if="proposal"
              :account-id="accountId ?? null"
              :attendees="attendeeList"
              :start="proposal.start"
              :end="proposal.end"
              :editing="editingEvent"
              :disabled="saving"
              @move="moveSlot"
            />

            <ToggleSwitch :disabled="saving" v-model="sendInvites">{{ $t('calendar.editor.sendInvites') }}</ToggleSwitch>
            <p v-if="guestsDropped" class="event-editor__hint" role="status">{{ $t('calendar.editor.guestsNeedInvites') }}</p>
            <p class="event-editor__hint">{{ $t('calendar.editor.serverNotifications') }}</p>
            <p v-if="isEdit && draft.occurrence" class="event-editor__hint">{{ $t('calendar.editor.occurrenceScope') }}</p>
            <p v-if="isEdit && draft.notifiesAttendees" class="event-editor__hint">{{ $t('calendar.editor.attendeesNotified') }}</p>

            <p v-if="error" class="event-editor__error" role="alert">{{ error }}</p>
          </div>

          <footer class="event-editor__actions">
            <AppButton variant="ghost" @click="emit('close')">{{ $t('common.cancel') }}</AppButton>
            <AppButton variant="primary" :disabled="saving" @click="submit">
              {{ saving ? $t('common.saving') : isEdit ? $t('common.save') : $t('calendar.editor.submit') }}
            </AppButton>
          </footer>
        </section>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
.event-editor-backdrop {
  position: fixed;
  inset: 0;
  z-index: 1000;
  display: grid;
  place-items: center;
  padding: 24px;
  background: var(--bg-backdrop);
}

.event-editor {
  display: flex;
  flex-direction: column;
  width: min(460px, 100%);
  max-height: calc(100vh - 48px);
  border: var(--border-default);
  border-radius: var(--radius-lg);
  background: var(--bg-surface);
  padding: 18px 20px;
  box-shadow: var(--shadow-lg);
}

.event-editor__header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 14px;
}

.event-editor__bar-action {
  display: none;
}

.event-editor__header h2 {
  margin: 0;
  color: var(--text-primary);
  font-size: var(--font-size-xl);
  letter-spacing: -0.02em;
}

.event-editor__form {
  display: grid;
  gap: 12px;
  min-height: 0;
  overflow-y: auto;
  /* A scroller clips sideways too: room for the fields' focus ring, taken
     back from the margin so the fields keep their place. */
  padding-inline: var(--space-xs);
  margin-inline: calc(-1 * var(--space-xs));
}

.field {
  display: grid;
  gap: 4px;
  min-width: 0;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

.field-row {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 10px;
}

.field input,
.field select,
.field textarea {
  min-width: 0;
  border: var(--border-default);
  border-radius: var(--radius-sm);
  background: var(--bg-raised);
  padding: 8px 10px;
  color: var(--text-primary);
  font-family: inherit;
  font-size: var(--font-size-sm);
}

.field input:focus-visible,
.field select:focus-visible,
.field textarea:focus-visible {
  outline: var(--border-focus);
  outline-offset: var(--focus-outline-offset);
}

.field textarea {
  resize: vertical;
}

.recurrence,
.reminder {
  gap: var(--space-sm);
}

.inline-row {
  display: flex;
  align-items: flex-end;
  gap: var(--space-sm);
}

.inline-row .field {
  flex: 1 1 0;
}

.inline-row .field--narrow {
  flex: 0 0 5.5rem;
}

.inline-row__unit {
  padding-bottom: var(--space-sm);
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

.weekdays {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-xs);
}

.weekday {
  position: relative;
  display: inline-flex;
}

.weekday input {
  position: absolute;
  opacity: 0;
  inset: 0;
}

.weekday span {
  border: var(--border-default);
  border-radius: var(--radius-full);
  padding: var(--space-2xs) var(--space-sm);
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}

.weekday input:checked + span {
  background: var(--bg-selected);
  color: var(--text-primary);
}

.weekday input:focus-visible + span {
  outline: var(--border-focus);
  outline-offset: var(--focus-outline-offset);
}

.when {
  position: relative;
  display: flex;
  align-items: center;
  min-height: var(--input-height, 36px);
  border: var(--border-default);
  border-radius: var(--radius-sm);
  background: var(--bg-raised);
  padding: 8px 10px;
  color: var(--text-primary);
  font-size: var(--font-size-sm);
}

.when:focus-within {
  outline: var(--border-focus);
  outline-offset: var(--focus-outline-offset);
}

.field .when__native {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  opacity: 0;
}

.event-editor__hint {
  margin: 0;
  font-size: var(--font-size-sm);
  color: var(--text-tertiary);
}

.event-editor__error {
  margin: 0;
  color: var(--accent-red);
  font-size: var(--font-size-sm);
}

.event-editor__actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 16px;
}

.event-editor-enter-active,
.event-editor-leave-active {
  transition: opacity var(--duration-normal) var(--ease-out);
}
.event-editor-enter-active .event-editor,
.event-editor-leave-active .event-editor {
  transition: transform var(--duration-normal) var(--ease-out),
    opacity var(--duration-normal) var(--ease-out);
}
.event-editor-enter-from,
.event-editor-leave-to {
  opacity: 0;
}
.event-editor-enter-from .event-editor,
.event-editor-leave-to .event-editor {
  opacity: 0;
  transform: translateY(8px) scale(0.985);
}

@media (prefers-reduced-motion: reduce) {
  .event-editor-enter-active,
  .event-editor-leave-active,
  .event-editor-enter-active .event-editor,
  .event-editor-leave-active .event-editor {
    transition: none;
  }
}

/* A dialog needs room around it; a phone screen has none to give. Below the
   breakpoint that splits list from detail, it is the screen instead. */
@media (max-width: 1020px) {
  /* Flex, not a centring grid: a grid row sizes to its content, so the
     sheet grew past the keyboard instead of shrinking above it. */
  .event-editor-backdrop {
    display: flex;
    align-items: stretch;
    padding: 0;
  }

  .event-editor__form {
    flex: 1 1 auto;
  }

  .event-editor__header {
    display: grid;
    grid-template-columns: 1fr auto 1fr;
    margin: -8px -8px 14px;
  }

  .event-editor__header h2 {
    font-size: var(--font-size-lg);
    text-align: center;
  }

  .event-editor__header .event-editor__bar-action {
    display: inline-flex;
    justify-self: start;
    min-height: 40px;
  }

  .event-editor__header .event-editor__bar-action:last-child {
    justify-self: end;
  }

  .event-editor__close,
  .event-editor__actions {
    display: none;
  }

  /* Side by side, a phone cut both dates off before the time. */
  .field-row {
    grid-template-columns: minmax(0, 1fr);
  }

  .event-editor {
    width: 100%;
    max-width: none;
    height: 100%;
    max-height: none;
    padding:
      calc(20px + var(--satchel-safe-area-top))
      calc(20px + var(--satchel-safe-area-right))
      calc(20px + var(--satchel-safe-area-bottom))
      calc(20px + var(--satchel-safe-area-left));
    border-radius: 0;
    box-shadow: none;
  }
}
</style>
