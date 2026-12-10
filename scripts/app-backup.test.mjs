// @vitest-environment node

import { describe, expect, it, vi } from 'vitest';
import { appCanBackUp, backupThroughApp, SECURITY_PROMPT_NOTE } from './app-backup.mjs';

/** @param {number | null} status */
const answer = (status, stdout = '') => vi.fn(
  /** @type {import('./app-backup.mjs').Runner} */ (_command, _args, _options) => ({ status, stdout }),
);

describe('pre-install backup by the installed app', () => {
  it('asks only an app that says it can', () => {
    const can = answer(0, 'true\n');
    expect(appCanBackUp('/Applications/Satchel.app', can)).toBe(true);
    expect(can.mock.calls[0][1]).toContain('SatchelPreInstallBackup');
    // An older app has no such key and must never be started with the flag.
    expect(appCanBackUp('/Applications/Satchel.app', answer(1))).toBe(false);
  });

  it('returns the folder the app reports', () => {
    const run = answer(0, 'log line\n{"status":"ok","path":"/backups/pre-install-1"}\n');
    expect(backupThroughApp('/Applications/Satchel.app', run)).toBe('/backups/pre-install-1');
    expect(run.mock.calls[0].slice(0, 2)).toEqual([
      '/Applications/Satchel.app/Contents/MacOS/satchel', ['--pre-install-backup'],
    ]);
    expect(backupThroughApp('/A.app', answer(0, '{"status":"empty"}'))).toBeNull();
  });

  it.each([
    [1, '{"status":"error","error":"backend.errors.keychainPromptPending"}'],
    [0, ''],
    [0, '{"status":"ok"}'],
    [null, '{"status":"ok","path":"/p"}'],
  ])('stops the installation without a confirmed backup (%s %s)', (status, stdout) => {
    expect(() => backupThroughApp('/A.app', answer(status, stdout))).toThrow('No app was replaced');
  });

  it('never recommends granting "security" for good', () => {
    expect(SECURITY_PROMPT_NOTE).toContain('Choose "Allow", not "Always Allow"');
  });
});
