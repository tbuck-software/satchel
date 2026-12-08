// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { useCalendarUiStore } from '@/stores/calendarUi';
import { useToast } from '@/composables/useToast';
import { openCalendarEvent, showCalendarReminder } from './calendarReminderToast';

beforeEach(() => {
  setActivePinia(createPinia());
});

describe('opening an event from a reminder', () => {
  it('focuses the event and goes to the calendar, for a notification click or the toast', () => {
    const open = vi.fn();
    openCalendarEvent('series#occ:2026-12-08T10:00:00Z', open);
    expect(useCalendarUiStore().focusEventId).toBe('series#occ:2026-12-08T10:00:00Z');
    expect(open).toHaveBeenCalledWith('calendar');
  });

  it('puts an action on the toast that opens the reminded event', () => {
    const open = vi.fn();
    showCalendarReminder(
      { event_id: 'ev-1', title: 'Standup', starts_at: '2026-12-08T10:00:00Z', all_day: false },
      open,
    );
    const toast = useToast().state.toasts.at(-1)!;
    toast.action!.handler();
    expect(useCalendarUiStore().focusEventId).toBe('ev-1');
    expect(open).toHaveBeenCalledWith('calendar');
  });
});
