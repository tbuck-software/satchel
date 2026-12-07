// @ts-check
// Decides whether a release may reuse the CI result of its source commit.
import { execFileSync } from 'node:child_process';
import { appendFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

/**
 * @typedef {{ status: string, conclusion: string | null, created_at: string, html_url?: string }} CiRun
 * @param {CiRun[]} runs ci.yml push runs for one commit, any order
 * @returns {{ action: 'reuse' | 'wait' | 'fail' | 'fallback', reason: string }}
 */
export function decideCi(runs) {
  if (runs.length === 0) return { action: 'fallback', reason: 'no CI push run exists for this commit' };
  const latest = [...runs].sort((a, b) => b.created_at.localeCompare(a.created_at))[0];
  if (latest.status !== 'completed') return { action: 'wait', reason: `CI is ${latest.status}` };
  if (latest.conclusion === 'success') return { action: 'reuse', reason: 'CI passed on this commit' };
  return { action: 'fail', reason: `CI ${latest.conclusion ?? 'ended without a result'} on this commit` };
}

/** @param {string} repository @param {string} sha @returns {CiRun[]} */
function fetchRuns(repository, sha) {
  const out = execFileSync('gh', [
    'api', `repos/${repository}/actions/workflows/ci.yml/runs?head_sha=${sha}&event=push&per_page=20`,
    '--jq', '.workflow_runs',
  ], { encoding: 'utf8' });
  return JSON.parse(out);
}

/** @param {string} name @param {string} value */
function output(name, value) {
  if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `${name}=${value}\n`);
}

async function main() {
  const repository = process.env.REPOSITORY;
  const sha = process.env.SOURCE_SHA;
  if (!repository || !sha) throw new Error('REPOSITORY and SOURCE_SHA are required');
  const deadline = Date.now() + Number(process.env.CI_WAIT_MINUTES ?? 75) * 60_000;
  for (;;) {
    const decision = decideCi(fetchRuns(repository, sha));
    console.log(`${decision.action}: ${decision.reason}`);
    if (decision.action === 'wait') {
      if (Date.now() > deadline) throw new Error('Timed out waiting for CI on the source commit');
      await new Promise((resolve) => setTimeout(resolve, 60_000));
      continue;
    }
    if (decision.action === 'fail') process.exit(1);
    output('reuse', String(decision.action === 'reuse'));
    return;
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) await main();
