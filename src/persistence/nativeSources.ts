import { createPersistedSlot, persistence } from './index';

/**
 * Native items (share tokens, notification response ids) the app has stored or
 * the user is done with, until native confirms their removal. After a lost ACK
 * a restart acknowledges them instead of opening their content again. The
 * recovery copy cannot carry this: it is deleted once a draft holds the content.
 */
const slot = createPersistedSlot<string[]>('satchel.composer.nativeSources.v1', {
  fallback: () => [],
  decode: (raw) => {
    const parsed: unknown = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((id): id is string => typeof id === 'string') : undefined;
  },
  // No cap: a dropped receipt would open its content a second time.
  encode: (ids) => JSON.stringify(ids),
});

export const nativeSourcePersistence = {
  read: () => persistence.read(slot),
  /** False when storage refused the write. */
  write: (ids: string[]) => persistence.write(slot, ids),
};
