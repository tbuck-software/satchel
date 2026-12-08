import type { CalendarItem } from '@/utils/calendarGrid';
import { parseCalendarBoundary } from '@/utils/calendarGrid';

const OCCURRENCE = '#occ:';

/**
 * The item a reminder names and the day to show. A series' occurrence has an
 * item of its own; an imported invitation is one item, so its id is the part
 * before the occurrence and the day comes from the occurrence's displayed start.
 */
export function focusedItem(
  items: CalendarItem[],
  id: string,
  startsAt: string | null,
): { item: CalendarItem; day: Date } | null {
  const base = id.includes(OCCURRENCE) ? id.slice(0, id.indexOf(OCCURRENCE)) : id;
  const item = items.find((entry) => entry.id === id)
    ?? items.find((entry) => entry.kind === 'invite' && entry.id === base)
    ?? items.find((entry) => entry.id.startsWith(`${id}${OCCURRENCE}`));
  if (!item) return null;
  const shown = startsAt ? parseCalendarBoundary(startsAt, startsAt.length === 10) : null;
  const day = shown && Number.isFinite(shown.getTime()) && item.kind === 'invite' ? shown : item.start;
  return { item, day };
}
