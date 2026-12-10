import { t } from '@/i18n/runtime';
import type { ReminderPreset } from './reminderDate';

/**
 * Built-in presets; `when` is localized too, so an edited copy reads in the user's language.
 * Apart from reminderDate, which loads at startup, so its keys stay out of the startup catalogue.
 */
export function defaultReminderPresets(): ReminderPreset[] {
  return [
    { label: t('calendar.reminder.inAnHour'), when: t('calendar.reminder.when.inAnHour') },
    { label: t('calendar.reminder.thisAfternoon'), when: t('calendar.reminder.when.thisAfternoon') },
    { label: t('calendar.reminder.tomorrowMorning'), when: t('calendar.reminder.when.tomorrowMorning') },
    { label: t('calendar.reminder.nextWeek'), when: t('calendar.reminder.when.nextWeek') },
    { label: t('calendar.reminder.nextMonth'), when: t('calendar.reminder.when.nextMonth') },
  ];
}
