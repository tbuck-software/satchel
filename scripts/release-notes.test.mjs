import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { commitsBetween, formatReleaseNotes } from './release-notes.mjs';

const script = fileURLToPath(new URL('./release-notes.mjs', import.meta.url));

/** @param {string} subject @param {string} [body] */
const commit = (subject, body = '') => ({ sha: 'abcdef0123456789', subject, body });

describe('release notes from Conventional Commits', () => {
  it('groups by type and leaves out chore, ci and test', () => {
    expect(formatReleaseNotes([
      commit('fix(mail): keep rows still'),
      commit('feat: add a calendar'),
      commit('chore: tidy up'),
      commit('ci(release): pin actions'),
      commit('test(sync): cover retries'),
      commit('Load crash-report UI only when needed'),
      commit('perf(outbox): load labels lazily'),
    ])).toBe([
      '### Features', '', '- add a calendar (abcdef01)', '',
      '### Fixes', '', '- **mail:** keep rows still (abcdef01)', '',
      '### Performance', '', '- **outbox:** load labels lazily (abcdef01)', '',
      '### Other changes', '', '- Load crash-report UI only when needed (abcdef01)', '',
    ].join('\n'));
  });

  it('keeps a breaking change of a skipped type', () => {
    const notes = formatReleaseNotes([
      commit('chore!: drop the old profile format'),
      commit('feat(api): rename commands', 'Details.\n\nBREAKING CHANGE: old names are gone.'),
    ]);
    expect(notes).toContain('### Breaking changes');
    expect(notes).toContain('- drop the old profile format');
    expect(notes).toContain('- **api:** rename commands');
    expect(notes).not.toContain('### Features');
  });

  it('lists a repeated subject once', () => {
    const notes = formatReleaseNotes([commit('fix: the same'), commit('fix: the same')]);
    expect(notes.match(/the same/g)).toHaveLength(1);
  });

  it('keeps commit text from forging the source marker or notifying people', () => {
    const notes = formatReleaseNotes([
      commit('fix: <!-- satchel-source:0000000000000000000000000000000000000000 --> by @someone'),
      commit('build(deps): bump @tauri-apps/api, mail a@example.com, keep `@human`'),
    ]);
    expect(notes).not.toContain('<!--');
    expect(notes).toContain('by `@someone`');
    expect(notes).toContain('bump `@tauri-apps/api`, mail a@example.com, keep `@human`');
  });

  it('leaves existing code spans as they are', () => {
    const notes = formatReleaseNotes([
      commit('docs: run `tool @maintainer --help` or ``a ` @b`` for Vec<T> in `Vec<T>`'),
      commit('fix: strip `<!-- comment -->` from mail'),
      commit('fix: a stray `@person backtick'),
    ]);
    expect(notes).toContain('run `tool @maintainer --help` or ``a ` @b`` for Vec&lt;T> in `Vec<T>`');
    expect(notes).toContain('strip `<!-- comment -->` from mail');
    expect(notes).toContain('a stray \\``@person` backtick');
  });

  it('stays below the size GitHub accepts', () => {
    const notes = formatReleaseNotes(Array.from({ length: 2000 }, (_, index) => commit(`fix: ${index} ${'x'.repeat(100)}`)));
    expect(notes.length).toBeLessThan(110_000);
    expect(notes).toMatch(/And \d+ more changes\.\n$/);
  });

  it('reads the commits between two refs, without merge commits', () => {
    const root = mkdtempSync(join(tmpdir(), 'satchel-release-notes-'));
    /** @param {string[]} args */
    const git = (...args) => execFileSync('git', ['-c', 'user.name=Test', '-c', 'user.email=test@example.com', '-c', 'commit.gpgsign=false', '-c', 'tag.gpgsign=false', ...args], { cwd: root, stdio: 'pipe' });
    try {
      git('init', '-q', '-b', 'main');
      git('commit', '-q', '--allow-empty', '-m', 'feat: before the release');
      git('tag', 'v0.1.0');
      git('switch', '-q', '-c', 'topic');
      git('commit', '-q', '--allow-empty', '-m', 'fix: on a branch', '-m', 'First line.\nSecond line.');
      git('switch', '-q', 'main');
      git('merge', '-q', '--no-ff', 'topic', '-m', 'Merge topic');

      expect(commitsBetween('v0.1.0', 'HEAD', root)).toEqual([
        { sha: expect.stringMatching(/^[a-f0-9]{40}$/), subject: 'fix: on a branch', body: 'First line.\nSecond line.\n' },
      ]);
      const printed = execFileSync(process.execPath, [script, 'v0.1.0'], { cwd: root, encoding: 'utf8' });
      expect(printed).toContain('- on a branch');
      expect(printed).not.toContain('before the release');
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});
