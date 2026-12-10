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
export const STAGING_PREFIX = '.satchel-backup-';
const KEPT = 3;

/** @param {string} database @param {string} input @param {string} [cwd] */
function sqlite(database, input, cwd) {
  return execFileSync('sqlite3', ['-batch', '-bail', '-init', devNull, '-noheader', '-list', database], {
    cwd, input, encoding: 'utf8', stdio: ['pipe', 'pipe', 'pipe'],
  }).trim();
}

// What Restore judges the search index by (db/search_index.rs); a test keeps them equal.
const TEXT_CHECK = "INSERT INTO messages_fts(messages_fts, rank) VALUES('integrity-check', 1)";
const TEXT_COUNT = 'SELECT (SELECT COUNT(*) FROM messages_fts_docsize) = (SELECT COUNT(*) FROM messages)';
const PROJECTION = `SELECT NOT EXISTS (
    SELECT 1 FROM messages AS m
    LEFT JOIN message_search_projection AS p ON p.message_rowid = m.rowid
    WHERE p.message_rowid IS NULL
       OR p.message_id IS NOT m.id
       OR p.thread_id IS NOT m.thread_id
       OR p.account_id IS NOT m.account_id
       OR p.date IS NOT COALESCE(m.date, '')
) AND NOT EXISTS (
    SELECT 1 FROM message_search_projection AS p
    WHERE NOT EXISTS (SELECT 1 FROM messages AS m WHERE m.rowid = p.message_rowid)
)`;
const CC_CHECK = "INSERT INTO message_cc_fts(message_cc_fts) VALUES('integrity-check')";
const CC_ROWS = `SELECT NOT EXISTS (
    SELECT 1 FROM messages AS m
    WHERE NOT EXISTS (SELECT 1 FROM message_cc_fts_docsize AS c WHERE c.id = m.rowid)
) AND NOT EXISTS (
    SELECT 1 FROM message_cc_fts_docsize AS c
    WHERE NOT EXISTS (SELECT 1 FROM messages AS m WHERE m.rowid = c.id)
)`;
const CC_TERMS_SETUP = [
  `CREATE VIRTUAL TABLE temp.expected_message_cc USING fts5(
    cc_addresses, content = '', tokenize = 'unicode61 remove_diacritics 2'
)`,
  `INSERT INTO temp.expected_message_cc (rowid, cc_addresses)
    SELECT rowid, cc_addresses FROM main.messages
    WHERE cc_addresses IS NOT NULL AND cc_addresses <> '[]'`,
  'CREATE VIRTUAL TABLE temp.expected_cc_terms USING fts5vocab(temp, expected_message_cc, instance)',
  'CREATE VIRTUAL TABLE temp.actual_cc_terms USING fts5vocab(main, message_cc_fts, instance)',
];
const CC_TERMS = `SELECT NOT EXISTS (
    SELECT term, doc, offset FROM temp.expected_cc_terms
    EXCEPT
    SELECT term, doc, offset FROM temp.actual_cc_terms
) AND NOT EXISTS (
    SELECT term, doc, offset FROM temp.actual_cc_terms
    EXCEPT
    SELECT term, doc, offset FROM temp.expected_cc_terms
)`;
export const INDEX_STATEMENTS = [TEXT_CHECK, TEXT_COUNT, PROJECTION, CC_CHECK, CC_ROWS, ...CC_TERMS_SETUP, CC_TERMS];

/** @param {string} database */
function indexIntact(database) {
  const tables = new Set(sqlite(database, "SELECT name FROM sqlite_schema WHERE type = 'table';").split('\n'));
  if (!tables.has('messages')) return true;
  // Restore fills a pending Cc index before it judges it.
  const ccPending = tables.has('app_settings')
    && sqlite(database, "SELECT 1 FROM app_settings WHERE key = 'data_repair.cc_index';") === '1';
  /** Each entry: statements whose last one prints `expected`. @type {[string[], string][]} */
  const checks = [];
  if (tables.has('messages_fts')) checks.push([[TEXT_CHECK], ''], [[TEXT_COUNT], '1']);
  if (tables.has('message_search_projection')) checks.push([[PROJECTION], '1']);
  if (tables.has('message_cc_fts') && !ccPending) {
    checks.push([[CC_CHECK], ''], [[CC_ROWS], '1'], [[...CC_TERMS_SETUP, CC_TERMS], '1']);
  }
  return checks.every(([statements, expected]) => {
    try {
      return sqlite(database, `${statements.join(';\n')};`) === expected;
    } catch (error) {
      // SQLite reports a damaged index as a malformed database.
      if (/malformed/.test(String(/** @type {{ stderr?: unknown }} */ (error).stderr))) return false;
      throw error;
    }
  });
}

/** @param {string} path */
function sync(path) {
  const file = openSync(path, 'r');
  try { fsyncSync(file); } finally { closeSync(file); }
}

/**
 * Throws unless Restore would accept the snapshot, as far as that needs no key.
 * @param {string} snapshot
 * @param {string} database The live one, asked to repair a damaged index.
 */
function verify(snapshot, database) {
  if (sqlite(snapshot, 'PRAGMA integrity_check;') !== 'ok') {
    throw new Error('The database snapshot failed its integrity check. Nothing was replaced.');
  }
  if (indexIntact(snapshot)) return;
  sqlite(database, `INSERT INTO app_settings (key, value, updated_at)
    VALUES ('maintenance.fts_check_pending', hex(randomblob(16)), strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at;`);
  throw new Error('The search index is damaged, so Restore would refuse this backup. '
    + 'Open Satchel for a minute so it repairs the index, then rerun. Nothing was replaced.');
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
    verify(snapshot, database);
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
