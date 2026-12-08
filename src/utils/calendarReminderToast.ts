import { d, t } from '@/i18n/runtime';
import { useToast } from '@/composables/useToast';
import type { CalendarReminderPayload } from '@/types/calendar';
import { useCalendarUiStore } from '@/stores/calendarUi';
import { backendConfirmCalendarReminderShown } from '@/services/backend/reminders';

/** Reminders already toasted: an unconfirmed or failed one is offered again. */
const toasted = new Set<string>();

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
 * The in-app toast of a reminder. Where the native notification's click is not
 * observable (Linux, Windows), this toast opens the event. One the system
 * refused stays until dismissed and is confirmed once someone can see it.
 */
export function showCalendarReminder(
  reminder: CalendarReminderPayload,
  openCalendar: (route: 'calendar') => unknown,
) {
  // A window nobody sees has not shown it; the backend asks again.
  if (reminder.in_app_only && reminder.keys?.length && document.visibilityState !== 'hidden') {
    void backendConfirmCalendarReminderShown(reminder.keys).catch(() => {});
  }
  const key = [reminder.event_id, reminder.starts_at, reminder.minutes ?? ''].join('|');
  if (toasted.has(key)) return;
  toasted.add(key);
  const title = reminder.title?.trim() || t('calendar.event.untitled');
  const message = reminder.all_day
    ? t('calendar.reminders.toast', { title })
    : t('calendar.reminders.toastTimed', { title, time: d(new Date(reminder.starts_at), 'time') });
  useToast().info(message, {
    timeout: reminder.in_app_only ? 0 : 20_000,
    action: {
      label: t('calendar.reminders.open'),
      handler: () => openCalendarEvent(reminder.event_id, openCalendar, reminder.starts_at),
    },
  });
}
