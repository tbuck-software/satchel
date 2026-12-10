// @ts-check
// The installers' backup: a database snapshot and no key. It is restored into the
// profile it came from, whose keychain entry an update never touches.
import { execFileSync } from 'node:child_process';
import {
  chmodSync,
  closeSync,
  existsSync,
  fsyncSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readdirSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { devNull } from 'node:os';
import { join } from 'node:path';

export const PROFILE_KEY_MARKER = 'sealed-with-profile-key';
/** Older installers kept a key copy in the keychain and left this in the backup. */
const KEY_COPY_MARKER = 'master-key.keychain';
// Backup & Export never lists this prefix.
const STAGING_PREFIX = '.satchel-backup-';
const KEPT = 3;

/** @param {string} database @param {string} input @param {string} [cwd] */
function sqlite(database, input, cwd) {
  return execFileSync('sqlite3', ['-batch', '-bail', '-init', devNull, '-noheader', '-list', database], {
    cwd, input, encoding: 'utf8', stdio: ['pipe', 'pipe', 'pipe'],
  }).trim();
}

/** @param {string} path */
function sync(path) {
  const file = openSync(path, 'r');
  try { fsyncSync(file); } finally { closeSync(file); }
}

/** @param {string} snapshot Throws unless SQLite reads it back whole. */
function verify(snapshot) {
  if (sqlite(snapshot, 'PRAGMA integrity_check;') !== 'ok') {
    throw new Error('The database snapshot failed its integrity check. Nothing was replaced.');
  }
}

/**
 * Keeps the newest backups. One with a key copy stays: only the app may remove
 * its keychain entry.
 * @param {string} backups
 */
function prune(backups) {
  /** @param {string} name */
  const time = (name) => name.replace(/^pre-(install|import)-/, '');
  const stale = readdirSync(backups)
    .filter((name) => /^pre-(install|import)-/.test(name))
    .sort((a, b) => time(b).localeCompare(time(a)))
    .slice(KEPT);
  let withKeyCopy = 0;
  for (const name of stale) {
    if (existsSync(join(backups, name, KEY_COPY_MARKER))) {
      withKeyCopy += 1;
      continue;
    }
    try {
      rmSync(join(backups, name), { recursive: true, force: true });
    } catch (error) {
      console.warn(`Could not remove old backup ${name}: ${error instanceof Error ? error.message : error}`);
    }
  }
  return withKeyCopy;
}

/**
 * Writes `backups/pre-install-<time>-<random>`, whole and verified or not at all.
 * `null` without a database.
 * @param {string} profile
 * @param {{ now?: Date }} [options]
 */
export function backupProfile(profile, { now = new Date() } = {}) {
  const database = join(profile, 'satchel.db');
  if (!existsSync(database)) return null;
  const backups = join(profile, 'backups');
  mkdirSync(backups, { recursive: true, mode: 0o700 });
  const staging = mkdtempSync(join(backups, STAGING_PREFIX));
  const target = join(backups, `pre-install-${now.toISOString().replace(/[:.]/g, '-')}-${staging.slice(-6)}`);
  try {
    const snapshot = join(staging, 'satchel.db');
    // A relative name: sqlite3's dot commands cannot quote every path.
    sqlite(database, '.backup satchel.db\n', staging);
    chmodSync(snapshot, 0o600);
    if (sqlite(snapshot, 'PRAGMA journal_mode=DELETE;') !== 'delete') {
      throw new Error('The database snapshot could not be made self-contained. Nothing was replaced.');
    }
    verify(snapshot);
    // macOS keeps WAL side files around; a rollback-journal database has no use for them.
    for (const suffix of ['-wal', '-shm']) rmSync(`${snapshot}${suffix}`, { force: true });
    const marker = join(staging, PROFILE_KEY_MARKER);
    writeFileSync(marker, 'This backup holds no key. Restore it into the profile it was taken from.\n', { mode: 0o600 });
    for (const path of [snapshot, marker, staging]) sync(path);
    renameSync(staging, target);
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
  sync(backups);
  return { path: target, withKeyCopy: prune(backups) };
}

/** @param {NonNullable<ReturnType<typeof backupProfile>>} backup */
export function describeBackup({ path, withKeyCopy }) {
  return `Backed up the database to ${path}`
    + (withKeyCopy
      ? `\n${withKeyCopy} older backup(s) keep a key copy in your keychain and were left; prune them under Backup & Export.`
      : '');
}
