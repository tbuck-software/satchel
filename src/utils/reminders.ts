import { t, tc } from '@/i18n/runtime';

/** Reminder lead times the event editor offers, in minutes before the start. */
export const REMINDER_PRESETS = [0, 5, 10, 15, 30, 60, 1440] as const;

export type ReminderUnit = 'minutes' | 'hours' | 'days';

const UNIT_MINUTES: Record<ReminderUnit, number> = { minutes: 1, hours: 60, days: 1440 };

/** The longest lead the backend accepts: four weeks. */
export const MAX_REMINDER_MINUTES = 40_320;

export function parseReminders(json: string | null | undefined): number[] {
  if (!json) return [];
  try {
    const parsed: unknown = JSON.parse(json);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((value): value is number => Number.isInteger(value) && value >= 0);
  } catch {
    return [];
  }
}

export function isPresetReminder(minutes: number): boolean {
  return (REMINDER_PRESETS as readonly number[]).includes(minutes);
}

/** The largest unit that divides `minutes` evenly, for the custom field. */
export function splitReminder(minutes: number): { amount: number; unit: ReminderUnit } {
  if (minutes > 0 && minutes % 1440 === 0) return { amount: minutes / 1440, unit: 'days' };
  if (minutes > 0 && minutes % 60 === 0) return { amount: minutes / 60, unit: 'hours' };
  return { amount: minutes, unit: 'minutes' };
}

/** Minutes for a custom amount, or null when it is not a usable lead time. */
export function joinReminder(amount: number, unit: ReminderUnit): number | null {
  if (!Number.isInteger(amount) || amount < 0) return null;
  const minutes = amount * UNIT_MINUTES[unit];
  return minutes <= MAX_REMINDER_MINUTES ? minutes : null;
}

/** "10 minutes before", "At start" … for a stored lead time. */
export function reminderLabel(minutes: number): string {
  switch (minutes) {
    case 0: return t('calendar.reminders.atStart');
    case 5: return t('calendar.reminders.min5');
    case 10: return t('calendar.reminders.min10');
    case 15: return t('calendar.reminders.min15');
    case 30: return t('calendar.reminders.min30');
    case 60: return t('calendar.reminders.hour1');
    case 1440: return t('calendar.reminders.day1');
  }
  const { amount, unit } = splitReminder(minutes);
  if (unit === 'days') return tc('calendar.reminders.beforeDays', amount);
  if (unit === 'hours') return tc('calendar.reminders.beforeHours', amount);
  return tc('calendar.reminders.beforeMinutes', amount);
}
