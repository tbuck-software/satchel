import { d, t } from '@/i18n/runtime';
import { useToast } from '@/composables/useToast';
import type { CalendarReminderPayload } from '@/types/calendar';
import { useCalendarUiStore } from '@/stores/calendarUi';

/**
 * The in-app toast of a reminder. The native notification's click is not
 * observable through the plugin, so this toast is the way to open the event.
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
      handler: () => {
        useCalendarUiStore().focusEvent(reminder.event_id);
        void openCalendar('calendar');
      },
    },
  });
}
