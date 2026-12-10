import { describe, expect, it } from 'vitest';
import { parseReminderDate, presetSuggestions, reminderSuggestions } from './reminderDate';
import { defaultReminderPresets } from './reminderPresets';

const now = new Date(2026, 7, 12, 10, 30, 0, 0);

describe('reminderDate', () => {
  it.each([
    ['morgen 9', new Date(2026, 7, 13, 9, 0)],
    ['tomorrow at 4pm', new Date(2026, 7, 13, 16, 0)],
    ['übermorgen um 14:30', new Date(2026, 7, 14, 14, 30)],
    ['next monday 8', new Date(2026, 7, 17, 8, 0)],
    ['in 3 hours', new Date(2026, 7, 12, 13, 30)],
    ['in 2 Tagen', new Date(2026, 7, 14, 10, 30)],
    ['15.08. 12:15', new Date(2026, 7, 15, 12, 15)],
    ['2026-08-20 09:45', new Date(2026, 7, 20, 9, 45)],
  ])('parses %s across German and English', (input, expected) => {
    expect(parseReminderDate(input, now)?.getTime()).toBe(expected.getTime());
  });

  it('rolls a time-only reminder to tomorrow when that time has passed', () => {
    expect(parseReminderDate('9:00', now)?.getTime()).toBe(
      new Date(2026, 7, 13, 9, 0).getTime(),
    );
  });

  it('shows presets for an empty second step and one parsed result while typing', () => {
    expect(reminderSuggestions('', now, 'en', defaultReminderPresets())).toHaveLength(5);
    const parsed = reminderSuggestions('tomorrow 4pm', now, 'en', defaultReminderPresets());
    expect(parsed).toHaveLength(1);
    expect(parsed[0]!.label).toBe('Snooze');
  });

  it('resolves configured presets and drops the ones that are past or unreadable', () => {
    const presets = presetSuggestions([
      { label: 'Gleich', when: 'in 2 Stunden' },
      { label: '', when: 'freitag 15:00' },
      { label: 'Morgens', when: 'heute 9:00' },
      { label: 'Kaputt', when: 'irgendwann' },
    ], now);
    expect(presets.map((preset) => [preset.label, preset.date.getTime()])).toEqual([
      ['Gleich', new Date(2026, 7, 12, 12, 30).getTime()],
      ['freitag 15:00', new Date(2026, 7, 14, 15, 0).getTime()],
    ]);
  });

  it.each(['in 1 Stunde', 'heute 14:00', 'morgen 8:00', 'nächste Woche 8:00', 'nächsten Monat 8:00'])(
    'reads the German default preset %s',
    (when) => {
      expect(parseReminderDate(when, now)).not.toBeNull();
    },
  );

  it('rejects unknown or past values', () => {
    expect(parseReminderDate('irgendwann vielleicht', now)).toBeNull();
    expect(parseReminderDate('heute 9', now)).toBeNull();
  });
});
