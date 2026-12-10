// @ts-check
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { devNull, tmpdir } from 'node:os';
import { join } from 'node:path';
import { backupProfile, PROFILE_KEY_MARKER } from './pre-install-backup.mjs';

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

  it('is the only way the installers back up, and none of them reads the keychain', () => {
    for (const name of ['install-mac.mjs', 'install-release.mjs', 'import-daily-data.mjs']) {
      const script = readFileSync(new URL(`./${name}`, import.meta.url), 'utf8');
      expect(script).not.toMatch(/find-generic-password|add-generic-password|delete-generic-password|profile-master-key/);
      if (name !== 'import-daily-data.mjs') expect(script).toContain('backupProfile(');
    }
  });
});
