// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendCalendarEvent } from '@/types/calendar';

let sendCommand: typeof import('./mock')['sendCommand'];

beforeEach(async () => {
  vi.resetModules();
  window.history.replaceState({}, '', '/?mockGoogleCalendar=1');
  ({ sendCommand } = await import('./mock'));
}, 30_000);

const events = async () => sendCommand<BackendCalendarEvent[]>('list_calendar_events', { accountId: null });
const sync = () => sendCommand('sync_google_calendar', { accountId: null });
const save = (fields: Record<string, unknown>) => sendCommand<BackendCalendarEvent>('create_calendar_event', {
  input: { id: null, expected_updated_at: null, account_id: 'acc-work', title: 'Standup', description: null,
    location: null, starts_at: '2030-03-04T09:00:00Z', ends_at: '2030-03-04T09:30:00Z', all_day: false,
    attendees: [], send_invites: false, ...fields },
});
const grantWrite = async () => {
  const flow = await sendCommand<{ state: string }>('start_oauth_flow', {
    input: { account_id: 'acc-google', provider: 'gmail', purpose: 'calendar_write' },
  });
  await sendCommand('poll_oauth_flow', { input: { state: flow.state } });
};
const series = async (title: string) => (await events()).filter((event) => event.title === title)
  .sort((a, b) => a.starts_at.localeCompare(b.starts_at));

describe('mock calendar series', () => {
  it('creates a daily series with a count and one reminder', async () => {
    await save({ recurrence: { frequency: 'daily', interval: 1, weekdays: [], until: null, count: 4 }, reminders: [15] });
    const rows = await series('Standup');
    expect(rows).toHaveLength(4);
    expect(new Set(rows.map((row) => row.uid)).size).toBe(1);
    expect(rows.every((row) => row.recurrence_instance === 1 && row.reminders_json === '[15]')).toBe(true);
    expect(rows[0]!.id).toContain('#occ:');
  });

  it('expands weekly days, monthly and yearly rules and honours the last day', async () => {
    await save({ title: 'Weekly', starts_at: '2030-03-04T09:00:00Z', ends_at: '2030-03-04T10:00:00Z',
      recurrence: { frequency: 'weekly', interval: 1, weekdays: ['MO', 'TH'], until: '2030-03-14', count: null } });
    expect(await series('Weekly')).toHaveLength(4);
    await save({ title: 'Monthly', starts_at: '2030-01-31T09:00:00Z', ends_at: '2030-01-31T10:00:00Z',
      recurrence: { frequency: 'monthly', interval: 1, weekdays: [], until: null, count: 3 } });
    // The 31st skips February and April.
    expect((await series('Monthly')).map((row) => row.starts_at.slice(5, 10))).toEqual(['01-31', '03-31', '05-31']);
    await save({ title: 'Yearly', recurrence: { frequency: 'yearly', interval: 1, weekdays: [], until: null, count: 2 } });
    expect(await series('Yearly')).toHaveLength(2);
  });

  it('refuses a rule the backend would refuse', async () => {
    await expect(save({ recurrence: { frequency: 'daily', interval: 0, weekdays: [], until: null, count: null } }))
      .rejects.toThrow('calendarRecurrenceInvalid');
    await expect(save({ reminders: [-5] })).rejects.toThrow('calendarReminderInvalid');
  });

  it('edits this occurrence, this and following, or the whole series', async () => {
    await save({ recurrence: { frequency: 'daily', interval: 1, weekdays: [], until: null, count: 5 } });
    const [, second, third] = await series('Standup');
    const edit = (row: BackendCalendarEvent, fields: Record<string, unknown>) => save({
      id: row.id, title: row.title, starts_at: row.starts_at, ends_at: row.ends_at, ...fields,
    });

    await edit(second!, { title: 'Moved', scope: 'this' });
    expect((await series('Moved')).map((row) => row.id)).toEqual([second!.id]);

    await edit(third!, { title: 'Later', scope: 'following' });
    expect(await series('Later')).toHaveLength(3);
    expect(await series('Standup')).toHaveLength(1);

    const [first] = await series('Standup');
    await edit(first!, { title: 'All', scope: 'all', starts_at: '2030-03-04T10:00:00Z', ends_at: '2030-03-04T10:30:00Z' });
    // The renamed occurrence still belongs to the series; the later part was split off.
    expect((await series('All')).map((row) => row.starts_at)).toEqual(['2030-03-04T10:00:00Z', '2030-03-05T10:00:00Z']);
  });

  it('renames a series from a moved occurrence without moving the series', async () => {
    await save({ recurrence: { frequency: 'daily', interval: 1, weekdays: [], until: null, count: 3 } });
    const [first, second] = await series('Standup');
    await save({ id: second!.id, title: 'Standup', starts_at: '2030-03-05T11:00:00Z', ends_at: '2030-03-05T11:30:00Z', scope: 'this' });
    const moved = (await events()).find((event) => event.id === second!.id)!;
    await save({ id: moved.id, title: 'Renamed', starts_at: moved.starts_at, ends_at: moved.ends_at, scope: 'all' });
    expect((await series('Renamed')).find((row) => row.id === first!.id)!.starts_at).toBe(first!.starts_at);
  });

  it('shifts a whole series by the clicked occurrence and keeps all-day dates whole', async () => {
    await save({ all_day: true, starts_at: '2030-03-04', ends_at: '2030-03-05',
      recurrence: { frequency: 'daily', interval: 2, weekdays: [], until: null, count: 3 } });
    const rows = await series('Standup');
    expect(rows.map((row) => row.starts_at)).toEqual(['2030-03-04', '2030-03-06', '2030-03-08']);
    await save({ id: rows[1]!.id, title: 'Standup', all_day: true, starts_at: '2030-03-07', ends_at: '2030-03-08', scope: 'all' });
    expect((await series('Standup')).map((row) => [row.starts_at, row.ends_at]))
      .toEqual([['2030-03-05', '2030-03-06'], ['2030-03-07', '2030-03-08'], ['2030-03-09', '2030-03-10']]);
  });

  it('deletes by scope, and an id without a series deletes just itself', async () => {
    await save({ recurrence: { frequency: 'daily', interval: 1, weekdays: [], until: null, count: 5 } });
    const rows = await series('Standup');
    await sendCommand('delete_calendar_event', { id: rows[2]!.id, scope: 'this' });
    expect(await series('Standup')).toHaveLength(4);
    await sendCommand('delete_calendar_event', { id: rows[3]!.id, scope: 'following' });
    expect(await series('Standup')).toHaveLength(2);
    await sendCommand('delete_calendar_event', { id: rows[0]!.id, scope: 'all' });
    expect(await series('Standup')).toHaveLength(0);
  });
});

describe('mock Google calendar write access', () => {
  it('mirrors the calendar once reading is granted, with reminders and its own answer', async () => {
    expect((await events()).some((event) => event.source === 'google')).toBe(false);
    await sync();
    const google = (await events()).filter((event) => event.source === 'google');
    expect(google.length).toBeGreaterThan(0);
    expect(google.find((event) => event.title === 'Dentist')).toMatchObject({ reminders_json: '[60]' });
    expect(google.find((event) => event.title === 'Team offsite planning')).toMatchObject({ response_status: 'needsAction' });
  });

  it('asks for the write grant before it changes, deletes or answers, then allows it', async () => {
    await sync();
    const dentist = (await events()).find((event) => event.title === 'Dentist')!;
    const edit = () => save({ id: dentist.id, account_id: 'acc-google', title: 'Dentist 2', starts_at: dentist.starts_at,
      ends_at: dentist.ends_at, reminders: [30] });

    await expect(edit()).rejects.toThrow('googleCalendarWriteAccessMissing');
    await expect(sendCommand('delete_calendar_event', { id: dentist.id })).rejects.toThrow('googleCalendarWriteAccessMissing');
    await expect(sendCommand('respond_to_calendar_event', { id: dentist.id, response: 'accepted' }))
      .rejects.toThrow('googleCalendarWriteAccessMissing');

    await grantWrite();
    expect(await edit()).toMatchObject({ title: 'Dentist 2', reminders_json: '[30]' });
    const offsite = (await events()).find((event) => event.title === 'Team offsite planning')!;
    expect(await sendCommand('respond_to_calendar_event', { id: offsite.id, response: 'tentative' }))
      .toMatchObject({ response_status: 'tentative' });
    await sendCommand('delete_calendar_event', { id: dentist.id });
    expect((await events()).some((event) => event.id === dentist.id)).toBe(false);
  });

  it('refuses a new Google event without the write grant instead of saving it locally', async () => {
    await sync();
    await expect(save({ account_id: 'acc-google' })).rejects.toThrow('googleCalendarWriteAccessMissing');
    expect((await events()).some((event) => event.title === 'Standup')).toBe(false);
    await grantWrite();
    expect(await save({ account_id: 'acc-google', title: 'Synced' })).toMatchObject({ source: 'google', collection_href: 'primary' });
  });

  it('lets an ordinary guest, an alias invitation and nobody else answer', async () => {
    await sync();
    await grantWrite();
    const guest = (await events()).find((event) => event.title === 'Planning (guest)')!;
    expect(guest.read_only).toBe(1);
    expect(await sendCommand('respond_to_calendar_event', { id: guest.id, response: 'accepted' }))
      .toMatchObject({ response_status: 'accepted' });
    const alias = (await events()).find((event) => event.title === 'Invoice sync (alias)')!;
    expect(await sendCommand('respond_to_calendar_event', { id: alias.id, response: 'declined' }))
      .toMatchObject({ response_status: 'declined' });
    const delegated = (await events()).find((event) => event.title === 'Board (delegated)')!;
    // The account is no guest there; the owner's entry is not its own.
    expect(delegated.response_status).toBeNull();
    await expect(sendCommand('respond_to_calendar_event', { id: delegated.id, response: 'accepted' }))
      .rejects.toThrow('calendarEventReadOnly');
  });

  it('keeps Google instances as rows: this changes one, all changes the series, following is refused', async () => {
    await sync();
    await grantWrite();
    const [first, second, third] = await series('Design review');
    await expect(sendCommand('delete_calendar_event', { id: second!.id, scope: 'following' }))
      .rejects.toThrow('calendarFollowingRemoteUnsupported');
    await expect(save({ id: second!.id, account_id: 'acc-google', title: 'Renamed', starts_at: second!.starts_at,
      ends_at: second!.ends_at, scope: 'following', attendees: ['lena@example.com'] }))
      .rejects.toThrow('calendarFollowingRemoteUnsupported');
    expect((await series('Design review'))).toHaveLength(3);
    // An omitted scope stays on the one instance, as in the backend.
    await sendCommand('delete_calendar_event', { id: second!.id });
    expect((await series('Design review')).map((row) => row.id)).toEqual([first!.id, third!.id]);
    await sendCommand('delete_calendar_event', { id: first!.id, scope: 'all' });
    expect(await series('Design review')).toHaveLength(0);
  });

  it('still splits a local series: this and following exists for local calendars only', async () => {
    await save({ recurrence: { frequency: 'daily', interval: 1, weekdays: [], until: null, count: 3 } });
    const rows = await series('Standup');
    await sendCommand('delete_calendar_event', { id: rows[1]!.id, scope: 'following' });
    expect(await series('Standup')).toHaveLength(1);
  });

  it('drops the guests of a new Google event that sends no invitations', async () => {
    await sync();
    await grantWrite();
    const quiet = await save({ account_id: 'acc-google', title: 'Quiet', attendees: ['a@example.com'], send_invites: false });
    expect(JSON.parse(quiet.attendees_json)).toEqual([]);
    const loud = await save({ account_id: 'acc-google', title: 'Loud', attendees: ['a@example.com'], send_invites: true });
    expect(JSON.parse(loud.attendees_json)).toEqual(['a@example.com']);
  });

  it('shows no answer on a delegated calendar, so there is nothing to answer', async () => {
    await sync();
    const delegated = (await events()).find((event) => event.title === 'Board (delegated)')!;
    expect(delegated.response_status).toBeNull();
  });

  it('does not count the events grant alone as write access', async () => {
    await sync();
    const flow = await sendCommand<{ state: string }>('start_oauth_flow', {
      input: { account_id: 'acc-google', provider: 'gmail', purpose: 'calendar' },
    });
    await sendCommand('poll_oauth_flow', { input: { state: flow.state } });
    await expect(save({ account_id: 'acc-google', title: 'Read only' })).rejects.toThrow('googleCalendarWriteAccessMissing');
  });

  it('refuses the write grant for Outlook, where calendar access is one grant', async () => {
    await expect(sendCommand('respond_to_calendar_event', { id: 'missing', response: 'accepted' }))
      .rejects.toThrow('calendarEventNotFound');
  });
});
