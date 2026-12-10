// @vitest-environment jsdom
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it } from 'vitest';
import { useReminderPickerStore } from './reminderPicker';

const MINUTE = 60_000;

beforeEach(() => {
  window.localStorage.clear();
  setActivePinia(createPinia());
});

describe('reminder picker preferences', () => {
  it('offers the typed time again within the period, and each use extends it', () => {
    const prefs = useReminderPickerStore();
    prefs.setRetention('m15');
    prefs.recordCustom('  in 2h ', 0);

    expect(prefs.rememberedCustom(14 * MINUTE)).toBe('in 2h');
    prefs.recordCustom('in 2h', 14 * MINUTE);
    expect(prefs.rememberedCustom(28 * MINUTE)).toBe('in 2h');
    expect(prefs.rememberedCustom(30 * MINUTE)).toBeNull();
  });

  it('keeps it for good when told to, and forgets it when switched off', () => {
    const prefs = useReminderPickerStore();
    prefs.setRetention('forever');
    prefs.recordCustom('freitag 15:00', 0);
    expect(prefs.rememberedCustom(365 * 24 * 60 * MINUTE)).toBe('freitag 15:00');

    prefs.setRetention('off');
    prefs.recordCustom('morgen 9', 0);
    prefs.setRetention('forever');
    expect(prefs.rememberedCustom(0)).toBeNull();
  });

  it('survives a restart, presets included', () => {
    const prefs = useReminderPickerStore();
    prefs.setRetention('h4');
    prefs.recordCustom('morgen 9', 1_000);
    prefs.setPresets([{ label: 'Gleich', when: 'in 10 Minuten' }]);

    setActivePinia(createPinia());
    const reloaded = useReminderPickerStore();
    expect(reloaded.retention).toBe('h4');
    expect(reloaded.rememberedCustom(2_000)).toBe('morgen 9');
    expect(reloaded.presets()).toEqual([{ label: 'Gleich', when: 'in 10 Minuten' }]);
    expect(reloaded.customized).toBe(true);

    reloaded.setPresets(null);
    expect(reloaded.customized).toBe(false);
    expect(reloaded.presets().length).toBeGreaterThan(0);
  });
});
