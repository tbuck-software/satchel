<script setup lang="ts">
/**
 * The snooze / follow-up date picker at the pointer. Same presets and parser
 * as the palette's date step; the typed time can be offered again for a while
 * (`useReminderPickerStore`), so a run of mails gets the same one.
 */
import { computed, nextTick, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { CalendarClock, Clock, RotateCcwClock, Settings2 } from 'lucide';
import AppIcon from '@/components/ui/AppIcon.vue';
import ContextMenu from '@/components/ui/ContextMenu.vue';
import IconButton from '@/components/ui/IconButton.vue';
import MenuItem from '@/components/ui/MenuItem.vue';
import { useReminderApply } from '@/composables/useReminderApply';
import { currentLocale } from '@/i18n/runtime';
import { useReminderPickerStore } from '@/stores/reminderPicker';
import { useUiStore } from '@/stores/ui';
import { localeFormatter } from '@/utils/listTime';
import type { AnchorBox } from '@/utils/popoverPlacement';
import { parseReminderDate, presetSuggestions } from '@/utils/reminderDate';

const WIDTH = 272;
const DAY = 86_400_000;

interface Row {
  id: string;
  kind: 'remembered' | 'typed' | 'preset';
  label: string;
  /** Parser input, kept for "remember the custom time". */
  when: string;
  date: Date;
}

defineProps<{ open: boolean }>();

const { t } = useI18n();
const ui = useUiStore();
const prefs = useReminderPickerStore();
const applyReminder = useReminderApply();

const inputRef = ref<HTMLInputElement | null>(null);
const text = ref('');
const dateOpen = ref(false);
const activeIndex = ref(0);
/** Presets resolve against this; reset on open and when a lapsed row is picked. */
const clock = ref(new Date());
const anchor = ref<AnchorBox | null>(null);

const request = computed(() => ui.reminderPicker);

const title = computed(() => {
  const target = request.value;
  if (!target) return '';
  if (target.choice) return target.choice.title;
  const count = target.threadIds.length;
  if (target.mode === 'followUp') {
    return count > 1 ? t('nav.omni.groups.followUpForMany', { count }) : t('nav.omni.groups.followUp');
  }
  return count > 1 ? t('nav.omni.groups.reminderForMany', { count }) : t('nav.omni.groups.reminder');
});

const rows = computed<Row[]>(() => {
  const now = clock.value;
  const typed = text.value.trim();
  if (typed) {
    const date = parseReminderDate(typed, now);
    return date ? [{ id: 'typed', kind: 'typed', label: typed, when: typed, date }] : [];
  }
  const list: Row[] = [];
  const remembered = prefs.rememberedCustom(now.getTime());
  const rememberedDate = remembered ? parseReminderDate(remembered, now) : null;
  if (remembered && rememberedDate) {
    list.push({
      id: 'remembered',
      kind: 'remembered',
      label: t('nav.reminderPicker.again', { when: remembered }),
      when: remembered,
      date: rememberedDate,
    });
  }
  for (const preset of presetSuggestions(prefs.presets(), now)) {
    list.push({ id: preset.id, kind: 'preset', label: preset.label, when: '', date: preset.date });
  }
  return list;
});

watch(rows, (next) => {
  if (activeIndex.value >= next.length) activeIndex.value = 0;
});
watch(text, () => {
  activeIndex.value = 0;
});

watch(
  request,
  async (next, previous) => {
    if (!next || next === previous) return;
    text.value = '';
    dateOpen.value = false;
    activeIndex.value = 0;
    clock.value = new Date();
    anchor.value = next.anchor ?? keyboardAnchor();
    await nextTick();
    await nextTick();
    inputRef.value?.focus({ preventScroll: true });
  },
  { immediate: true },
);

/** No pointer to open at: under the row the keyboard is on, else high and centred. */
function keyboardAnchor(): AnchorBox {
  const row = document.querySelector<HTMLElement>('.thread-row--keyboard-focused')
    ?? document.querySelector<HTMLElement>('.thread-row[aria-current="true"]');
  const rect = row?.getBoundingClientRect();
  if (rect && rect.height > 0 && rect.bottom > 0 && rect.top < window.innerHeight) {
    const x = rect.left + Math.min(56, rect.width / 3);
    return { left: x, right: x, top: rect.bottom, bottom: rect.bottom };
  }
  const x = Math.max(8, (window.innerWidth - WIDTH) / 2);
  const y = Math.round(window.innerHeight * 0.2);
  return { left: x, right: x, top: y, bottom: y };
}

function startOfDay(date: Date): number {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
}

function shortWhen(date: Date): string {
  const days = Math.round((startOfDay(date) - startOfDay(clock.value)) / DAY);
  if (days === 0) return localeFormatter('reminderPickerTime', { hour: '2-digit', minute: '2-digit' }).format(date);
  if (days < 7) {
    return localeFormatter('reminderPickerWeekday', { weekday: 'short', hour: '2-digit', minute: '2-digit' }).format(date);
  }
  return localeFormatter('reminderPickerDate', { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' })
    .format(date);
}

function close() {
  ui.closeReminderPicker();
}

function apply(row: Row | undefined) {
  const target = request.value;
  if (!row || !target) return;
  // A preset can lapse while the menu sits open ("this afternoon" at 14:00).
  if (row.date.getTime() <= Date.now()) {
    clock.value = new Date();
    activeIndex.value = 0;
    return;
  }
  if (row.kind !== 'preset') prefs.recordCustom(row.when);
  close();
  applyReminder(target, row.date);
}

function move(offset: number) {
  const count = rows.value.length;
  if (count === 0) return;
  activeIndex.value = (activeIndex.value + offset + count) % count;
}

/** Focus stays in the field: arrows move the highlight, Enter applies it. */
function onFieldKeydown(event: KeyboardEvent) {
  switch (event.key) {
    case 'ArrowDown':
    case 'ArrowUp':
      event.preventDefault();
      event.stopPropagation();
      move(event.key === 'ArrowDown' ? 1 : -1);
      break;
    case 'Enter':
      event.preventDefault();
      event.stopPropagation();
      apply(rows.value[activeIndex.value]);
      break;
    default:
      break;
  }
}

function pad(value: number): string {
  return String(value).padStart(2, '0');
}

const minDate = computed(() => {
  const now = clock.value;
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}T${pad(now.getHours())}:${pad(now.getMinutes())}`;
});

/** The native picker writes into the text field, in a form the parser reads. */
function onDateInput(event: Event) {
  const value = (event.target as HTMLInputElement).value;
  const match = value.match(/^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})/);
  if (!match) return;
  const [, year, month, day, hour, minute] = match;
  text.value = currentLocale() === 'de'
    ? `${day}.${month}.${year} ${hour}:${minute}`
    : `${year}-${month}-${day} ${hour}:${minute}`;
}

async function toggleDate() {
  dateOpen.value = !dateOpen.value;
  await nextTick();
  if (!dateOpen.value) inputRef.value?.focus();
}

function openSettings() {
  close();
  ui.openSettings('general');
}

const rowId = (index: number) => `reminder-picker-row-${index}`;
</script>

<template>
  <ContextMenu
    :open="open && request !== null"
    :anchor="anchor"
    :label="title"
    :width="WIDTH"
    :focus-first="false"
    :animated="false"
    @close="close"
  >
    <div class="reminder-picker__head">
      <span class="reminder-picker__title">{{ title }}</span>
      <IconButton size="sm" :title="t('nav.reminderPicker.editPresets')" @click="openSettings">
        <AppIcon :icon="Settings2" />
      </IconButton>
    </div>
    <div class="reminder-picker__field">
      <input
        ref="inputRef"
        v-model="text"
        class="reminder-picker__input"
        type="text"
        role="combobox"
        aria-autocomplete="list"
        aria-controls="reminder-picker-rows"
        :aria-expanded="rows.length > 0"
        :aria-activedescendant="rows.length > 0 ? rowId(activeIndex) : undefined"
        :aria-label="title"
        :placeholder="t('nav.reminderPicker.placeholder')"
        autocomplete="off"
        spellcheck="false"
        @keydown="onFieldKeydown"
      >
      <IconButton size="sm" :active="dateOpen" :title="t('nav.reminderPicker.pickDate')" @click="toggleDate">
        <AppIcon :icon="CalendarClock" />
      </IconButton>
    </div>
    <input
      v-if="dateOpen"
      class="reminder-picker__date"
      type="datetime-local"
      :min="minDate"
      :aria-label="t('nav.reminderPicker.dateInput')"
      @input="onDateInput"
      @keydown="onFieldKeydown"
    >
    <div id="reminder-picker-rows" class="menu-group reminder-picker__rows" role="group">
      <MenuItem
        v-for="(row, index) in rows"
        :id="rowId(index)"
        :key="row.id"
        :class="{ 'reminder-picker__row--active': index === activeIndex }"
        :label="row.label"
        @select="apply(row)"
        @mouseenter="activeIndex = index"
      >
        <template #icon>
          <AppIcon :icon="row.kind === 'remembered' ? RotateCcwClock : Clock" />
        </template>
        <template #trailing>
          <span class="reminder-picker__when">{{ shortWhen(row.date) }}</span>
        </template>
      </MenuItem>
    </div>
    <p v-if="text.trim() && rows.length === 0" class="reminder-picker__hint" role="status">
      {{ t('nav.omni.noReminderDate') }}
    </p>
  </ContextMenu>
</template>

<style scoped>
.reminder-picker__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-sm);
  padding: 0 0 0 var(--space-2-5);
}

.reminder-picker__title {
  overflow: hidden;
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
  font-weight: var(--weight-semibold);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.reminder-picker__field {
  display: flex;
  align-items: center;
  gap: var(--space-xs);
  /* Room for the focus ring: the highlighted row below would paint over it. */
  margin-block: var(--space-2xs) var(--space-xs);
}

.reminder-picker__date {
  margin-bottom: var(--space-xs);
}

.reminder-picker__input,
.reminder-picker__date {
  flex: 1;
  min-width: 0;
  height: 30px;
  padding: 0 var(--space-2-5);
  border: var(--border-default);
  border-radius: var(--radius-sm);
  background: var(--bg-inset);
  color: var(--text-primary);
  font: inherit;
  font-size: var(--font-size-sm);
  color-scheme: inherit;
}

.reminder-picker__input::placeholder {
  color: var(--text-tertiary);
}

.reminder-picker__rows:empty {
  display: none;
}

.reminder-picker__row--active {
  background: var(--bg-hover);
  color: var(--text-primary);
}

.reminder-picker__when {
  font-size: var(--font-size-xs);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.reminder-picker__hint {
  margin: 0;
  padding: var(--space-xs) var(--space-2-5);
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
}
</style>
