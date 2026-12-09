// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { useCalendarUiStore } from '@/stores/calendarUi';
import { useToast } from '@/composables/useToast';
import * as backend from '@/services/backend/reminders';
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

  const refused = (starts_at: string) => ({
    event_id: 'ev-2', title: 'Review', starts_at, all_day: false, minutes: 10, in_app_only: true,
    keys: [{ log_id: 'a', occurrence_at: starts_at, minutes: 10 }],
  });
  const visibility = (state: DocumentVisibilityState) =>
    vi.spyOn(document, 'visibilityState', 'get').mockReturnValue(state);

  it('keeps a reminder the system refused on screen and confirms it was shown', () => {
    const confirm = vi.spyOn(backend, 'backendConfirmCalendarReminderShown').mockResolvedValue();
    visibility('visible');
    const reminder = refused('2026-12-08T11:00:00Z');
    showCalendarReminder(reminder, vi.fn());
    expect(useToast().state.toasts.at(-1)!.timeout).toBe(0);
    expect(confirm).toHaveBeenCalledWith(reminder.keys);
  });

  it('does not count a hidden window as shown, and toasts a repeat only once', () => {
    const confirm = vi.spyOn(backend, 'backendConfirmCalendarReminderShown').mockResolvedValue();
    confirm.mockClear();
    const shown = visibility('hidden');
    const reminder = refused('2026-12-08T12:00:00Z');
    const before = useToast().state.toasts.length;
    showCalendarReminder(reminder, vi.fn());
    expect(confirm).not.toHaveBeenCalled();

    shown.mockReturnValue('visible');
    showCalendarReminder(reminder, vi.fn());
    expect(confirm).toHaveBeenCalledOnce();
    expect(useToast().state.toasts).toHaveLength(before + 1);
  });
});
