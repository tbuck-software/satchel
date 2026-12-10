<script setup lang="ts">
import { computed, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import { ArrowUp, Plus, RotateCcw, Trash2 } from 'lucide';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import IconButton from '@/components/ui/IconButton.vue';
import { CUSTOM_RETENTIONS, type CustomRetention } from '@/persistence/reminderPicker';
import { useReminderPickerStore } from '@/stores/reminderPicker';
import { localeFormatter } from '@/utils/listTime';
import { parseReminderDate, type ReminderPreset } from '@/utils/reminderDate';

const MAX_PRESETS = 12;

const { t } = useI18n();
const prefs = useReminderPickerStore();
const draft = ref<ReminderPreset[]>(prefs.presets().map((preset) => ({ ...preset })));

const retentionOptions = computed(() => CUSTOM_RETENTIONS.map((value) => ({
  value,
  label: t(`settings.reminderPicker.retentionOptions.${value}`),
})));

function save() {
  prefs.setPresets(draft.value.map((preset) => ({ ...preset })));
}

function update(index: number, field: keyof ReminderPreset, value: string) {
  const preset = draft.value[index];
  if (!preset) return;
  preset[field] = value;
  save();
}

function add() {
  if (draft.value.length >= MAX_PRESETS) return;
  draft.value.push({ label: '', when: '' });
  save();
}

function remove(index: number) {
  draft.value.splice(index, 1);
  save();
}

function moveUp(index: number) {
  if (index <= 0) return;
  const [preset] = draft.value.splice(index, 1);
  if (preset) draft.value.splice(index - 1, 0, preset);
  save();
}

function reset() {
  prefs.setPresets(null);
  draft.value = prefs.presets().map((preset) => ({ ...preset }));
}

function startOfToday(): Date {
  const now = new Date();
  return new Date(now.getFullYear(), now.getMonth(), now.getDate());
}

/** What the preset means right now; "today 14:00" after 14:00 is past, not wrong. */
function preview(when: string): string {
  if (!when.trim()) return '';
  const date = parseReminderDate(when);
  if (date) {
    return t('settings.reminderPicker.preview', {
      date: localeFormatter('reminderPickerPreview', {
        weekday: 'short', day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit',
      }).format(date),
    });
  }
  return parseReminderDate(when, startOfToday())
    ? t('settings.reminderPicker.previewPast')
    : t('settings.reminderPicker.invalid');
}

function onRetention(event: Event) {
  prefs.setRetention((event.target as HTMLSelectElement).value as CustomRetention);
}
</script>

<template>
  <section>
    <h3 class="settings-page-title">{{ t('settings.reminderPicker.title') }}</h3>
    <p class="hint">{{ t('settings.reminderPicker.hint') }}</p>

    <div class="setting-group">
      <label class="setting-row">
        <span class="setting-info">
          <span class="setting-label">{{ t('settings.reminderPicker.retention') }}</span>
          <span>{{ t('settings.reminderPicker.retentionHint') }}</span>
        </span>
        <select :value="prefs.retention" @change="onRetention">
          <option v-for="option in retentionOptions" :key="option.value" :value="option.value">
            {{ option.label }}
          </option>
        </select>
      </label>
    </div>

    <h4>{{ t('settings.reminderPicker.presets') }}</h4>
    <div class="setting-group">
      <div v-for="(preset, index) in draft" :key="index" class="setting-row preset-row">
        <div class="preset-row__fields">
          <input
            :value="preset.label"
            type="text"
            :placeholder="t('settings.reminderPicker.presetLabel')"
            :aria-label="t('settings.reminderPicker.presetLabel')"
            @input="update(index, 'label', ($event.target as HTMLInputElement).value)"
          >
          <input
            :value="preset.when"
            type="text"
            :placeholder="t('settings.reminderPicker.presetWhen')"
            :aria-label="t('settings.reminderPicker.presetWhen')"
            spellcheck="false"
            @input="update(index, 'when', ($event.target as HTMLInputElement).value)"
          >
          <span class="setting-hint preset-row__preview">{{ preview(preset.when) }}</span>
        </div>
        <div class="preset-row__actions">
          <IconButton size="sm" :title="t('settings.reminderPicker.moveUp')" :disabled="index === 0" @click="moveUp(index)">
            <AppIcon :icon="ArrowUp" />
          </IconButton>
          <IconButton size="sm" tone="danger" :title="t('settings.reminderPicker.remove')" @click="remove(index)">
            <AppIcon :icon="Trash2" />
          </IconButton>
        </div>
      </div>
      <div class="setting-row setting-row--single">
        <div class="preset-actions">
          <AppButton variant="ghost" size="sm" :disabled="draft.length >= MAX_PRESETS" @click="add">
            <template #icon><AppIcon :icon="Plus" /></template>
            {{ t('settings.reminderPicker.add') }}
          </AppButton>
          <AppButton v-if="prefs.customized" variant="ghost" size="sm" @click="reset">
            <template #icon><AppIcon :icon="RotateCcw" /></template>
            {{ t('settings.reminderPicker.reset') }}
          </AppButton>
        </div>
      </div>
    </div>
  </section>
</template>

<style scoped src="./settingsForms.css"></style>
<style scoped src="./settingsRows.css"></style>
<style scoped>
.preset-row {
  align-items: start;
  gap: var(--space-md);
}

.preset-row__fields {
  display: grid;
  grid-template-columns: minmax(0, 2fr) minmax(0, 3fr);
  gap: var(--space-xs) var(--space-sm);
}

.preset-row__preview {
  grid-column: 2;
  font-size: var(--font-size-xs);
}

.preset-row__actions {
  display: flex;
  gap: var(--space-2xs);
}

.preset-actions {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-sm);
}
</style>
