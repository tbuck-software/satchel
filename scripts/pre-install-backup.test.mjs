// @ts-check
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { devNull, tmpdir } from 'node:os';
import { join } from 'node:path';
import { backupProfile, INDEX_STATEMENTS, PROFILE_KEY_MARKER, STAGING_PREFIX } from './pre-install-backup.mjs';

let profile = '';

/** @param {string} database @param {string} input */
const sqlite = (database, input) => execFileSync('sqlite3', ['-batch', '-bail', '-init', devNull, database], {
  input, encoding: 'utf8',
}).trim();

/** @param {number} second */
const at = (second) => ({ now: new Date(`2026-12-10T10:00:0${second}.000Z`) });
const published = () => readdirSync(join(profile, 'backups')).sort();

beforeEach(() => {
  // A quote in the path, as in a home directory like /Users/o'brien.
  profile = mkdtempSync(join(tmpdir(), "satchel-o'backup-"));
  sqlite(join(profile, 'satchel.db'), `PRAGMA journal_mode=WAL;
    CREATE TABLE accounts (id TEXT, config TEXT);
    INSERT INTO accounts VALUES ('a', 'enc:v2:sealed');`);
});

afterEach(() => rmSync(profile, { recursive: true, force: true }));

describe('installer backup', () => {
  it('publishes a verified snapshot without any key', () => {
    writeFileSync(join(profile, 'pgp-master-key-v1'), 'a stale key file');

    const backup = backupProfile(profile, at(1));

    expect(backup?.path).toMatch(/pre-install-2026-12-10T10-00-01-000Z-\w{6}$/);
    const path = String(backup?.path);
    expect(readdirSync(path).sort()).toEqual(['satchel.db', PROFILE_KEY_MARKER].sort());
    expect(sqlite(join(path, 'satchel.db'), 'SELECT config FROM accounts;')).toBe('enc:v2:sealed');
    expect(statSync(path).mode & 0o777).toBe(0o700);
    expect(statSync(join(path, 'satchel.db')).mode & 0o777).toBe(0o600);
  });

  it('has nothing to do without a database', () => {
    rmSync(join(profile, 'satchel.db'));
    expect(backupProfile(profile)).toBeNull();
    expect(existsSync(join(profile, 'backups'))).toBe(false);
  });

  it('leaves nothing behind when the database cannot be copied', () => {
    writeFileSync(join(profile, 'satchel.db'), 'not a database'.repeat(100));
    expect(() => backupProfile(profile)).toThrow();
    expect(published()).toEqual([]);
  });

  it('gives two backups of the same instant their own folders', () => {
    const first = backupProfile(profile, at(1));
    const second = backupProfile(profile, at(1));
    expect(first?.path).not.toBe(second?.path);
    expect(published()).toHaveLength(2);
  });

  it('keeps the newest three, and any older one whose key copy only the app can remove', () => {
    const old = join(profile, 'backups', 'pre-install-2020-01-01T00-00-00-000Z');
    mkdirSync(old, { recursive: true });
    writeFileSync(join(old, 'master-key.keychain'), 'account');

    let last;
    for (let second = 1; second <= 5; second += 1) last = backupProfile(profile, at(second));

    expect(last?.withKeyCopy).toBe(1);
    expect(published().map((name) => name.slice(0, 36))).toEqual([
      'pre-install-2020-01-01T00-00-00-000Z',
      ...[3, 4, 5].map((second) => `pre-install-2026-12-10T10-00-0${second}-000Z`),
    ]);
  });

  it('stages under the prefix Backup & Export never offers for restore', () => {
    const rust = readFileSync(new URL('../crates/satchel-core/src/backup/publication.rs', import.meta.url), 'utf8');
    expect(rust).toContain(`const STAGING_PREFIX: &str = "${STAGING_PREFIX}";`);
    const script = readFileSync(new URL('./pre-install-backup.mjs', import.meta.url), 'utf8');
    expect(script).toContain('mkdtempSync(join(backups, STAGING_PREFIX))');
  });

  it('is the only way the installers back up, and none of them reads the keychain', () => {
    for (const name of ['install-mac.mjs', 'install-release.mjs', 'import-daily-data.mjs']) {
      const script = readFileSync(new URL(`./${name}`, import.meta.url), 'utf8');
      expect(script).not.toMatch(/find-generic-password|add-generic-password|delete-generic-password|profile-master-key/);
      if (name !== 'import-daily-data.mjs') expect(script).toContain('backupProfile(');
    }
  });
});

describe('installer backup search index check', () => {
  const migrations = new URL('../crates/satchel-core/src/db/migrations/', import.meta.url);

  /** A current profile with one indexed message, its Cc backfill done. */
  function currentProfile() {
    const database = join(profile, 'satchel.db');
    rmSync(database);
    sqlite(database, readdirSync(migrations).filter((name) => name.endsWith('.sql')).sort()
      .map((name) => readFileSync(new URL(name, migrations), 'utf8')).join('\n;\n'));
    sqlite(database, `
      DELETE FROM app_settings WHERE key = 'data_repair.cc_index';
      INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
        VALUES ('a', 'A', 'a@example.test', 'imap', '', '', '', '');
      INSERT INTO folders (id, account_id, name, full_path, folder_type, created_at, updated_at)
        VALUES ('f', 'a', 'INBOX', 'INBOX', 'inbox', '', '');
      INSERT INTO messages (id, account_id, folder_id, from_address, to_addresses, cc_addresses, subject, date, created_at, updated_at)
        VALUES ('m', 'a', 'f', 'x@example.test', '[]', '["ann@example.test"]', 'Hello', '2026-01-01', '', '');`);
    return database;
  }

  it('accepts a healthy profile', () => {
    currentProfile();
    expect(backupProfile(profile, at(1))?.path).toBeTruthy();
  });

  it.each([
    ['text', "INSERT INTO messages_fts(messages_fts) VALUES('delete-all');"],
    ['projection', 'DELETE FROM message_search_projection;'],
    ['Cc rows', "INSERT INTO message_cc_fts(message_cc_fts) VALUES('delete-all');"],
    ['Cc terms', 'DELETE FROM message_cc_fts; INSERT INTO message_cc_fts (rowid, cc_addresses) SELECT rowid, \'other\' FROM messages;'],
  ])('publishes nothing, prunes nothing and asks for a repair when the %s index is damaged', (_name, damage) => {
    const database = currentProfile();
    for (let second = 1; second <= 3; second += 1) backupProfile(profile, at(second));
    const before = published();
    sqlite(database, damage);

    expect(() => backupProfile(profile, at(4))).toThrow('search index is damaged');

    expect(published()).toEqual(before);
    expect(sqlite(database, "SELECT COUNT(*) FROM app_settings WHERE key = 'maintenance.fts_check_pending';")).toBe('1');
  });

  it('leaves a Cc index alone that Restore has yet to fill', () => {
    const database = currentProfile();
    sqlite(database, `INSERT INTO message_cc_fts(message_cc_fts) VALUES('delete-all');
      INSERT INTO app_settings (key, value, updated_at) VALUES ('data_repair.cc_index', '', '');`);
    expect(backupProfile(profile)?.path).toBeTruthy();
  });

  it('judges the index with the statements Restore uses', () => {
    /** @param {string} text */
    const normal = (text) => text.replace(/\s+/g, ' ');
    const rust = normal(readFileSync(new URL('../crates/satchel-core/src/db/search_index.rs', import.meta.url), 'utf8'));
    for (const statement of INDEX_STATEMENTS) expect(rust).toContain(normal(statement));
  });
});
