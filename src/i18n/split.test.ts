import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { keyIndex, mentionsInSource, messageKeys, repoRelative, repoRoot } from '../../scripts/i18n-graph.mjs';
import { SUBSETS } from '../../scripts/i18n-merge.mjs';
import {
  BACKEND_ERROR_BOUNDARY,
  FIRST_PAINT,
  IDLE_PREFETCH,
  LAZY_COMMAND_KEYS,
  OTHER_ENTRIES,
  STARTUP_BACKEND_ERROR_KEYS,
  computeSplit,
  moduleKeys,
  unanchoredKeyCalls,
  unanchoredReason,
} from '../../scripts/i18n-split.mjs';
import en from './en.json';
import startupDe from './startup.de.json';
import startupEn from './startup.en.json';

function keyPaths(value: unknown, trail: string[] = []): string[] {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return [trail.join('.')];
  return Object.entries(value as Record<string, unknown>)
    .flatMap(([key, child]) => keyPaths(child, [...trail, key]));
}

const allKeys = keyPaths(en);
const index = keyIndex(allKeys);
const split = computeSplit(allKeys);
const startup = new Set(split.startupKeys);
// `FIRST_PAINT` and friends are written with `/`; so is this, on Windows too.
const rel = (file: string) => repoRelative(file);

/*
 * The main window loads `startup.<locale>.json` before its first frame and
 * every other key as a chunk with the lazy code that needs it (ADR 0017). A
 * key in the wrong place shows up raw on screen, so these re-derive the
 * placement from the graph instead of trusting the generated files. They share
 * the split's own graph reading; the independent check is the raw-key crawl
 * over a mock production build (`tests/i18n-chunks.pw.ts`).
 */
describe('startup catalogue split', () => {
  /*
   * Two PRs that each pass can leave this stale on main together: one adds a
   * key to startup code, the other moves code. The fix is always the same.
   */
  it('ships the generated startup catalogue for the current code', () => {
    for (const [locale, catalogue] of [['en', startupEn], ['de', startupDe]] as const) {
      const shipped = new Set(keyPaths(catalogue));
      const missing = split.startupKeys.filter((key) => !shipped.has(key));
      const extra = [...shipped].filter((key) => !startup.has(key));
      if (missing.length || extra.length) {
        const list = (keys: string[]) => keys.slice(0, 8).join(', ') + (keys.length > 8 ? `, … (${keys.length})` : '');
        throw new Error(
          `src/i18n/startup.${locale}.json is stale; run \`pnpm i18n:build\`.`
            + (missing.length ? `\n  missing: ${list(missing)}` : '')
            + (extra.length ? `\n  extra: ${list(extra)}` : ''),
        );
      }
    }
  });

  it('carries every key code in the startup graph uses', () => {
    const missing = [...split.startupModules].flatMap((file) =>
      [...moduleKeys(file, index)].filter((key) => !startup.has(key)).map((key) => `${rel(file)}: ${key}`));
    expect(missing).toEqual([]);
  });

  it('gives every key lazy code uses a home loaded before that code runs', () => {
    const missing: string[] = [];
    for (const [boundary, chunk] of split.chunks) {
      const own = new Set(chunk.keys);
      for (const file of split.closures.get(boundary) ?? []) {
        for (const key of moduleKeys(file, index)) {
          if (!startup.has(key) && !own.has(key)) missing.push(`${rel(boundary)} > ${rel(file)}: ${key}`);
        }
      }
    }
    expect(missing).toEqual([]);
  });

  it('ships the strings of components that mount on every start with startup', () => {
    const byFile = new Map([...split.chunks.values()].map((chunk) => [rel(chunk.file), chunk]));
    for (const file of FIRST_PAINT) expect(byFile.get(file)?.keys, file).toEqual([]);
    for (const file of IDLE_PREFETCH) expect(byFile.get(file)?.keys.length, file).toBeGreaterThan(0);
  });

  it('places every key some window can use', () => {
    const lazy = new Set([...split.chunks.values()].flatMap((chunk) => chunk.keys));
    const referenced = messageKeys([...split.modules]);
    const homeless = [...referenced].filter((key) => index.has(key) && !startup.has(key) && !lazy.has(key));
    expect(homeless).toEqual([]);
  });

  it('keeps fallback backend keys in startup and routes all other backend errors to their lazy chunk', () => {
    const rust = ['src-tauri/src/commands/error.rs', 'crates/satchel-core/src/sync/remote_mutations.rs']
      .map((file) => readFileSync(path.join(repoRoot, file), 'utf8')).join('\n');
    const sent = new Set(rust.match(/backend\.errors\.[A-Za-z0-9_]+/g) ?? []);
    expect(sent.size).toBeGreaterThan(0);
    for (const key of STARTUP_BACKEND_ERROR_KEYS) expect(startup.has(key), key).toBe(true);
    const errorChunk = split.chunks.get(path.join(repoRoot, BACKEND_ERROR_BOUNDARY));
    expect(errorChunk).toBeDefined();
    const errorChunkKeys = new Set(errorChunk?.keys ?? []);
    expect([...sent].filter((key) => index.has(key) && !startup.has(key) && !errorChunkKeys.has(key))).toEqual([]);
    expect(allKeys.filter((key) => key.startsWith('backend.errors.') && !startup.has(key) && !errorChunkKeys.has(key))).toEqual([]);
  });

  it('ships each scoped command error with every lazy owner', () => {
    const chunks = [...split.chunks.values()];
    for (const [key, owners] of Object.entries(LAZY_COMMAND_KEYS)) {
      expect(index.has(key), key).toBe(true);
      expect(startup.has(key), `${key}: an owner is part of the startup graph`).toBe(false);
      for (const owner of [owners].flat()) {
        const carriers = chunks.filter((chunk) => split.closures.get(chunk.file)!.has(path.join(repoRoot, owner)));
        expect(carriers.length, `${owner} is in no lazy chunk`).toBeGreaterThan(0);
        for (const chunk of carriers) expect(chunk.keys, `${key} in ${rel(chunk.file)}`).toContain(key);
      }
    }
  });

  it('lists every module that names a scoped command error as its owner', () => {
    const unlisted = [...split.modules].flatMap((file) => [...messageKeys([file])]
      .filter((key) => key in LAZY_COMMAND_KEYS && ![LAZY_COMMAND_KEYS[key]!].flat().includes(rel(file)))
      .map((key) => `${rel(file)}: ${key}`));
    expect(unlisted).toEqual([]);
  });

  it('keeps startup well under half of the catalogue', () => {
    expect(
      split.startupKeys.length,
      'Startup holds most keys again: some import pulls lazy views into the static graph of main.ts. '
        + 'Find it with `node scripts/i18n-graph.mjs src/main.ts`.',
    ).toBeLessThan(allKeys.length / 2);
  });

  it('rejects t() calls whose key text the analysis cannot see', () => {
    expect(unanchoredKeyCalls(split.modules)).toEqual([]);
  });

  it.each([
    ["'mail.reply'", null],
    ['`thread.state.${state}`', null],
    ['labelKey', null],
    ['SECTION_KEYS[section]', null],
    ["wide ? 'a.b' : 'a.c'", null],
    ['`${prefix}.title`', 'template without a literal key head'],
    ["prefix + '.title'", 'key built with + (write a template with a literal head instead)'],
    ["'outbox.status.' + status", 'key built with + (write a template with a literal head instead)'],
    ['ok ? `${p}.a` : "x.y"', 'template without a literal key head'],
    ["['settings', id].join('.')", 'key built with join/concat (write a template with a literal head instead)'],
    ["'settings.'.concat(id)", 'key built with join/concat (write a template with a literal head instead)'],
    ['labels.joined', null],
  ])('judges the key argument %s', (argument, reason) => {
    expect(unanchoredReason(argument)).toBe(reason);
  });

  it('knows the same other windows as the subsets', () => {
    expect([...OTHER_ENTRIES].sort()).toEqual(Object.values(SUBSETS).flatMap((spec) => spec.entries).sort());
  });

  it('serves dev:mock the startup keys of the mock transport', () => {
    const mock = computeSplit(allKeys, { startupRoots: ['src/services/backend/mock.ts'] });
    expect(mock.startupKeys).toEqual(expect.arrayContaining(split.startupKeys));
    expect(mock.startupKeys).toContain('compose.reply.intro');
  });
});

describe('key mentions', () => {
  const fixture = keyIndex([
    'folders.inbox',
    'outbox.status.failed',
    'outbox.status.sending',
    'settings.notifications.scopeAll',
    'settings.notifications.scopeInbox',
    'settings.notifications.title',
    'mail.attachment.one',
    'mail.attachment.many',
    'ok',
  ]);

  /*
   * Settings section ids hold `-` (`provider-features`). A key regex without
   * it once let such a key used at startup pass every check.
   */
  it('sees keys whose segments hold a hyphen', () => {
    const hyphen = keyIndex(['settings.sections.provider-features.label', 'settings.sections.smart-folders.label']);
    const source = `t('settings.sections.provider-features.label'); const k = 'settings.sections.smart-folders.label';`;
    expect([...mentionsInSource(source, hyphen)].sort())
      .toEqual(['settings.sections.provider-features.label', 'settings.sections.smart-folders.label']);
    const file = path.join(mkdtempSync(path.join(tmpdir(), 'satchel-keys-')), 'startup.ts');
    writeFileSync(file, source);
    expect([...messageKeys([file])]).toEqual(['settings.sections.provider-features.label']);
    expect(unanchoredReason("'settings.sections.' + id")).not.toBeNull();
    expect(unanchoredReason('`settings.sections.${id}.label`')).toBeNull();
  });

  it('places every hyphenated catalogue key', () => {
    const lazy = new Set([...split.chunks.values()].flatMap((chunk) => chunk.keys));
    const hyphenated = allKeys.filter((key) => key.includes('-'));
    expect(hyphenated.length).toBeGreaterThan(0);
    expect(hyphenated.filter((key) => !startup.has(key) && !lazy.has(key))).toEqual([]);
  });

  it('counts a key kept in a table', () => {
    expect([...mentionsInSource(`const s = { labelKey: 'folders.inbox' };`, fixture)]).toEqual(['folders.inbox']);
  });

  it('counts every key under a concatenated or interpolated head', () => {
    expect([...mentionsInSource(`t('outbox.status.' + status)`, fixture)].sort())
      .toEqual(['outbox.status.failed', 'outbox.status.sending']);
    expect([...mentionsInSource('t(`outbox.status.${status}`)', fixture)].sort())
      .toEqual(['outbox.status.failed', 'outbox.status.sending']);
    expect([...mentionsInSource('t(`settings.notifications.scope${scope}`)', fixture)].sort())
      .toEqual(['settings.notifications.scopeAll', 'settings.notifications.scopeInbox']);
  });

  it('counts the leaves of a named subtree and top-level keys', () => {
    expect([...mentionsInSource(`te('mail.attachment')`, fixture)].sort())
      .toEqual(['mail.attachment.many', 'mail.attachment.one']);
    expect([...mentionsInSource(`t('ok')`, fixture)]).toEqual(['ok']);
  });

  it('ignores namespaces and strings that are not keys', () => {
    expect([...mentionsInSource(`router.push({ name: 'settings' }); fetch('mail.example.com');`, fixture)]).toEqual([]);
  });
});
