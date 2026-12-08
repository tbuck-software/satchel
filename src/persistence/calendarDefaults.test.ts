import { afterEach, describe, expect, it } from 'vitest';
import { setPersistenceStorageProvider, type StorageLike } from './index';
import { calendarDefaultsPersistence, DEFAULT_REMINDER_STORAGE_KEY } from './calendarDefaults';

function memoryStorage() {
  const values = new Map<string, string>();
  const storage: StorageLike = {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => { values.set(key, value); },
    removeItem: (key) => { values.delete(key); },
  };
  return { values, ...storage };
}

let restore: (() => void) | undefined;
afterEach(() => restore?.());

describe('calendar defaults persistence', () => {
  it('stores the default reminder as minutes, with none as the fallback', () => {
    const storage = memoryStorage();
    restore = setPersistenceStorageProvider(() => storage);
    expect(calendarDefaultsPersistence.defaultReminder.read()).toBeNull();
    calendarDefaultsPersistence.defaultReminder.write(15);
    expect(storage.values.get(DEFAULT_REMINDER_STORAGE_KEY)).toBe('15');
    expect(calendarDefaultsPersistence.defaultReminder.read()).toBe(15);
    calendarDefaultsPersistence.defaultReminder.write(null);
    expect(calendarDefaultsPersistence.defaultReminder.read()).toBeNull();
    storage.values.set(DEFAULT_REMINDER_STORAGE_KEY, '-5');
    expect(calendarDefaultsPersistence.defaultReminder.read()).toBeNull();
  });
});
