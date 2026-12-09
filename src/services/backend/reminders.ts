// Via the barrel: importing './core' from lazy code splits a startup chunk.
import { invoke } from '.';
import type { NotificationPermission } from './generated/app/commands/calendar_reminders/NotificationPermission';
import type { ShownReminder } from './generated/app/commands/calendar_reminders/ShownReminder';

export type { NotificationPermission, ShownReminder };

// Not part of the barrel, so startup does not carry these calls.

export async function backendNotificationPermission(): Promise<NotificationPermission> {
  return invoke<NotificationPermission>('notification_permission_status');
}

export async function backendOpenNotificationSettings(): Promise<void> {
  return invoke<void>('open_notification_settings');
}

export async function backendConfirmCalendarReminderShown(reminders: ShownReminder[]): Promise<void> {
  return invoke<void>('confirm_calendar_reminder_shown', { reminders });
}

/** Reminders a new event of the account can carry, by where it will be saved. */
export async function backendCalendarReminderLimit(accountId: string): Promise<number> {
  return invoke<number>('calendar_reminder_limit', { accountId });
}
