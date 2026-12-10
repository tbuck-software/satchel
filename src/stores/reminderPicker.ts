import { computed, ref } from 'vue';
import { defineStore } from 'pinia';
import {
  reminderPickerPersistence,
  type CustomRetention,
  type RememberedCustom,
} from '@/persistence/reminderPicker';
import type { ReminderPreset } from '@/utils/reminderDate';
import { defaultReminderPresets } from '@/utils/reminderPresets';

export type { CustomRetention } from '@/persistence/reminderPicker';

const MINUTE = 60_000;
export const RETENTION_MS: Record<CustomRetention, number> = {
  off: 0,
  m15: 15 * MINUTE,
  h1: 60 * MINUTE,
  h4: 4 * 60 * MINUTE,
  d1: 24 * 60 * MINUTE,
  forever: Number.POSITIVE_INFINITY,
};

/** Presets and the remembered custom time of the snooze / follow-up picker. */
export const useReminderPickerStore = defineStore('reminderPicker', () => {
  const storedPresets = ref<ReminderPreset[] | null>(reminderPickerPersistence.presets.read());
  const retention = ref<CustomRetention>(reminderPickerPersistence.retention.read());
  const lastCustom = ref<RememberedCustom | null>(reminderPickerPersistence.lastCustom.read());

  const customized = computed(() => storedPresets.value !== null);
  /** Read through a function, not cached: the defaults follow a language switch. */
  function presets(): ReminderPreset[] {
    return storedPresets.value ?? defaultReminderPresets();
  }

  function setPresets(next: ReminderPreset[] | null) {
    storedPresets.value = next?.slice(0, reminderPickerPersistence.maxPresets) ?? null;
    reminderPickerPersistence.presets.write(storedPresets.value);
  }

  function setRetention(next: CustomRetention) {
    retention.value = next;
    reminderPickerPersistence.retention.write(next);
    if (next === 'off') forgetCustom();
  }

  /** The custom time to offer again, or null once its period ran out. */
  function rememberedCustom(now = Date.now()): string | null {
    const entry = lastCustom.value;
    if (!entry || retention.value === 'off') return null;
    return now - entry.usedAt <= RETENTION_MS[retention.value] ? entry.when : null;
  }

  /** Every use restarts the period, so a batch of mails keeps it alive. */
  function recordCustom(when: string, now = Date.now()) {
    if (retention.value === 'off') return;
    const trimmed = when.trim();
    if (!trimmed) return;
    lastCustom.value = { when: trimmed, usedAt: now };
    reminderPickerPersistence.lastCustom.write(lastCustom.value);
  }

  function forgetCustom() {
    lastCustom.value = null;
    reminderPickerPersistence.lastCustom.write(null);
  }

  return {
    customized,
    retention,
    presets,
    setPresets,
    setRetention,
    rememberedCustom,
    recordCustom,
    forgetCustom,
  };
});
