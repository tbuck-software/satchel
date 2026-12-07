import { describe, expect, it } from 'vitest';
import { isPresetReminder, joinReminder, parseReminders, splitReminder } from './reminders';

describe('reminders', () => {
  it('reads the stored list and drops what is not a lead time', () => {
    expect(parseReminders('[10, 60]')).toEqual([10, 60]);
    expect(parseReminders('[10, -1, "x", 1.5]')).toEqual([10]);
    expect(parseReminders('not json')).toEqual([]);
    expect(parseReminders(null)).toEqual([]);
  });

  it('shows a custom lead time in the largest even unit', () => {
    expect(splitReminder(2880)).toEqual({ amount: 2, unit: 'days' });
    expect(splitReminder(120)).toEqual({ amount: 2, unit: 'hours' });
    expect(splitReminder(45)).toEqual({ amount: 45, unit: 'minutes' });
    expect(splitReminder(0)).toEqual({ amount: 0, unit: 'minutes' });
    expect(isPresetReminder(15)).toBe(true);
    expect(isPresetReminder(20)).toBe(false);
  });

  it('refuses a lead time beyond four weeks', () => {
    expect(joinReminder(2, 'hours')).toBe(120);
    expect(joinReminder(28, 'days')).toBe(40_320);
    expect(joinReminder(29, 'days')).toBeNull();
    expect(joinReminder(-1, 'minutes')).toBeNull();
    expect(joinReminder(1.5, 'hours')).toBeNull();
  });
});
