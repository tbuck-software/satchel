import { d, t } from '@/i18n/runtime';
import { useToast } from '@/composables/useToast';
import type { CalendarReminderPayload } from '@/types/calendar';
import { useCalendarUiStore } from '@/stores/calendarUi';

/** Show an event's day and card in the calendar. */
export function openCalendarEvent(
  eventId: string,
  openCalendar: (route: 'calendar') => unknown,
  startsAt: string | null = null,
) {
  useCalendarUiStore().focusEvent(eventId, startsAt);
  void openCalendar('calendar');
}

/**
 * The in-app toast of a reminder. Outside a bundled macOS app the native
 * notification's click is not observable, so this toast opens the event.
 */
export function showCalendarReminder(
  reminder: CalendarReminderPayload,
  openCalendar: (route: 'calendar') => unknown,
) {
  const title = reminder.title?.trim() || t('calendar.event.untitled');
  const message = reminder.all_day
    ? t('calendar.reminders.toast', { title })
    : t('calendar.reminders.toastTimed', { title, time: d(new Date(reminder.starts_at), 'time') });
  useToast().info(message, {
    timeout: 20_000,
    action: {
      label: t('calendar.reminders.open'),
      handler: () => openCalendarEvent(reminder.event_id, openCalendar, reminder.starts_at),
    },
  });
}
