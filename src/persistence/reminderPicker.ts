import type { ReminderPreset } from '@/utils/reminderDate';
import { createPersistedSlot, persistence } from './index';

export const CUSTOM_RETENTIONS = ['off', 'm15', 'h1', 'h4', 'd1', 'forever'] as const;
export type CustomRetention = (typeof CUSTOM_RETENTIONS)[number];

/** The last typed time, re-parsed on each open: "in 2h" stays two hours out. */
export interface RememberedCustom {
  when: string;
  usedAt: number;
}

const MAX_PRESETS = 12;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

// `null` keeps the built-in list, which follows the UI language.
const presetsSlot = createPersistedSlot<ReminderPreset[] | null>('satchel.reminderPicker.presets', {
  fallback: () => null,
  decode: (raw) => {
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return undefined;
    return parsed
      .filter(isRecord)
      .filter((entry) => typeof entry.label === 'string' && typeof entry.when === 'string')
      .map((entry) => ({ label: entry.label as string, when: entry.when as string }))
      .slice(0, MAX_PRESETS);
  },
  encode: (value) => JSON.stringify(value),
});

const retentionSlot = createPersistedSlot<CustomRetention>('satchel.reminderPicker.retention', {
  fallback: () => 'h1',
  decode: (raw) => (CUSTOM_RETENTIONS as readonly string[]).includes(raw) ? raw as CustomRetention : undefined,
  encode: (value) => value,
});

const lastCustomSlot = createPersistedSlot<RememberedCustom | null>('satchel.reminderPicker.lastCustom', {
  fallback: () => null,
  decode: (raw) => {
    const parsed: unknown = JSON.parse(raw);
    if (!isRecord(parsed) || typeof parsed.when !== 'string' || typeof parsed.usedAt !== 'number') return undefined;
    return { when: parsed.when, usedAt: parsed.usedAt };
  },
  encode: (value) => JSON.stringify(value),
});

export const reminderPickerPersistence = {
  maxPresets: MAX_PRESETS,
  presets: {
    read: () => persistence.read(presetsSlot),
    write: (value: ReminderPreset[] | null) => {
      if (value === null) persistence.remove(presetsSlot);
      else persistence.write(presetsSlot, value);
    },
  },
  retention: {
    read: () => persistence.read(retentionSlot),
    write: (value: CustomRetention) => {
      persistence.write(retentionSlot, value);
    },
  },
  lastCustom: {
    read: () => persistence.read(lastCustomSlot),
    write: (value: RememberedCustom | null) => {
      if (value === null) persistence.remove(lastCustomSlot);
      else persistence.write(lastCustomSlot, value);
    },
  },
};
