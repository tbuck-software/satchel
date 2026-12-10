// Via the barrel: importing './core' from lazy code splits a startup chunk.
import { invoke } from '.';
import type { NotificationPermission } from './generated/app/commands/calendar_reminders/NotificationPermission';
import type { ReminderStatus } from './generated/app/commands/calendar_reminders/ReminderStatus';
import type { ShownReminder } from './generated/app/commands/calendar_reminders/ShownReminder';

export type { NotificationPermission, ReminderStatus, ShownReminder };

// Not part of the barrel, so startup does not carry these calls.

export async function backendReminderStatus(): Promise<ReminderStatus> {
  // The command used to answer with the bare permission.
  const answer = await invoke<ReminderStatus | NotificationPermission>('notification_permission_status');
  return typeof answer === 'string' ? { state: answer, exactAlarms: true } : answer;
}

export async function backendOpenNotificationSettings(): Promise<void> {
  return invoke<void>('open_notification_settings');
}

export async function backendOpenExactAlarmSettings(): Promise<void> {
  return invoke<void>('open_exact_alarm_settings');
}

export async function backendConfirmCalendarReminderShown(reminders: ShownReminder[]): Promise<void> {
  return invoke<void>('confirm_calendar_reminder_shown', { reminders });
}

/** Reminders a new event of the account can carry, by where it will be saved. */
export async function backendCalendarReminderLimit(accountId: string): Promise<number> {
  return invoke<number>('calendar_reminder_limit', { accountId });
}
