import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  backendImportIcs,
  backendListCalendarEvents,
  backendListCalendarSources,
  backendListInvites,
  backendSyncGoogleCalendar,
  backendSyncGroupware,
  backendSyncOutlookCalendar,
} from '@/services/backend';
import { useInvitesStore } from './invites';

vi.mock('@/services/backend', () => ({
  backendCommandsAvailable: vi.fn(() => true),
  backendSupportsNativeCommands: vi.fn(() => true),
  backendImportIcs: vi.fn(),
  backendListInvites: vi.fn(),
  backendListCalendarEvents: vi.fn(),
  backendListCalendarSources: vi.fn(),
  backendSyncGoogleCalendar: vi.fn(),
  backendSyncOutlookCalendar: vi.fn(),
  backendSyncGroupware: vi.fn(),
}));

const importMock = vi.mocked(backendImportIcs);
const listInvitesMock = vi.mocked(backendListInvites);
const listEventsMock = vi.mocked(backendListCalendarEvents);
const listSourcesMock = vi.mocked(backendListCalendarSources);

describe('invites store', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    listInvitesMock.mockResolvedValue([]);
    listEventsMock.mockResolvedValue([]);
    listSourcesMock.mockResolvedValue([]);
  });

  it('imports a calendar file and reloads the local mirror', async () => {
    const invite = {
      id: 'invite-1',
      account_id: 'account-1',
      uid: 'uid-1',
      all_day: 0,
      rsvp_status: 'needs-action',
      raw_ics: 'BEGIN:VCALENDAR',
      created_at: '2026-08-30T00:00:00Z',
      updated_at: '2026-08-30T00:00:00Z',
      summary: 'Planning',
    } as never;
    importMock.mockResolvedValue(invite);
    listInvitesMock.mockResolvedValue([invite]);

    const invites = useInvitesStore();
    const result = await invites.importIcs({ raw: 'BEGIN:VCALENDAR', sourceFilename: 'plan.ics' });

    expect(result).toBe(invite);
    expect(importMock).toHaveBeenCalledWith({ raw: 'BEGIN:VCALENDAR', sourceFilename: 'plan.ics' });
    expect(listInvitesMock).toHaveBeenCalledOnce();
    expect(listEventsMock).toHaveBeenCalledOnce();
    expect(listSourcesMock).toHaveBeenCalledOnce();
    expect(invites.items).toEqual([invite]);
  });

  it('exposes read errors without rejecting and keeps the previous complete snapshot', async () => {
    const invites = useInvitesStore();
    const error = new Error('Local calendar unavailable');
    listEventsMock.mockRejectedValueOnce(error);

    await expect(invites.load()).resolves.toBeUndefined();
    expect(invites.loadError?.cause).toBe(error);
    expect(invites.loaded).toBe(false);

    const cachedEvent = { id: 'existing-event' } as never;
    listEventsMock.mockResolvedValueOnce([cachedEvent]);
    await invites.load();
    expect(invites.loadError).toBeNull();
    expect(invites.loaded).toBe(true);

    listSourcesMock.mockRejectedValueOnce(error);
    await invites.load();
    expect(invites.loadError?.cause).toBe(error);
    expect(invites.loaded).toBe(true);
    expect(invites.events).toEqual([cachedEvent]);
  });

  it('does not turn a successful calendar import into a failed import when reloading fails', async () => {
    const invites = useInvitesStore();
    const imported = { id: 'imported-invite' } as never;
    const error = new Error('Local calendar unavailable');
    importMock.mockResolvedValueOnce(imported);
    listEventsMock.mockRejectedValueOnce(error);

    await expect(invites.importIcs({ raw: 'BEGIN:VCALENDAR', sourceFilename: 'event.ics' })).resolves.toBe(imported);
    expect(invites.loadError?.cause).toBe(error);
  });

  it('syncs Outlook calendars beside Google and CalDAV and reports each failure once', async () => {
    vi.mocked(backendSyncGoogleCalendar).mockResolvedValue({ accounts_checked: 0, events_synced: 0, errors: [] });
    vi.mocked(backendSyncOutlookCalendar).mockResolvedValue({
      accounts_checked: 1,
      events_synced: 3,
      errors: ['{"key":"backend.errors.outlookCalendarSyncFailed","params":{"account":"a@example.test"}}'],
    });
    vi.mocked(backendSyncGroupware).mockRejectedValue(new Error('offline'));

    const errors = await useInvitesStore().syncRemote();

    expect(backendSyncOutlookCalendar).toHaveBeenCalledOnce();
    expect(errors).toHaveLength(2);
    expect(String(errors[0])).toContain('outlookCalendarSyncFailed');
    // An account was checked, so the mirror is read again.
    expect(listEventsMock).toHaveBeenCalledOnce();
  });
});
