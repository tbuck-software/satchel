// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { enableAutoUnmount, mount } from '@vue/test-utils';
import EventEditorDialog, { type EventEditorPayload } from './EventEditorDialog.vue';
import { draftFromItem, emptyDraft, itemFromEvent, toDateInput } from '@/utils/calendarGrid';

enableAutoUnmount(afterEach);
beforeEach(() => setActivePinia(createPinia()));

describe('all-day date-only boundary', () => {
  // Run this suite under TZ=America/Los_Angeles and TZ=Europe/Berlin too.
  for (const day of ['2026-03-08', '2026-03-29', '2026-10-25', '2026-11-01']) {
    it(`saves ${day} with an exclusive date end, without timezone conversion`, async () => {
      const draft = { ...emptyDraft(new Date(`${day}T00:00`)), allDay: true, title: 'Holiday' };
      const view = mount(EventEditorDialog, { props: { draft, saving: false }, global: { stubs: { Teleport: true } } });
      const dates = view.findAll('input[type="date"]');
      await dates[0]!.setValue(day);
      await dates[1]!.setValue(day);
      await view.find('.event-editor__actions .app-button--primary').trigger('click');
      const payload = view.emitted('save')![0]![0] as EventEditorPayload;
      expect(payload.startsAt).toBe(day);
      const next = new Date(`${day}T00:00`);
      next.setDate(next.getDate() + 1);
      expect(payload.endsAt).toBe(toDateInput(next));
    });
  }

  it('round-trips an existing UTC-midnight mirror as local calendar dates', async () => {
    const item = itemFromEvent({ id: 'event', uid: 'uid', account_id: 'a', title: 'Holiday',
      starts_at: '2026-03-28T00:00:00Z', ends_at: '2026-03-31T00:00:00Z', all_day: 1,
      attendees_json: '["guest@example.com"]', source: 'caldav', collection_href: null,
      description: '  <p>Agenda</p>  ', location: null, created_at: '', updated_at: 'revision-1' });
    const view = mount(EventEditorDialog, { props: { draft: draftFromItem(item), saving: false }, global: { stubs: { Teleport: true } } });
    const dates = view.findAll('input[type="date"]');
    expect((dates[0]!.element as HTMLInputElement).value).toBe('2026-03-28');
    expect((dates[1]!.element as HTMLInputElement).value).toBe('2026-03-30');
    await view.find('input').setValue('Updated holiday');
    await view.find('.event-editor__actions .app-button--primary').trigger('click');
    expect(view.emitted('save')![0]![0]).toMatchObject({ expectedUpdatedAt: 'revision-1', title: 'Updated holiday', description: '  <p>Agenda</p>  ', startsAt: '2026-03-28', endsAt: '2026-03-31', attendees: ['guest@example.com'], sendInvites: false });
  });
  it('reuses the open dialog for an all-day draft without parsing its dates as UTC', async () => {
    const view = mount(EventEditorDialog, { props: { draft: emptyDraft(new Date('2026-03-28T10:00')), saving: false }, global: { stubs: { Teleport: true } } });
    await view.setProps({ draft: { ...emptyDraft(new Date('2026-03-28T00:00')), allDay: true, title: 'Holiday', end: new Date('2026-03-31T00:00') } });
    const dates = view.findAll('input[type="date"]');
    expect((dates[0]!.element as HTMLInputElement).value).toBe('2026-03-28');
    expect((dates[1]!.element as HTMLInputElement).value).toBe('2026-03-30');
  });

  it('keeps timed events as instants', async () => {
    const draft = { ...emptyDraft(new Date('2026-03-28T10:00:37.123')), id: 'event', title: 'Call' };
    const view = mount(EventEditorDialog, { props: { draft, saving: false }, global: { stubs: { Teleport: true } } });
    await view.find('.event-editor__actions .app-button--primary').trigger('click');
    expect(view.emitted('save')![0]![0]).toMatchObject({ startsAt: draft.start.toISOString(), endsAt: draft.end.toISOString(), allDay: false });
  });

  it('includes a partially occupied final day when switching an overnight event to all-day', async () => {
    const draft = { ...emptyDraft(new Date(2026, 2, 28, 23)), title: 'Overnight', end: new Date(2026, 2, 29, 1) };
    const view = mount(EventEditorDialog, { props: { draft, saving: false }, global: { stubs: { Teleport: true } } });
    await view.get('input[role="switch"]').setValue(true);
    const dates = view.findAll('input[type="date"]');
    expect((dates[0]!.element as HTMLInputElement).value).toBe('2026-03-28');
    expect((dates[1]!.element as HTMLInputElement).value).toBe('2026-03-29');
    await view.find('.event-editor__actions .app-button--primary').trigger('click');
    expect(view.emitted('save')![0]![0]).toMatchObject({ startsAt: '2026-03-28', endsAt: '2026-03-30', allDay: true });
  });

});

describe('Outlook events', () => {
  const outlookEvent = (fields: Record<string, unknown> = {}) => itemFromEvent({
    id: 'outlook-event-1', uid: 'uid', account_id: 'outlook', title: 'Weekly sync',
    starts_at: '2026-07-14T14:00:00Z', ends_at: '2026-07-14T15:00:00Z', all_day: 0,
    attendees_json: '["alice@example.test"]', source: 'outlook', collection_href: 'cal-main',
    description: 'Join: Microsoft Teams', location: null, created_at: '', updated_at: 'revision-1',
    read_only: 0, recurrence_instance: 1, rich_description: 1, ...fields,
  });
  const open = (draft: ReturnType<typeof draftFromItem>, guestsNeedInvites = false) => mount(EventEditorDialog, {
    props: { draft, saving: false, guestsNeedInvites }, global: { stubs: { Teleport: true } },
  });

  it('keeps a formatted description as Outlook has it and says why', async () => {
    const view = open(draftFromItem(outlookEvent()));
    const description = view.get('textarea');
    expect(description.attributes('disabled')).toBeDefined();
    expect(view.text()).toContain('This description is formatted in Outlook');
    await view.find('input').setValue('Weekly sync (moved)');
    await view.find('.event-editor__actions .app-button--primary').trigger('click');
    expect(view.emitted('save')![0]![0]).toMatchObject({ title: 'Weekly sync (moved)', description: 'Join: Microsoft Teams' });
  });

  it('says an edit reaches one occurrence and the attendees', () => {
    const view = open(draftFromItem(outlookEvent({ rich_description: 0 })));
    expect(view.get('textarea').attributes('disabled')).toBeUndefined();
    expect(view.text()).toContain('On saving you choose which occurrences change.');
    expect(view.text()).toContain('Attendees will be notified of your changes.');
  });

  it('warns that guests of a new Outlook event need invitations', async () => {
    const view = open({ ...emptyDraft(new Date('2026-07-14T10:00')), title: 'Lunch' }, true);
    const hint = 'Guests are only saved with invitations on.';
    expect(view.text()).not.toContain(hint);
    const inputs = view.findAll('input');
    const guests = inputs.find((input) => input.attributes('placeholder')?.includes('@'))
      ?? inputs[inputs.length - 2]!;
    await guests.setValue('bob@example.test');
    expect(view.text()).toContain(hint);
    // The last switch is "Send invitations"; the first is "All day".
    const switches = view.findAll('input[role="switch"]');
    await switches[switches.length - 1]!.setValue(true);
    expect(view.text()).not.toContain(hint);
  });

  it('does not warn for calendars that keep guests without invitations', async () => {
    const view = open({ ...emptyDraft(new Date('2026-07-14T10:00')), title: 'Lunch', attendees: 'bob@example.test' }, false);
    expect(view.text()).not.toContain('Guests are only saved with invitations on.');
  });
});

describe('untitled events', () => {
  for (const source of ['outlook', 'caldav']) {
    it(`open ${source} events with an empty title, not the placeholder`, async () => {
      const item = itemFromEvent({ id: 'event', uid: 'uid', account_id: 'a', title: '',
        starts_at: '2026-07-14T14:00:00Z', ends_at: '2026-07-14T15:00:00Z', all_day: 0,
        attendees_json: '[]', source, collection_href: null, description: null, location: null,
        created_at: '', updated_at: 'revision-1' });
      expect(item.title).toBe('(No title)');
      const draft = draftFromItem(item);
      expect(draft.title).toBe('');
      const view = mount(EventEditorDialog, { props: { draft, saving: false }, global: { stubs: { Teleport: true } } });
      expect((view.find('input').element as HTMLInputElement).value).toBe('');
      // Only the time changes: the title is required, never "(No title)".
      await view.find('.event-editor__actions .app-button--primary').trigger('click');
      expect(view.emitted('save')).toBeUndefined();
      expect(view.get('[role="alert"]').text()).toBeTruthy();
    });
  }
});

describe('reminders and recurrence', () => {
  // The default reminder is persisted; one test's choice must not seed the next.
  beforeEach(() => localStorage.clear());
  const mountEditor = (draft: ReturnType<typeof emptyDraft>) =>
    mount(EventEditorDialog, { props: { draft, saving: false }, global: { stubs: { Teleport: true } } });
  const submit = async (view: ReturnType<typeof mountEditor>) => {
    await view.find('.event-editor__actions .app-button--primary').trigger('click');
    return view.emitted('save')?.[0]?.[0] as EventEditorPayload | undefined;
  };
  const stored = (reminders: number[]) => ({
    ...emptyDraft(new Date('2026-03-28T10:00')), id: 'event', title: 'Call', reminders,
  });

  it('sends no reminder and no repeat for a plain new event', async () => {
    const payload = await submit(mountEditor({ ...emptyDraft(new Date('2026-03-28T10:00')), title: 'Call' }));
    expect(payload).toMatchObject({ reminders: [], recurrence: null });
    expect(payload!.timeZone).toBe(Intl.DateTimeFormat().resolvedOptions().timeZone);
  });

  it('starts a new event with the default reminder', async () => {
    const { useCalendarDefaultsStore } = await import('@/stores/calendarDefaults');
    useCalendarDefaultsStore().defaultReminder = 30;
    const view = mountEditor({ ...emptyDraft(new Date('2026-03-28T10:00')), title: 'Call' });
    expect((view.get('[data-testid="reminder-choice"]').element as HTMLSelectElement).value).toBe('30');
    expect((await submit(view))!.reminders).toEqual([30]);
  });

  const addReminder = (view: ReturnType<typeof mountEditor>) =>
    view.get('[data-testid="reminder-add"]').trigger('click');
  const choices = (view: ReturnType<typeof mountEditor>) =>
    view.findAll<HTMLSelectElement>('[data-testid="reminder-choice"]');

  it('sends the picked lead time, a custom one converted to minutes', async () => {
    const view = mountEditor({ ...emptyDraft(new Date('2026-03-28T10:00')), title: 'Call' });
    await addReminder(view);
    await view.get('[data-testid="reminder-choice"]').setValue('1440');
    expect((await submit(view))!.reminders).toEqual([1440]);

    const custom = mountEditor({ ...emptyDraft(new Date('2026-03-28T10:00')), title: 'Call' });
    await addReminder(custom);
    await custom.get('[data-testid="reminder-choice"]').setValue('custom');
    await custom.get('[data-testid="reminder-amount"]').setValue('3');
    await custom.get('[data-testid="reminder-unit"]').setValue('hours');
    expect((await submit(custom))!.reminders).toEqual([180]);
  });

  it('refuses a custom lead time beyond four weeks', async () => {
    const view = mountEditor({ ...emptyDraft(new Date('2026-03-28T10:00')), title: 'Call' });
    await addReminder(view);
    await view.get('[data-testid="reminder-choice"]').setValue('custom');
    await view.get('[data-testid="reminder-amount"]').setValue('29');
    await view.get('[data-testid="reminder-unit"]').setValue('days');
    expect(await submit(view)).toBeUndefined();
    expect(view.find('[role="alert"]').exists()).toBe(true);
  });

  it('leaves the stored reminders alone until one is changed', async () => {
    const untouched = mountEditor(stored([10, 60]));
    expect(choices(untouched).map((select) => select.element.value)).toEqual(['10', '60']);
    expect((await submit(untouched))!.reminders).toBeNull();

    const changed = mountEditor(stored([10, 60]));
    await choices(changed)[1]!.setValue('1440');
    expect((await submit(changed))!.reminders).toEqual([10, 1440]);
  });

  it('adds and removes several reminders, sorted and without repeats', async () => {
    const view = mountEditor(stored([60]));
    await addReminder(view);
    await addReminder(view);
    expect(choices(view).map((select) => select.element.value)).toEqual(['60', '10', '1440']);
    await choices(view)[2]!.setValue('10');
    expect((await submit(view))!.reminders).toEqual([10, 60]);

    const emptied = mountEditor(stored([10]));
    await emptied.get('[data-testid="reminder-row"] button').trigger('click');
    expect((await submit(emptied))!.reminders).toEqual([]);
  });

  it('stops at five reminders', async () => {
    const view = mountEditor(stored([0, 5, 10, 15]));
    await addReminder(view);
    expect(choices(view)).toHaveLength(5);
    expect(view.find('[data-testid="reminder-add"]').exists()).toBe(false);
    expect(view.text()).toContain('An event can have up to 5 reminders.');
  });

  it('offers a single reminder for an Outlook calendar and says why', async () => {
    const existing = mountEditor({ ...stored([15]), source: 'outlook' });
    expect(existing.find('[data-testid="reminder-add"]').exists()).toBe(false);
    expect(existing.text()).toContain('Outlook keeps one reminder per event.');

    const view = mount(EventEditorDialog, {
      props: { draft: { ...emptyDraft(new Date('2026-03-28T10:00')), title: 'Call' }, saving: false, newEventReminderLimit: 1 },
      global: { stubs: { Teleport: true } },
    });
    await addReminder(view);
    expect(view.find('[data-testid="reminder-add"]').exists()).toBe(false);
  });

  it('sets an all-day reminder as days before at a time', async () => {
    const draft = { ...emptyDraft(new Date('2026-03-28T00:00')), allDay: true, title: 'Holiday' };
    const view = mountEditor(draft);
    await addReminder(view);
    // 09:00 the day before.
    expect(choices(view)[0]!.element.value).toBe('900');
    await choices(view)[0]!.setValue('custom');
    await view.get('[data-testid="reminder-days"]').setValue('2');
    await view.get('[data-testid="reminder-time"]').setValue('18:30');
    expect((await submit(view))!.reminders).toEqual([2 * 1440 - (18 * 60 + 30)]);
  });

  it('refuses a time after the start of an all-day event', async () => {
    const view = mountEditor({ ...emptyDraft(new Date('2026-03-28T00:00')), allDay: true, title: 'Holiday' });
    await addReminder(view);
    await choices(view)[0]!.setValue('custom');
    await view.get('[data-testid="reminder-days"]').setValue('0');
    await view.get('[data-testid="reminder-time"]').setValue('09:00');
    expect(await submit(view)).toBeUndefined();
    expect(view.find('[role="alert"]').exists()).toBe(true);
  });

  it('keeps the lead times when switching between timed and all-day', async () => {
    const view = mountEditor(stored([900]));
    await view.get('input[role="switch"]').setValue(true);
    expect(choices(view)[0]!.element.value).toBe('900');
    await view.get('input[role="switch"]').setValue(false);
    expect(view.get<HTMLInputElement>('[data-testid="reminder-amount"]').element.value).toBe('15');
    expect((await submit(view))!.reminders).toBeNull();
  });

  it('builds the rule of a new weekly series', async () => {
    const view = mountEditor({ ...emptyDraft(new Date('2026-03-28T10:00')), title: 'Standup' });
    await view.get('[data-testid="recurrence-frequency"]').setValue('weekly');
    await view.find('.weekdays input[value="MO"]').setValue(true);
    await view.find('.weekdays input[value="WE"]').setValue(true);
    await view.findAll('.recurrence select').at(-1)!.setValue('count');
    const numbers = view.findAll('input[type="number"]');
    await numbers.at(-1)!.setValue('8');
    expect((await submit(view))!.recurrence).toEqual({
      frequency: 'weekly', interval: 1, weekdays: ['MO', 'WE'], until: null, count: 8,
    });
  });

  it('refuses a series that ends before it starts', async () => {
    const view = mountEditor({ ...emptyDraft(new Date('2026-03-28T10:00')), title: 'Standup' });
    await view.get('[data-testid="recurrence-frequency"]').setValue('daily');
    await view.findAll('.recurrence select').at(-1)!.setValue('until');
    await view.find('input[type="date"]').setValue('2026-03-01');
    expect(await submit(view)).toBeUndefined();
    expect(view.get('[role="alert"]').text()).not.toBe('');
  });

  it('offers repeat rules for new events only', () => {
    expect(mountEditor(stored([])).find('[data-testid="recurrence-frequency"]').exists()).toBe(false);
  });

  it('offers the Google consent from the editor', async () => {
    const view = mount(EventEditorDialog, {
      props: { draft: stored([]), saving: false, writeAccessMissing: true },
      global: { stubs: { Teleport: true } },
    });
    await view.find('.banner .app-button').trigger('click');
    expect(view.emitted('grantWrite')).toHaveLength(1);
  });
});
