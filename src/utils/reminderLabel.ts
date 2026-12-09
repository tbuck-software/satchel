import { d, t, tc } from '@/i18n/runtime';
import { splitAllDay, splitReminder } from './reminders';

// Apart from `reminders.ts` so the grid's parsing does not drag the labels into startup.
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

/** "1 day before at 09:00" for an all-day event's reminder. */
export function allDayReminderLabel(minutes: number): string {
  if (minutes === 0) return t('calendar.reminders.onTheDay');
  const { days, time } = splitAllDay(minutes);
  const [hours, mins] = time.split(':').map(Number);
  return tc('calendar.reminders.daysBeforeAt', days, { time: d(new Date(2026, 0, 1, hours, mins), 'time') });
}
