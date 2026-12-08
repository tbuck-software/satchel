import { defineStore } from 'pinia';
import { ref, watch } from 'vue';
import { calendarDefaultsPersistence } from '@/persistence/calendarDefaults';

/** Calendar preferences; a store of its own so the startup bundle does not carry them. */
export const useCalendarDefaultsStore = defineStore('calendarDefaults', () => {
  /** Minutes before a new event's start, or null for no reminder. */
  const defaultReminder = ref<number | null>(calendarDefaultsPersistence.defaultReminder.read());
  watch(defaultReminder, (next) => calendarDefaultsPersistence.defaultReminder.write(next));
  return { defaultReminder };
});
