import { createPersistedSlot, persistence } from './index';

export const DEFAULT_REMINDER_STORAGE_KEY = 'satchel.calendar.defaultReminder';

/** Minutes before a new event's start, or null for no reminder. */
const defaultReminderSlot = createPersistedSlot<number | null>(DEFAULT_REMINDER_STORAGE_KEY, {
  fallback: () => null,
  decode: (raw) => {
    if (raw === 'none') return null;
    const parsed = Number(raw);
    return Number.isInteger(parsed) && parsed >= 0 && parsed <= 40_320 ? parsed : undefined;
  },
  encode: (value) => (value === null ? 'none' : String(value)),
});

// Apart from the settings persistence: only the calendar needs it, and that loads late.
export const calendarDefaultsPersistence = {
  defaultReminder: {
    read: () => persistence.read(defaultReminderSlot),
    write: (value: number | null) => {
      persistence.write(defaultReminderSlot, value);
    },
  },
};
