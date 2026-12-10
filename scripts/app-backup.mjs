// @ts-check
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';

/** @typedef {(command: string, args: string[], options: import('node:child_process').SpawnSyncOptionsWithStringEncoding) => { status: number | null, stdout: string }} Runner */

/** For an installed version too old to back itself up. */
export const SECURITY_PROMPT_NOTE = 'Backing up the master key. If macOS asks for your login keychain password for '
  + '"security", it is for this backup. Choose "Allow", not "Always Allow": any script can use "security".';

/** Whether the installed app can take the backup itself. Older ones would just start. */
/** @param {string} appPath @param {Runner} [run] */
export function appCanBackUp(appPath, run = spawnSync) {
  const plist = join(appPath, 'Contents', 'Info.plist');
  return run('plutil', ['-extract', 'SatchelPreInstallBackup', 'raw', '-o', '-', plist], {
    encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'],
  }).status === 0;
}

/**
 * The folder of the backup the app made, or null for a profile without data.
 * Throws unless the app confirms it, so nothing is replaced without one.
 * @param {string} appPath @param {Runner} [run]
 */
export function backupThroughApp(appPath, run = spawnSync) {
  const result = run(join(appPath, 'Contents', 'MacOS', 'satchel'), ['--pre-install-backup'], {
    encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'], timeout: 15 * 60_000,
  });
  /** @type {{ status?: string, path?: string, error?: string }} */
  let answer = {};
  try {
    answer = JSON.parse(String(result.stdout).trim().split('\n').at(-1) ?? '');
  } catch { /* no answer is a failure below */ }
  if (result.status === 0 && answer.status === 'ok' && answer.path) return answer.path;
  if (result.status === 0 && answer.status === 'empty') return null;
  throw new Error(`Satchel could not back up its data (${answer.error ?? 'no answer'}). `
    + 'Open Satchel, let it read its keychain entry if it asks, quit it and retry. No app was replaced.');
}
