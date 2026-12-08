/** Reminder lead times the event editor offers, in minutes before the start. */
export const REMINDER_PRESETS = [0, 5, 10, 15, 30, 60, 1440] as const;

export type ReminderUnit = 'minutes' | 'hours' | 'days';

const UNIT_MINUTES: Record<ReminderUnit, number> = { minutes: 1, hours: 60, days: 1440 };

/** The longest lead the backend accepts: four weeks. */
export const MAX_REMINDER_MINUTES = 40_320;

export { parseReminders } from './reminderJson';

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

/** Reminders an event can carry; Graph keeps a single one. */
export function reminderLimit(source: string | null | undefined): number {
  return source === 'outlook' ? 1 : 5;
}

/**
 * Offers for an all-day event, which starts at midnight: that midnight, 17:00
 * and 09:00 the day before, 09:00 two days and a week before.
 */
export const ALL_DAY_PRESETS = [0, 420, 900, 2340, 9540] as const;

/** Whole days before an all-day event, and the clock time on that day. */
export function splitAllDay(minutes: number): { days: number; time: string } {
  const days = Math.ceil(minutes / 1440);
  const clock = days * 1440 - minutes;
  const two = (value: number) => String(value).padStart(2, '0');
  return { days, time: `${two(Math.floor(clock / 60))}:${two(clock % 60)}` };
}

export function joinAllDay(days: number, time: string): number | null {
  const match = /^(\d{2}):(\d{2})/.exec(time);
  if (!match || !Number.isInteger(days) || days < 0) return null;
  const minutes = days * 1440 - Number(match[1]) * 60 - Number(match[2]);
  return minutes >= 0 && minutes <= MAX_REMINDER_MINUTES ? minutes : null;
}

/** One reminder as the editor holds it: a preset, or the custom fields. */
export interface ReminderRow {
  key: number;
  choice: string;
  // Number inputs hand back numbers once edited, strings before.
  amount: string | number;
  unit: ReminderUnit;
  days: string | number;
  time: string;
}

let rowKey = 0;

export function reminderRow(minutes: number, allDay: boolean): ReminderRow {
  const presets: readonly number[] = allDay ? ALL_DAY_PRESETS : REMINDER_PRESETS;
  const { amount, unit } = splitReminder(minutes);
  const { days, time } = splitAllDay(minutes);
  rowKey += 1;
  return {
    key: rowKey,
    choice: presets.includes(minutes) ? String(minutes) : 'custom',
    amount: String(amount),
    unit,
    days: String(days),
    time,
  };
}

/** The row's lead time in minutes, or null when its custom fields are unusable. */
export function rowMinutes(row: ReminderRow, allDay: boolean): number | null {
  if (row.choice !== 'custom') return Number(row.choice);
  const field = String(allDay ? row.days : row.amount).trim();
  if (field === '') return null;
  return allDay ? joinAllDay(Number(field), row.time) : joinReminder(Number(field), row.unit);
}

/** The lead time a newly added row starts with: one the event does not have yet. */
export function unusedReminder(used: (number | null)[], allDay: boolean): number {
  const offers = allDay ? [900, 420, 2340, 9540, 0] : [10, 60, 1440, 30, 15, 5, 0];
  return offers.find((minutes) => !used.includes(minutes)) ?? offers[0]!;
}
