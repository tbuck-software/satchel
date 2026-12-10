import { afterEach, describe, expect, it, vi } from 'vitest';
import { setPersistenceStorageProvider, type StorageLike } from './index';
import {
  BACKUP_HEARTBEAT_MS,
  COMPOSER_BACKUP_KEY_PREFIX,
  LEGACY_COMPOSER_BACKUPS_KEY,
  MAX_BACKUP_HTML_CHARS,
  composerBackupPersistence,
  type ComposerBackup,
} from './composerBackup';

function memoryStorage(initial: Record<string, string> = {}): StorageLike & {
  values: Map<string, string>;
} {
  const values = new Map(Object.entries(initial));
  return {
    values,
    get length() {
      return values.size;
    },
    key: (index) => Array.from(values.keys())[index] ?? null,
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, value),
    removeItem: (key) => values.delete(key),
  };
}

const NOW = Date.parse('2026-10-12T10:00:00Z');

function backup(overrides: Partial<ComposerBackup> = {}): ComposerBackup {
  return {
    key: 'composer-a',
    draftId: null,
    savedAt: new Date(NOW).toISOString(),
    aliveAt: NOW,
    content: {
      accountId: 'acc-1',
      fromName: null, threadId: null, replyTo: null, sendOptions: {},
      scheduledFor: null, signatureId: null, signatureVariant: 'auto',
      signatureOverrideText: null, signatureOverrideHtml: null,
      fromAddress: 'me@example.com',
      to: ['mara@example.com'],
      cc: [],
      bcc: [],
      subject: 'Quarterly numbers',
      body: 'Ten minutes of typing',
      bodyHtml: '<p>Ten minutes of typing</p>',
      plainText: false,
    },
    ...overrides,
  };
}

describe('composer backup persistence', () => {
  let restoreProvider: (() => void) | undefined;

  afterEach(() => {
    restoreProvider?.();
    restoreProvider = undefined;
    vi.useRealTimers();
  });

  function useStorage(initial: Record<string, string> = {}) {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
    const storage = memoryStorage(initial);
    restoreProvider?.();
    restoreProvider = setPersistenceStorageProvider(() => storage);
    return storage;
  }

  const LATER = NOW + BACKUP_HEARTBEAT_MS * 4;

  /** Runs `other` while the next change to storage is under way, as a second window would. */
  function interleave(storage: StorageLike, other: () => void) {
    const { setItem, removeItem } = storage;
    let pending = true;
    const run = () => {
      if (!pending) return;
      pending = false;
      other();
    };
    storage.setItem = (key, value) => { run(); setItem(key, value); };
    storage.removeItem = (key) => { run(); removeItem(key); };
  }

  function orphans(): string[] {
    const keys: string[] = [];
    for (let next = composerBackupPersistence.findOrphan({}, LATER); next;
      next = composerBackupPersistence.findOrphan({}, LATER)) {
      keys.push(next.key);
      composerBackupPersistence.remove(next.key);
    }
    return keys.sort();
  }

  it('stores one key per composer and offers it only once it has stopped beating', () => {
    const storage = useStorage();
    expect(composerBackupPersistence.write(backup())).toBe(true);
    expect([...storage.values.keys()]).toEqual([`${COMPOSER_BACKUP_KEY_PREFIX}composer-a`]);

    // Its composer is still open: another window must not offer the copy.
    expect(composerBackupPersistence.findOrphan({}, NOW + BACKUP_HEARTBEAT_MS)).toBeNull();
    expect(composerBackupPersistence.findOrphan({}, LATER)?.content.body).toBe('Ten minutes of typing');
  });

  it('keeps both copies when two composers write at once', () => {
    const storage = useStorage();
    interleave(storage, () => composerBackupPersistence.write(backup({ key: 'composer-b' })));
    composerBackupPersistence.write(backup({ key: 'composer-a' }));

    expect(orphans()).toEqual(['composer-a', 'composer-b']);
  });

  it('does not bring back a copy removed during another composer\'s heartbeat', () => {
    const storage = useStorage();
    composerBackupPersistence.write(backup({ key: 'composer-a' }));
    composerBackupPersistence.write(backup({ key: 'composer-b' }));
    interleave(storage, () => composerBackupPersistence.remove('composer-b'));
    composerBackupPersistence.touch('composer-a', NOW);

    expect(orphans()).toEqual(['composer-a']);
  });

  it('keeps what another composer wrote while one is removed', () => {
    const storage = useStorage();
    composerBackupPersistence.write(backup({ key: 'composer-a' }));
    interleave(storage, () => composerBackupPersistence.write(backup({ key: 'composer-b' })));
    composerBackupPersistence.remove('composer-a');

    expect(orphans()).toEqual(['composer-b']);
  });

  it('recovers copies from the shared list of earlier versions and removes them singly', () => {
    const storage = useStorage({
      [LEGACY_COMPOSER_BACKUPS_KEY]: JSON.stringify({
        version: 1,
        backups: [backup({ key: 'old-a', aliveAt: 0 }), backup({ key: 'old-b', aliveAt: 0 })],
      }),
    });
    composerBackupPersistence.write(backup({ key: 'composer-new' }));

    composerBackupPersistence.remove('old-a');
    expect(orphans()).toEqual(['composer-new', 'old-b']);
    expect(storage.values.size).toBe(0);
  });

  it('caps the stored copies without dropping one a composer still holds', () => {
    useStorage();
    const minutesAgo = (minutes: number) => new Date(NOW - minutes * 60_000).toISOString();
    composerBackupPersistence.write(backup({ key: 'open', savedAt: minutesAgo(60), aliveAt: NOW }));
    for (let index = 9; index >= 0; index -= 1) {
      composerBackupPersistence.write(backup({ key: `closed-${index}`, savedAt: minutesAgo(index), aliveAt: 0 }));
    }

    expect(orphans()).toEqual([...Array.from({ length: 8 }, (_, index) => `closed-${index}`), 'open']);
  });

  it('matches a draft-bound copy only to that draft', () => {
    useStorage();
    composerBackupPersistence.write(backup({ key: 'composer-a', draftId: 'draft-1' }));
    const later = NOW + BACKUP_HEARTBEAT_MS * 4;

    expect(composerBackupPersistence.findOrphan({ draftId: 'draft-2' }, later)).toBeNull();
    expect(composerBackupPersistence.findOrphan({ draftId: 'draft-1' }, later)?.key).toBe('composer-a');
  });

  it('keeps a heartbeat copy out of reach and drops it on remove', () => {
    useStorage();
    composerBackupPersistence.write(backup());
    composerBackupPersistence.touch('composer-a', NOW + BACKUP_HEARTBEAT_MS * 4);

    expect(composerBackupPersistence.findOrphan({}, NOW + BACKUP_HEARTBEAT_MS * 5)).toBeNull();

    composerBackupPersistence.remove('composer-a');
    expect(composerBackupPersistence.findOrphan({}, NOW + BACKUP_HEARTBEAT_MS * 50)).toBeNull();
  });

  it('drops oversized HTML but keeps the plain text', () => {
    useStorage();
    const huge = backup({
      content: { ...backup().content, bodyHtml: 'x'.repeat(MAX_BACKUP_HTML_CHARS + 1) },
    });
    composerBackupPersistence.write(huge);

    const stored = composerBackupPersistence.findOrphan({}, NOW + BACKUP_HEARTBEAT_MS * 4);
    expect(stored?.content.bodyHtml).toBeNull();
    expect(stored?.content.body).toBe('Ten minutes of typing');
  });

  it('ignores an unknown version and malformed entries', () => {
    useStorage({
      [LEGACY_COMPOSER_BACKUPS_KEY]: JSON.stringify({
        version: 1,
        backups: [{ key: 'broken' }, backup({ key: 'composer-ok', aliveAt: 0 })],
      }),
    });
    expect(composerBackupPersistence.findOrphan({}, NOW)?.key).toBe('composer-ok');

    useStorage({
      [LEGACY_COMPOSER_BACKUPS_KEY]: JSON.stringify({ version: 2, backups: [backup({ aliveAt: 0 })] }),
    });
    expect(composerBackupPersistence.findOrphan({}, NOW)).toBeNull();
  });

  it('forgets copies older than two weeks', () => {
    useStorage({
      [LEGACY_COMPOSER_BACKUPS_KEY]: JSON.stringify({
        version: 1,
        backups: [backup({ aliveAt: 0, savedAt: '2026-09-01T10:00:00Z' })],
      }),
    });
    expect(composerBackupPersistence.findOrphan({}, NOW)).toBeNull();
  });

  it('keeps a copy a composer still holds, however long its text has been unchanged', () => {
    useStorage();
    composerBackupPersistence.write(backup({ key: 'composer-old', savedAt: '2026-09-01T10:00:00Z' }));
    composerBackupPersistence.write(backup({ key: 'composer-new' }));

    expect(composerBackupPersistence.keys()).toEqual(expect.arrayContaining(['composer-old', 'composer-new']));
    // Closed just now, so it is still on offer.
    composerBackupPersistence.remove('composer-new');
    expect(composerBackupPersistence.findOrphan({}, LATER)?.key).toBe('composer-old');
  });

  it('protects the files of a copy it cannot read, and not those of an expired one', () => {
    useStorage({ [`${COMPOSER_BACKUP_KEY_PREFIX}composer-newer-format`]: '{"version":9}' });
    composerBackupPersistence.write(backup({
      key: 'composer-expired', savedAt: '2026-09-01T10:00:00Z', aliveAt: Date.parse('2026-09-01T10:00:00Z'),
    }));

    expect(composerBackupPersistence.keys()).toEqual(['composer-newer-format']);
  });

  it('does not claim to know the copies when storage cannot be listed', () => {
    const storage = useStorage();
    composerBackupPersistence.write(backup());
    storage.key = () => { throw new Error('denied'); };

    expect(composerBackupPersistence.keys()).toBeNull();
  });
});
