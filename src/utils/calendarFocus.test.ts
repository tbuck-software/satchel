import { describe, expect, it } from 'vitest';
import { focusedItem } from './calendarFocus';
import { itemFromEvent, itemFromInvite } from './calendarGrid';
import type { BackendCalendarEvent, BackendCalendarInvite } from '@/services/backend';

const invite = {
  id: 'inv-1', account_id: 'a', uid: 'u', summary: 'Standup', starts_at: '2026-12-01T10:00:00Z',
  ends_at: '2026-12-01T11:00:00Z', all_day: 0, rsvp_status: 'accepted', cancelled: 0,
} as unknown as BackendCalendarInvite;

function eventRow(id: string, starts: string): BackendCalendarEvent {
  return {
    id, account_id: 'a', uid: 'u', title: 'Standup', starts_at: starts, ends_at: starts, all_day: 0,
    attendees_json: '[]', source: 'caldav', recurrence_instance: 1,
  } as unknown as BackendCalendarEvent;
}

describe('the item a reminder opens', () => {
  it('splits an imported series invitation into its id and the occurrence day', () => {
    const items = [itemFromInvite(invite)!];
    const found = focusedItem(items, 'inv-1#occ:2026-12-08T10:00:00Z', '2026-12-08T10:00:00Z')!;
    expect(found.item.id).toBe('inv-1');
    expect(found.day.toISOString()).toBe('2026-12-08T10:00:00.000Z');
  });

  it('finds the occurrence of a series by its own id and shows the item where it is', () => {
    const items = [itemFromEvent(eventRow('s#occ:2026-12-08T10:00:00Z', '2026-12-08T12:00:00Z'))];
    const found = focusedItem(items, 's#occ:2026-12-08T10:00:00Z', '2026-12-08T12:00:00Z')!;
    expect(found.day).toEqual(found.item.start);
  });

  it('finds nothing for an id the grid does not hold', () => {
    expect(focusedItem([itemFromInvite(invite)!], 'other#occ:2026-12-08T10:00:00Z', null)).toBeNull();
  });
});
