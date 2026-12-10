import { createPersistedSlot, persistence } from './index';

/** Ids native never delivers again would otherwise pile up. */
const MAX_SOURCES = 32;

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
  encode: (ids) => JSON.stringify(ids.slice(-MAX_SOURCES)),
});

export const nativeSourcePersistence = {
  read: () => persistence.read(slot),
  write: (ids: string[]) => {
    persistence.write(slot, ids);
  },
};
