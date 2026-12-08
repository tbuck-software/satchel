import type { BackendCalendarEvent, BackendCalendarInvite } from '@/services/backend';
import { currentLocale, d, t } from '@/i18n/runtime';
import { parseCalendarBoundary } from './calendarDates';
import { parseReminders } from './reminderJson';
import { inviteAcceptsResponse, isWholeInviteSeries } from './inviteMethods';
export { parseCalendarBoundary, toDateInput } from './calendarDates';

/**
 * Shared model and date math for the calendar views. Invites and locally
 * created events render through the same grid, so both are normalised into
 * `CalendarItem` first.
 */

export type CalendarItemStatus =
  | 'own'
  | 'accepted'
  | 'tentative'
  | 'needs-action'
  | 'declined'
  | 'cancelled';

export interface CalendarItem {
  /** Stable render key across both sources (`event:<id>` / `invite:<id>`). */
  key: string;
  kind: 'event' | 'invite';
  id: string;
  uid: string;
  updatedAt?: string;
  /** What the grid shows: the stored title, or "(No title)" when it is empty. */
  title: string;
  /** The stored title the editor opens with — empty stays empty. */
  editorTitle?: string;
  location: string | null;
  description: string | null;
  /** Stored content used when opening the editor, before display conversion. */
  editorDescription?: string | null;
  organizer: string | null;
  attendees: string[];
  start: Date;
  end: Date;
  allDay: boolean;
  status: CalendarItemStatus;
  source: string | null;
  /** Sidebar filter bucket: 'local' | 'caldav' | 'invites' | 'google:<id>' | 'outlook:<id>'. */
  sourceKey: string;
  /** CSS color value for source tinting, e.g. `var(--accent-pink)`. */
  color: string | null;
  /** Invites only: false when Accept/Maybe/Decline do not apply (PUBLISH, cancelled). */
  respondable?: boolean;
  wholeSeries?: boolean;
  /** The provider does not let this account change the event. */
  readOnly?: boolean;
  /** One occurrence of a recurring series: changes apply to it alone. */
  occurrence?: boolean;
  /** A formatted description the plain-text editor would flatten. */
  richDescription?: boolean;
  /** Minutes before the start at which the event reminds; empty for none. */
  reminders?: number[];
  /** The account's own answer to an invitation, when the provider reports one. */
  responseStatus?: string | null;
}

/**
 * Hide an invitation only when the same account already exposes its UID as a
 * calendar event. UIDs are organizer-defined and therefore commonly appear in
 * multiple configured accounts for the same meeting.
 */
export function filterInvitesWithoutMirroredEvents(
  events: ReadonlyArray<Pick<BackendCalendarEvent, 'account_id' | 'uid'>>,
  invites: ReadonlyArray<BackendCalendarInvite>,
): BackendCalendarInvite[] {
  const eventKeys = new Set(events.map((event) => `${event.account_id}\0${event.uid}`));
  return invites.filter((invite) => !eventKeys.has(`${invite.account_id}\0${invite.uid}`));
}

const MINUTE_MS = 60_000;
const DEFAULT_DURATION_MS = 60 * MINUTE_MS;

export function itemFromEvent(event: BackendCalendarEvent): CalendarItem {
  const start = parseCalendarBoundary(event.starts_at, event.all_day === 1);
  let end = parseCalendarBoundary(event.ends_at, event.all_day === 1);
  if (!Number.isFinite(end.getTime()) || end.getTime() <= start.getTime()) {
    end = new Date(start.getTime() + DEFAULT_DURATION_MS);
  }
  const sourceKey = calendarSourceKey(event.source, event.collection_href);
  return {
    sourceKey,
    color: null,
    key: `event:${event.id}`,
    kind: 'event',
    id: event.id,
    uid: event.uid,
    updatedAt: event.updated_at,
    title: event.title.trim() || t('calendar.event.untitled'),
    editorTitle: event.title,
    location: event.location ?? null,
    description: descriptionToText(event.description),
    editorDescription: event.description ?? null,
    organizer: null,
    attendees: parseAttendees(event.attendees_json),
    start,
    end,
    allDay: event.all_day === 1,
    status: 'own',
    source: event.source,
    readOnly: event.read_only === 1,
    // 2 is a series' master mirrored before its occurrences: it takes the same scope question.
    occurrence: (event.recurrence_instance ?? 0) >= 1,
    richDescription: event.rich_description === 1,
    reminders: parseReminders(event.reminders_json),
    responseStatus: event.response_status ?? null,
  };
}

/** Invites without a start date cannot be placed on the grid → null. */
export function itemFromInvite(invite: BackendCalendarInvite): CalendarItem | null {
  if (!invite.starts_at) return null;
  const start = parseCalendarBoundary(invite.starts_at, invite.all_day === 1);
  if (!Number.isFinite(start.getTime())) return null;
  let end = invite.ends_at ? parseCalendarBoundary(invite.ends_at, invite.all_day === 1) : null;
  if (!end || !Number.isFinite(end.getTime()) || end.getTime() <= start.getTime()) {
    end = new Date(start.getTime() + DEFAULT_DURATION_MS);
  }
  let status: CalendarItemStatus = 'needs-action';
  if (invite.cancelled === 1) status = 'cancelled';
  else if (invite.rsvp_status === 'accepted') status = 'accepted';
  else if (invite.rsvp_status === 'declined') status = 'declined';
  else if (invite.rsvp_status === 'tentative') status = 'tentative';
  return {
    key: `invite:${invite.id}`,
    kind: 'invite',
    sourceKey: 'invites',
    color: null,
    id: invite.id,
    uid: invite.uid,
    title: invite.summary?.trim() || t('calendar.event.untitled'),
    editorTitle: invite.summary ?? '',
    location: invite.location ?? null,
    description: descriptionToText(invite.description),
    organizer: invite.organizer_name || invite.organizer_email || null,
    attendees: [],
    start,
    end,
    allDay: invite.all_day === 1,
    status,
    source: null,
    respondable: inviteAcceptsResponse(invite),
    wholeSeries: isWholeInviteSeries(invite),
  };
}

/**
 * Invite descriptions frequently arrive as HTML (Exchange, Zoom, GroupWise).
 * The calendar renders descriptions as plain text only, so markup is converted
 * instead of shown verbatim: line-break tags become newlines, remaining tags
 * are stripped, common entities are decoded. Plain-text input passes through
 * untouched — including literal `<` in prose.
 */
export function descriptionToText(raw: string | null | undefined): string | null {
  if (!raw) return null;
  if (!/<[a-z][^>]*>/i.test(raw)) return raw;
  const text = raw
    .replace(/<br\s*\/?>/gi, '\n')
    .replace(/<\/(p|div|li|tr|h[1-6])>/gi, '\n')
    .replace(/<[^>]+>/g, '')
    .replace(/&nbsp;/gi, ' ')
    .replace(/&lt;/gi, '<')
    .replace(/&gt;/gi, '>')
    .replace(/&quot;/gi, '"')
    .replace(/&#39;|&apos;/gi, "'")
    // Last, so `&amp;lt;` decodes to the literal text `&lt;`, not to `<`.
    .replace(/&amp;/gi, '&')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
  return text || null;
}

function parseAttendees(raw: string): string[] {
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .map((entry) => {
        if (typeof entry === 'string') return entry;
        if (entry && typeof entry === 'object' && 'email' in entry) {
          return String((entry as { email: unknown }).email);
        }
        return '';
      })
      .filter(Boolean);
  } catch {
    return [];
  }
}

// ---------------------------------------------------------------------------
// Calendar sources (sidebar filter)
// ---------------------------------------------------------------------------

export interface CalendarSource {
  key: string;
  label: string;
  color: string;
  count: number;
}

export interface CalendarSourceDefinition {
  key: string;
  label: string;
}

/** Declared calendars and their events must share the same filter/color key. */
export function calendarSourceKey(source: string, remoteId?: string | null): string {
  if (source === 'google') return `google:${remoteId ?? 'primary'}`;
  // Outlook calendar ids are opaque; the declared source carries the name.
  if (source === 'outlook') return `outlook:${remoteId ?? 'default'}`;
  return source;
}

/** Keys of provider calendars that each get their own color and row. */
function isProviderCalendarKey(key: string): boolean {
  return key.startsWith('google:') || key.startsWith('outlook:');
}

/** Provider calendars cycle through these; local/caldav/invites have fixed colors. */
const GOOGLE_PALETTE = [
  'var(--accent-pink)',
  'var(--accent-orange)',
  'var(--accent-green)',
  'var(--accent-purple)',
  'var(--accent-amber)',
  'var(--accent-cyan)',
  'var(--accent-primary)',
];

/** Deterministic color per source key, stable across reloads. */
export function sourceColorMap(keys: Iterable<string>): Map<string, string> {
  const map = new Map<string, string>([
    ['local', 'var(--accent-primary)'],
    ['caldav', 'var(--accent-cyan)'],
    ['invites', 'var(--accent-purple)'],
  ]);
  const googleKeys = [...new Set([...keys].filter(isProviderCalendarKey))].sort();
  googleKeys.forEach((key, index) => {
    map.set(key, GOOGLE_PALETTE[index % GOOGLE_PALETTE.length] ?? '');
  });
  return map;
}

export function sourceLabel(key: string): string {
  if (key === 'local') return t('calendar.source.local');
  if (key === 'caldav') return t('calendar.source.caldav');
  if (key === 'invites') return t('calendar.source.invites');
  if (key.startsWith('outlook:')) return t('calendar.source.outlook');
  return prettifyGoogleCalendarId(key.slice('google:'.length));
}

/**
 * Personal calendars are plain addresses and stay readable as they are.
 * Generated ids ("de.german#holiday@group.v.calendar.google.com") are noise —
 * keep the local part and turn its separators into spaces.
 */
function prettifyGoogleCalendarId(id: string): string {
  const at = id.indexOf('@');
  if (at === -1) return id === 'primary' ? t('calendar.source.googlePrimary') : id;
  const domain = id.slice(at + 1);
  if (!domain.endsWith('calendar.google.com')) return id;
  const cleaned = id
    .slice(0, at)
    .replace(/[#._-]+/g, ' ')
    .trim();
  return cleaned || id;
}

/** Distinct declared/event sources — provider calendars first, then the rest. */
export function collectSources(
  items: CalendarItem[],
  definitions: Iterable<CalendarSourceDefinition> = [],
): CalendarSource[] {
  const counts = new Map<string, number>();
  const labels = new Map<string, string>();
  for (const definition of definitions) {
    counts.set(definition.key, 0);
    labels.set(definition.key, definition.label);
  }
  for (const item of items) {
    counts.set(item.sourceKey, (counts.get(item.sourceKey) ?? 0) + 1);
  }
  const colors = sourceColorMap(counts.keys());
  const order = (key: string) => {
    if (isProviderCalendarKey(key)) return 0;
    if (key === 'caldav') return 1;
    if (key === 'local') return 2;
    return 3;
  };
  return [...counts.keys()]
    .sort((a, b) => order(a) - order(b) || a.localeCompare(b))
    .map((key) => ({
      key,
      label: labels.get(key) ?? sourceLabel(key),
      color: colors.get(key) ?? 'var(--accent-primary)',
      count: counts.get(key) ?? 0,
    }));
}

// ---------------------------------------------------------------------------
// Date math
// ---------------------------------------------------------------------------

export function startOfDay(date: Date): Date {
  const copy = new Date(date);
  copy.setHours(0, 0, 0, 0);
  return copy;
}

export function addDays(date: Date, days: number): Date {
  const copy = new Date(date);
  copy.setDate(copy.getDate() + days);
  return copy;
}

export function addMonths(date: Date, months: number): Date {
  const copy = new Date(date);
  // Clamp to day 1 first so Jan 31 + 1 month does not skip February.
  copy.setDate(1);
  copy.setMonth(copy.getMonth() + months);
  return copy;
}

/** Monday-based start of week, matching German calendars. */
export function startOfWeek(date: Date): Date {
  const day = startOfDay(date);
  const weekday = (day.getDay() + 6) % 7; // Mon=0 … Sun=6
  return addDays(day, -weekday);
}

export function isSameDay(a: Date, b: Date): boolean {
  return (
    a.getFullYear() === b.getFullYear() &&
    a.getMonth() === b.getMonth() &&
    a.getDate() === b.getDate()
  );
}

/** The seven days of the week containing `anchor`. */
export function weekDays(anchor: Date): Date[] {
  const monday = startOfWeek(anchor);
  return Array.from({ length: 7 }, (_, i) => addDays(monday, i));
}

/**
 * All grid days for the month containing `anchor`: starts on the Monday of the
 * first week, ends on the Sunday of the last — 35 or 42 days.
 */
export function monthGridDays(anchor: Date): Date[] {
  const first = new Date(anchor.getFullYear(), anchor.getMonth(), 1);
  const gridStart = startOfWeek(first);
  const lastOfMonth = new Date(anchor.getFullYear(), anchor.getMonth() + 1, 0);
  const days: Date[] = [];
  let cursor = gridStart;
  while (cursor.getTime() <= lastOfMonth.getTime() || days.length % 7 !== 0) {
    days.push(cursor);
    cursor = addDays(cursor, 1);
  }
  return days;
}

/** True when the item covers any part of `day` ([00:00, 24:00) exclusive end). */
export function overlapsDay(item: CalendarItem, day: Date): boolean {
  const dayStart = startOfDay(day);
  const dayEnd = addDays(dayStart, 1);
  return item.start.getTime() < dayEnd.getTime() && item.end.getTime() > dayStart.getTime();
}

export function isMultiDay(item: CalendarItem): boolean {
  // An event ending exactly at midnight still belongs to its start day.
  const inclusiveEnd = new Date(item.end.getTime() - 1);
  return !isSameDay(item.start, inclusiveEnd);
}

/** Items touching `day`, all-day and multi-day first, then by start time. */
export function itemsForDay(items: CalendarItem[], day: Date): CalendarItem[] {
  return items
    .filter((item) => overlapsDay(item, day))
    .sort((a, b) => {
      const aBanner = a.allDay || isMultiDay(a) ? 0 : 1;
      const bBanner = b.allDay || isMultiDay(b) ? 0 : 1;
      if (aBanner !== bBanner) return aBanner - bBanner;
      return a.start.getTime() - b.start.getTime() || a.end.getTime() - b.end.getTime();
    });
}

// ---------------------------------------------------------------------------
// Week/day grid layout
// ---------------------------------------------------------------------------

export interface PositionedItem {
  item: CalendarItem;
  /** Minutes since 00:00, clamped to the day. */
  startMin: number;
  /** Display end; at least 30 minutes after `startMin`. */
  endMin: number;
  /** Zero-based column inside the item's overlap group. */
  column: number;
  /** Columns the overlap group needs; 1 when nothing overlaps the item. */
  columns: number;
  /** Columns the item covers from `column` on: it widens into free ones. */
  span: number;
}

/** Minutes the item occupies within `day`, clamped to [0, 1440]. */
export function minutesInDay(item: CalendarItem, day: Date): { startMin: number; endMin: number } {
  const dayStart = startOfDay(day).getTime();
  const dayEnd = addDays(day, 1);
  dayEnd.setHours(0, 0, 0, 0);
  const start = Math.max(item.start.getTime(), dayStart);
  const end = Math.min(item.end.getTime(), dayEnd.getTime());
  return {
    startMin: Math.max(0, Math.floor((start - dayStart) / MINUTE_MS)),
    endMin: Math.min(1440, Math.ceil((end - dayStart) / MINUTE_MS)),
  };
}

/** Items rendered in the all-day lane of the week/day view. */
export function allDayItemsForDay(items: CalendarItem[], day: Date): CalendarItem[] {
  return itemsForDay(items, day).filter((item) => item.allDay || isMultiDay(item));
}

/** Two layout entries share time on the grid (display extents, not the raw times). */
function entriesOverlap(a: PositionedItem, b: PositionedItem): boolean {
  return a.startMin < b.endMin && b.startMin < a.endMin;
}

/**
 * Lays out the timed items of `day` side by side, the way Google Calendar
 * does. Items whose display blocks touch in time form a group; each gets the
 * first column that is free when it starts, and the group shares the day's
 * width between its columns. An item then widens to the right across columns
 * nothing overlapping occupies.
 *
 * No item is drawn over another one in its group, so a short appointment that
 * starts just before a long one keeps its own column instead of disappearing
 * under it. Overlap uses the display extent — a five-minute event takes the
 * height of thirty, and that is the height that must not be covered.
 */
export function layoutDay(items: CalendarItem[], day: Date): PositionedItem[] {
  const timed: PositionedItem[] = itemsForDay(items, day)
    .filter((item) => !item.allDay && !isMultiDay(item))
    .map((item) => {
      const { startMin, endMin } = minutesInDay(item, day);
      return {
        item,
        startMin,
        endMin: Math.max(endMin, startMin + 30),
        column: 0,
        columns: 1,
        span: 1,
      };
    })
    // Earlier first; at the same start the longer one takes the left column.
    .sort((a, b) => a.startMin - b.startMin || b.endMin - a.endMin);

  let group: PositionedItem[] = [];
  let groupEnd = -Infinity;
  let columnEnds: number[] = [];

  const closeGroup = () => {
    const columns = columnEnds.length;
    for (const entry of group) {
      entry.columns = columns;
      let span = 1;
      for (let next = entry.column + 1; next < columns; next += 1) {
        const blocked = group.some((other) => other.column === next && entriesOverlap(entry, other));
        if (blocked) break;
        span += 1;
      }
      entry.span = span;
    }
  };

  for (const entry of timed) {
    if (group.length > 0 && entry.startMin >= groupEnd) {
      closeGroup();
      group = [];
      columnEnds = [];
      groupEnd = -Infinity;
    }
    let column = columnEnds.findIndex((end) => end <= entry.startMin);
    if (column === -1) {
      column = columnEnds.length;
      columnEnds.push(entry.endMin);
    } else {
      columnEnds[column] = entry.endMin;
    }
    entry.column = column;
    group.push(entry);
    groupEnd = Math.max(groupEnd, entry.endMin);
  }
  if (group.length > 0) closeGroup();
  return timed;
}

/**
 * How far a block reaches past its own column, in columns. Google Calendar
 * cascades the same way: the next column's block covers the overhang while
 * both run, and the overhang is free width for the title the rest of the time.
 */
export const CASCADE_WIDTH = 1.7;

/**
 * Horizontal extent of a laid-out block, as fractions of the day's width.
 *
 * A block starts at its column's left edge. One that widened into free
 * columns (`span` > 1) covers exactly those; otherwise it reaches
 * `CASCADE_WIDTH` columns, never past the day's right edge — so the last
 * column ends at the edge and a lone event fills the day.
 */
export function eventBox(entry: Pick<PositionedItem, 'column' | 'columns' | 'span'>): {
  left: number;
  width: number;
} {
  if (entry.columns <= 1) return { left: 0, width: 1 };
  const share = 1 / entry.columns;
  const left = entry.column * share;
  const room = 1 - left;
  const reach = entry.span > 1 ? entry.span * share : CASCADE_WIDTH * share;
  return { left, width: Math.min(reach, room) };
}

// ---------------------------------------------------------------------------
// Formatting
// ---------------------------------------------------------------------------

/**
 * Weekday name of `day` in the UI locale. Every calendar header goes through
 * here, so the week grid cannot drift back to a hard-coded language while the
 * month grid follows the UI.
 */
export function formatWeekday(
  day: Date,
  locale: string,
  width: 'short' | 'narrow' = 'short',
): string {
  return new Intl.DateTimeFormat(locale, { weekday: width }).format(day);
}

/** Monday-first weekday names in the UI locale, for column headers. */
export function weekdayLabels(locale: string, width: 'short' | 'narrow' = 'short'): string[] {
  // 2024-01-01 is a Monday.
  return Array.from({ length: 7 }, (_, index) =>
    formatWeekday(new Date(2024, 0, 1 + index), locale, width),
  );
}

export function formatTime(date: Date): string {
  return d(date, 'time');
}

export function formatMonthYear(date: Date): string {
  return date.toLocaleDateString(currentLocale(), { month: 'long', year: 'numeric' });
}

export function formatDayLong(date: Date): string {
  return d(date, 'long');
}

export function formatWeekRange(anchor: Date): string {
  // weekDays always yields exactly the 7 days of the anchor's week.
  const [first, , , , , , last] = weekDays(anchor);
  if (!first || !last) {
    return '';
  }
  if (first.getMonth() === last.getMonth()) {
    return t('calendar.range.weekSameMonth', {
      first: first.getDate(),
      last: last.getDate(),
      monthYear: formatMonthYear(first),
    });
  }
  const firstStr = first.toLocaleDateString(currentLocale(), {
    day: 'numeric',
    month: 'short',
    year: first.getFullYear() === last.getFullYear() ? undefined : 'numeric',
  });
  const lastStr = last.toLocaleDateString(currentLocale(), {
    day: 'numeric',
    month: 'short',
    year: 'numeric',
  });
  return `${firstStr} – ${lastStr}`;
}

export function formatItemRange(item: CalendarItem): string {
  const inclusiveEnd = new Date(item.end.getTime() - 1);
  if (item.allDay) {
    if (isSameDay(item.start, inclusiveEnd)) {
      return t('calendar.range.allDaySingle', { day: formatDayLong(item.start) });
    }
    const start = item.start.toLocaleDateString(currentLocale(), { day: 'numeric', month: 'long' });
    return t('calendar.range.allDayMulti', { start, end: formatDayLong(inclusiveEnd) });
  }
  if (isSameDay(item.start, inclusiveEnd)) {
    return t('calendar.range.sameDay', {
      day: formatDayLong(item.start),
      start: formatTime(item.start),
      end: formatTime(item.end),
    });
  }
  return t('calendar.range.span', {
    start: t('calendar.range.dayTime', {
      day: formatDayLong(item.start),
      time: formatTime(item.start),
    }),
    end: t('calendar.range.dayTime', {
      day: formatDayLong(item.end),
      time: formatTime(item.end),
    }),
  });
}

// ---------------------------------------------------------------------------
// Editor drafts
// ---------------------------------------------------------------------------

/** Form state for the create/edit dialog. */
export interface CalendarEventDraft {
  /** Set when editing an existing local event. */
  id: string | null;
  expectedUpdatedAt?: string | null;
  title: string;
  location: string;
  description: string;
  allDay: boolean;
  start: Date;
  end: Date;
  /** Comma/semicolon separated e-mail addresses. */
  attendees: string;
  sendInvites: boolean;
  /** The description is formatted text the editor shows but cannot keep. */
  descriptionLocked?: boolean;
  /** The edit applies to one occurrence of a series. */
  occurrence?: boolean;
  /** The provider mails the event's attendees about a change. */
  notifiesAttendees?: boolean;
  /** Stored reminders in minutes before the start. */
  reminders?: number[];
  /** The provider accepts changes to this event (Google needs write access first). */
  source?: string | null;
}

/** A fresh one-hour draft starting at `at`. */
export function emptyDraft(at: Date): CalendarEventDraft {
  return {
    id: null,
    title: '',
    location: '',
    description: '',
    allDay: false,
    start: new Date(at),
    end: new Date(at.getTime() + DEFAULT_DURATION_MS),
    attendees: '',
    sendInvites: false,
  };
}

export function draftFromItem(item: CalendarItem): CalendarEventDraft {
  return {
    id: item.kind === 'event' ? item.id : null,
    expectedUpdatedAt: item.kind === 'event' ? item.updatedAt ?? null : null,
    // The placeholder is display only: saved back, it would become the title.
    title: item.editorTitle ?? item.title,
    location: item.location ?? '',
    description: item.editorDescription ?? item.description ?? '',
    allDay: item.allDay,
    start: new Date(item.start),
    end: new Date(item.end),
    attendees: item.attendees.join(', '),
    sendInvites: false,
    descriptionLocked: item.richDescription === true,
    occurrence: item.occurrence === true,
    notifiesAttendees: providerNotifiesAttendees(item),
    reminders: item.reminders ?? [],
    source: item.source,
  };
}

/** Exchange mails a meeting's attendees when its organizer changes or deletes it. */
export function providerNotifiesAttendees(item: Pick<CalendarItem, 'source' | 'attendees'>): boolean {
  return item.source === 'outlook' && item.attendees.length > 0;
}

/** The delete question's body for `item`: what else the deletion reaches. */
export function deleteConfirmKey(item: Pick<CalendarItem, 'source' | 'attendees' | 'occurrence'>): string {
  if (item.source === 'outlook') {
    const notifies = providerNotifiesAttendees(item);
    if (item.occurrence) {
      return notifies ? 'calendar.event.deleteConfirmOccurrenceAttendees' : 'calendar.event.deleteConfirmOccurrence';
    }
    return notifies ? 'calendar.event.deleteConfirmAttendees' : 'calendar.event.deleteConfirmRemote';
  }
  return item.source === 'caldav' || item.source === 'google' ? 'calendar.event.deleteConfirmRemote' : 'calendar.event.deleteConfirmBody';
}

/** Value for an `<input type="datetime-local">`, in local time. */
export function toDateTimeLocalInput(date: Date): string {
  const pad = (value: number) => String(value).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
}
