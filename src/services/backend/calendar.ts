import type { PluginMetrics as WirePluginMetrics } from './generated/app/plugins/runtime/PluginMetrics';
import type { OptionalWireFields } from './wireTypes';
import type { RecurrenceInput } from './generated/core/calendar/RecurrenceInput';
import type { RecurrenceScope } from './generated/core/calendar/RecurrenceScope';
// Auto-split from services/backend.ts — domain module.
import { invoke } from './core';
import type {
  BackendCalendarEvent,
  BackendCalendarInvite,
  BackendCalendarSource,
  BackendGoogleCalendarSyncSummary,
} from '@/types/calendar';

export type {
  BackendCalendarEvent,
  BackendCalendarInvite,
  BackendCalendarSource,
  BackendGoogleCalendarSyncSummary,
  BackendTrayCalendarEvent,
} from '@/types/calendar';

export type { RecurrenceInput, RecurrenceScope };

export type BackendPluginMetrics = OptionalWireFields<WirePluginMetrics, 'last_error' | 'last_called_at'>;


export async function backendListPluginMetrics(): Promise<BackendPluginMetrics[]> {
  return invoke<BackendPluginMetrics[]>('list_plugin_metrics');
}


export async function backendListInvites(accountId?: string): Promise<BackendCalendarInvite[]> {
  return invoke<BackendCalendarInvite[]>('list_invites', { accountId: accountId ?? null });
}


export async function backendListCalendarEvents(accountId?: string): Promise<BackendCalendarEvent[]> {
  return invoke<BackendCalendarEvent[]>('list_calendar_events', { accountId: accountId ?? null });
}


export async function backendListCalendarSources(accountId?: string): Promise<BackendCalendarSource[]> {
  return invoke<BackendCalendarSource[]>('list_calendar_sources', { accountId: accountId ?? null });
}


export async function backendCreateCalendarEvent(input: {
  id?: string | null;
  /** Original editor revision; detects concurrent calendar updates. */
  expectedUpdatedAt?: string | null;
  accountId: string;
  title: string;
  description?: string | null;
  location?: string | null;
  /** YYYY-MM-DD for all-day events; RFC3339 for timed events. */
  startsAt: string;
  /** Exclusive end in the same representation as startsAt. */
  endsAt: string;
  allDay?: boolean;
  attendees?: string[];
  sendInvites?: boolean;
  /** Which occurrences of a series the change reaches; defaults to this one. */
  scope?: RecurrenceScope;
  /** Minutes before the start; null leaves the stored reminders alone. */
  reminders?: number[] | null;
  /** Makes a new event repeat. */
  recurrence?: RecurrenceInput | null;
  /** IANA zone the editor works in. */
  timeZone?: string | null;
}): Promise<BackendCalendarEvent> {
  return invoke<BackendCalendarEvent>('create_calendar_event', {
    input: {
      id: input.id ?? null,
      expected_updated_at: input.expectedUpdatedAt ?? null,
      account_id: input.accountId,
      title: input.title,
      description: input.description ?? null,
      location: input.location ?? null,
      starts_at: input.startsAt,
      ends_at: input.endsAt,
      all_day: input.allDay ?? false,
      attendees: input.attendees ?? [],
      send_invites: input.sendInvites ?? false,
      scope: input.scope ?? 'this',
      reminders: input.reminders ?? null,
      recurrence: input.recurrence ?? null,
      time_zone: input.timeZone ?? null,
    },
  });
}


export async function backendDeleteCalendarEvent(id: string, scope?: RecurrenceScope): Promise<void> {
  return invoke<void>('delete_calendar_event', { id, scope: scope ?? null });
}


/** Titles of series changes that were undone in the background, once each. */
export async function backendTakeCalendarSplitNotices(): Promise<string[]> {
  return invoke<string[]>('take_calendar_split_notices');
}


/** Answer an invitation on a provider calendar (Google). */
export async function backendRespondToCalendarEvent(
  id: string,
  response: 'accepted' | 'declined' | 'tentative',
): Promise<BackendCalendarEvent> {
  return invoke<BackendCalendarEvent>('respond_to_calendar_event', { id, response });
}


export async function backendSyncGoogleCalendar(
  accountId?: string,
): Promise<BackendGoogleCalendarSyncSummary> {
  return invoke<BackendGoogleCalendarSyncSummary>('sync_google_calendar', {
    accountId: accountId ?? null,
  });
}


/** Mirror the Outlook calendars of accounts that granted calendar access. */
export async function backendSyncOutlookCalendar(
  accountId?: string,
): Promise<BackendGoogleCalendarSyncSummary> {
  return invoke<BackendGoogleCalendarSyncSummary>('sync_outlook_calendar', {
    accountId: accountId ?? null,
  });
}


export async function backendRespondToInvite(input: {
  inviteId: string;
  response: 'accepted' | 'declined' | 'tentative';
  comment?: string | null;
}): Promise<void> {
  return invoke<void>('respond_to_invite', {
    input: {
      invite_id: input.inviteId,
      response: input.response,
      comment: input.comment ?? null,
    },
  });
}


export async function backendImportIcs(input: {
  raw: string;
  accountId?: string | null;
  sourceFilename?: string | null;
}): Promise<BackendCalendarInvite> {
  return invoke<BackendCalendarInvite>('import_ics', {
    input: {
      raw: input.raw,
      account_id: input.accountId ?? null,
      source_filename: input.sourceFilename ?? null,
    },
  });
}


export async function backendImportIcsPath(path: string): Promise<BackendCalendarInvite> {
  return invoke<BackendCalendarInvite>('import_ics_path', { path });
}

