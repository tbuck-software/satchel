import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

const prepare = fileURLToPath(new URL('./prepare-release.mjs', import.meta.url));
const STABLE_SOURCE = '1'.repeat(40);
const NIGHTLY_SOURCE = '2'.repeat(40);
const FAILED_SOURCE = '3'.repeat(40);
const QUOTED = `<!-- satchel-source:${'4'.repeat(40)} -->`;

/**
 * Runs the preparation against a fake GitHub: 0.1.2 and a rolling nightly are
 * published, and a failed build left the tag v0.1.3 without a release.
 * @param {'stable' | 'nightly'} channel
 */
function preparePlan(channel) {
  const root = mkdtempSync(join(tmpdir(), 'satchel-prepare-release-'));
  try {
    /** @param {string[]} args */
    const git = (...args) => execFileSync('git', ['-c', 'user.name=Test', '-c', 'user.email=test@example.com', '-c', 'commit.gpgsign=false', ...args], { cwd: root, stdio: 'pipe' });
    git('init', '-q');
    git('commit', '-q', '--allow-empty', '-m', 'fix: current main');
    mkdirSync(join(root, 'bin'));
    writeFileSync(join(root, 'package.json'), JSON.stringify({ version: '0.1.0' }));
    const releases = {
      // Commit text may quote a marker, even on its own line.
      latest: { tag_name: 'v0.1.2', body: `- fix: \`${QUOTED}\`\n${QUOTED}\n\n<!-- satchel-source:${STABLE_SOURCE} -->\n` },
      // A body edited on the website comes back with CRLF line ends.
      'tags/nightly': { tag_name: 'nightly', body: `${QUOTED}\r\n<!-- satchel-source:${NIGHTLY_SOURCE} -->\r\n` },
    };
    writeFileSync(join(root, 'bin/gh'), `#!${process.execPath}
const args = process.argv.slice(2);
const releases = ${JSON.stringify(releases)};
const path = args.find(arg => arg.startsWith('repos/'));
if (path.includes('/releases/')) {
  console.log(JSON.stringify(releases[path.split('/releases/')[1]]));
} else if (path.includes('/matching-refs/')) {
  const tag = decodeURIComponent(path.split('/matching-refs/tags/')[1]);
  console.log(JSON.stringify(tag === 'v0.1.3' ? [{ ref: 'refs/tags/v0.1.3', object: { type: 'commit', sha: '${FAILED_SOURCE}' } }] : []));
} else {
  const sha = args.find(arg => arg.startsWith('sha=')).slice(4);
  console.log(JSON.stringify({ object: { type: 'commit', sha } }));
}
`, { mode: 0o700 });
    execFileSync(process.execPath, [prepare], {
      cwd: root,
      stdio: 'pipe',
      env: {
        ...process.env,
        PATH: `${join(root, 'bin')}:${process.env.PATH}`,
        GITHUB_REPOSITORY: 'tbuck-software/satchel',
        GITHUB_REF: 'refs/heads/main',
        GITHUB_RUN_NUMBER: '42',
        GITHUB_OUTPUT: join(root, 'github-output'),
        RELEASE_CHANNEL: channel,
        RELEASE_FORCE: '',
      },
    });
    return JSON.parse(readFileSync(join(root, 'output/release-plan.json'), 'utf8'));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

describe('where the release notes start', () => {
  it('is the published stable release, not the tag a failed build left', () => {
    const plan = preparePlan('stable');
    expect(plan.tag).toBe('v0.1.4');
    expect(plan.previous).toBe(STABLE_SOURCE);
  });

  it('is the rolling nightly release on the nightly channel', () => {
    const plan = preparePlan('nightly');
    expect(plan.tag).toBe('v0.1.3-nightly.42');
    expect(plan.previous).toBe(NIGHTLY_SOURCE);
  });
});
