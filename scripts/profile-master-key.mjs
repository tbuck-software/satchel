import { createDecipheriv, createHash, randomUUID } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import keyFiles from '../crates/satchel-core/src/db/master-key-files.json' with { type: 'json' };

const SERVICE = 'satchel';
const LEGACY_ACCOUNT = 'pgp-master-key-v1';
/** @type {string[]} */
const KEY_FILES = keyFiles;
export const LOCAL_KEY_MARKER = 'master-key.keychain';

/** @typedef {(command: string, args: string[], options: import('node:child_process').SpawnSyncOptionsWithStringEncoding) => { status: number | null, stdout: string, stderr?: string }} SecurityRunner */
/** @typedef {{ sealed: boolean, ciphertext: boolean, opens: (key: string) => boolean }} Seal */

// Mirrors PROTECTED_COLUMNS and the contexts of master_key_guard.rs.
export const PROTECTED_COLUMNS = [
  { table: 'accounts', id: 'id', column: 'config', boundToRow: true },
  { table: 'pgp_keys', id: 'id', column: 'armored_key', boundToRow: false },
  { table: 'pgp_keys', id: 'id', column: 'passphrase', boundToRow: false },
  { table: 'smime_certificates', id: 'id', column: 'pem_private_key_encrypted', boundToRow: false },
  { table: 'oauth_flow_sessions', id: 'state', column: 'encrypted_code_verifier', boundToRow: true },
  { table: 'translation_engine_keys', id: 'engine', column: 'encrypted_api_key', boundToRow: true },
  { table: 'desktop_push_links', id: 'id', column: 'credential', boundToRow: true },
];

/** @param {string} key @param {string} value @param {string} context */
function decrypts(key, value, context) {
  const [, version, nonce, sealed] = value.split(':');
  const bytes = Buffer.from(sealed ?? '', 'base64');
  try {
    const decipher = createDecipheriv('aes-256-gcm', Buffer.from(key, 'base64'), Buffer.from(nonce, 'base64'));
    if (version === 'v2') decipher.setAAD(Buffer.from(context, 'utf8'));
    decipher.setAuthTag(bytes.subarray(-16));
    decipher.update(bytes.subarray(0, -16));
    decipher.final();
    return true;
  } catch {
    return false;
  }
}

/**
 * What the database has sealed, and which key opens it.
 * @param {string} database @param {SecurityRunner} [run] @returns {Seal}
 */
export function inspectDatabase(database, run = spawnSync) {
  /** @param {string} sql @returns {Record<string, string>[]} */
  const query = (sql) => {
    const result = run('sqlite3', ['-readonly', '-json', database, sql], {
      encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'],
    });
    if (result.status !== 0) {
      // An older schema lacks some of these.
      if (/no such (table|column)/.test(result.stderr ?? '')) return [];
      throw new Error('Could not inspect the database. No database was replaced.');
    }
    return result.stdout.trim() ? JSON.parse(result.stdout) : [];
  };
  const [check] = query("SELECT value FROM app_settings WHERE key = 'credentials.key_check'");
  const samples = PROTECTED_COLUMNS.flatMap(({ table, id, column, boundToRow }) => query(
    `SELECT CAST(${id} AS TEXT) AS row, ${column} AS value FROM ${table} WHERE ${column} LIKE 'enc:v_:%' LIMIT 5`,
  ).map(({ row, value }) => ({ value, context: `${table}.${column}|${boundToRow ? row : ''}` })));
  return {
    sealed: Boolean(check) || samples.length > 0,
    ciphertext: samples.length > 0,
    opens(key) {
      if (check) {
        const value = createHash('sha256').update('satchel-master-key-check-v1')
          .update(Buffer.from(key, 'base64')).digest('hex');
        return value === check.value;
      }
      return samples.length === 0 || samples.some(({ value, context }) => decrypts(key, value, context));
    },
  };
}

// Rust hashes the unnormalized native path bytes: UTF-8 on macOS, UTF-16LE on Windows.
/**
 * @param {string} profilePath
 */
export function profileKeyringAccount(profilePath) {
  return `${LEGACY_ACCOUNT}:${createHash('sha256').update(Buffer.from(profilePath, 'utf8')).digest('hex')}`;
}

/** @param {string} account @param {SecurityRunner} run */
function readAccount(account, run) {
  const result = run('/usr/bin/security', ['find-generic-password', '-s', SERVICE, '-a', account, '-w'], {
    encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'],
  });
  if (result.status === 44) return undefined; // errSecItemNotFound
  if (result.status !== 0) throw new Error('Could not read the master key from Keychain. No database was replaced.');
  return validateKey(result.stdout.trim());
}

/**
 * @param {string} key
 */
function validateKey(key) {
  if (
    !/^[A-Za-z0-9+/]{43}=$/.test(key)
    || Buffer.from(key, 'base64').length !== 32
    || Buffer.from(key, 'base64').toString('base64') !== key
  ) {
    throw new Error('Invalid master key. No database was replaced.');
  }
  return key;
}

/** @param {string} account @param {string} key @param {SecurityRunner} run */
function writeAccount(account, key, run) {
  // Interactive mode reads commands from stdin. Capture both outputs: security
  // may echo its input on errors. The key never enters argv or our error text.
  const result = run('/usr/bin/security', ['-i'], {
    input: `add-generic-password -U -s ${SERVICE} -a ${account} -w ${key}\n`,
    encoding: 'utf8', stdio: ['pipe', 'pipe', 'pipe'],
  });
  if (result.status !== 0 || readAccount(account, run) !== key) {
    throw new Error('Could not verify the copied master key in Keychain. No database was replaced.');
  }
}

/**
 * @param {string} directory
 */
function backupAccount(directory) {
  const marker = join(directory, LOCAL_KEY_MARKER);
  if (!existsSync(marker)) return undefined;
  const account = readFileSync(marker, 'utf8').trim();
  if (!/^pgp-master-key-v1:[a-f0-9]{64}$/.test(account)) {
    throw new Error('Invalid backup keychain marker.');
  }
  return account;
}

// Automatic backups keep a separate keychain item, with legacy files as a fallback.
/**
 * Copies the key that opens `database`, and only one that does. False when the
 * database seals nothing: no entry is read then, the shared one least of all.
 * @param {string} source @param {string} destination
 * @param {{ backup?: boolean, database?: string, run?: SecurityRunner, inspect?: (database: string) => Seal }} [options]
 */
export function copyProfileMasterKey(source, destination, {
  backup = false, database = join(source, 'satchel.db'), run = spawnSync, inspect = inspectDatabase,
} = {}) {
  const seal = inspect(database);
  if (!seal.sealed) {
    mkdirSync(destination, { recursive: true });
    return false;
  }
  /** @typedef {{ key: string, file: string | undefined }} Candidate */
  /** @param {string} name @returns {() => Candidate | undefined} */
  const fromFile = (name) => () => (existsSync(join(source, name))
    ? { key: validateKey(readFileSync(join(source, name), 'utf8').trim()), file: name }
    : undefined);
  /** @param {string} account @returns {() => Candidate | undefined} */
  const fromKeychain = (account) => () => {
    const key = readAccount(account, run);
    return key ? { key, file: undefined } : undefined;
  };
  const snapshot = existsSync(join(source, KEY_FILES[0])) ? undefined : backupAccount(source);
  // In the loader's order: the file, this profile's entry, the shared one.
  /** @type {(() => Candidate | undefined)[]} */
  const candidates = snapshot
    ? [() => {
      const key = readAccount(snapshot, run);
      if (!key) throw new Error('Could not read the backup master key from Keychain. No database was replaced.');
      return { key, file: undefined };
    }]
    : [
      fromFile(KEY_FILES[0]),
      fromKeychain(profileKeyringAccount(source)),
      // The shared entry may be another installation's: only ciphertext is a reason to read it.
      ...(seal.ciphertext ? [fromKeychain(LEGACY_ACCOUNT)] : []),
      // The older crypto file must never override an active native keychain key.
      fromFile(KEY_FILES[1]),
    ];
  let found;
  for (const candidate of candidates) {
    const next = candidate();
    if (next && seal.opens(next.key)) {
      found = next;
      break;
    }
  }
  if (!found) throw new Error('No master key found that opens the database. No database was replaced.');
  const { key, file: legacy } = found;

  mkdirSync(destination, { recursive: true });
  const account = profileKeyringAccount(destination);
  try {
    writeAccount(account, key, run);
  } catch (error) {
    if (!legacy) throw error;
    // Preserve old profiles when Keychain is unavailable, as the Rust loader does.
    const target = join(destination, KEY_FILES[0]);
    const temporary = `${target}.${randomUUID()}`;
    try {
      writeFileSync(temporary, key, { mode: 0o600, flag: 'wx' });
      renameSync(temporary, target);
    } finally {
      rmSync(temporary, { force: true });
    }
    rmSync(join(destination, LOCAL_KEY_MARKER), { force: true });
    return true;
  }
  if (backup) {
    writeFileSync(join(destination, LOCAL_KEY_MARKER), `${account}\n`, { mode: 0o600 });
  } else {
    // Rust prefers a fallback file over Keychain, so remove a stale Daily key.
    for (const name of KEY_FILES) rmSync(join(destination, name), { force: true });
  }
  return true;
}

/** @param {string} directory @param {{ run?: SecurityRunner }} [options] */
export function removeBackupMasterKey(directory, { run = spawnSync } = {}) {
  const account = backupAccount(directory);
  if (!account) return;
  // Pruning must never delete another profile's key, even with a forged marker.
  if (account !== profileKeyringAccount(directory)) throw new Error('Invalid backup keychain marker.');
  const result = run('/usr/bin/security', ['delete-generic-password', '-s', SERVICE, '-a', account], {
    encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'],
  });
  if (result.status !== 0 && result.status !== 44) throw new Error('Could not remove the old backup key from Keychain.');
}
