// @ts-check
// Dependency advisories, three ways (docs/RUST_SECURITY_AUDIT.md):
//   gate --base <ref>   fail only on advisories this change adds against <ref>
//   release             fail on vulnerabilities in what a release ships
//   report [--issue]    list everything, including vendored forks behind upstream;
//                       with --issue keep one tracking issue current
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { pathToFileURL } from 'node:url';

export const CARGO_LOCKFILES = ['Cargo.lock', 'fuzz/Cargo.lock'];
const NPM_FILES = ['package.json', 'pnpm-lock.yaml', 'pnpm-workspace.yaml'];
const NPM_SOURCE = 'pnpm-lock.yaml';
const NPM_LEVELS = new Set(['moderate', 'high', 'critical']);

// Desktop matrix of release.yml plus the mobile apps, all on default features.
/** @type {Record<string, string>} */
export const RELEASE_TARGETS = {
  'aarch64-apple-darwin': 'macOS arm64',
  'x86_64-apple-darwin': 'macOS x64',
  'x86_64-unknown-linux-gnu': 'Linux',
  'x86_64-pc-windows-msvc': 'Windows',
  'aarch64-linux-android': 'Android',
  'aarch64-apple-ios': 'iOS',
};

// Forks under [patch.crates-io], which `cargo update` never moves. lettre
// carries SMTP parsing and encoding fixes upstream, so a new release is listed.
/** @type {Record<string, string>} */
export const TRACKED_FORKS = { lettre: 'vendor/lettre/Cargo.toml' };

export const ISSUE_LABEL = 'dependency-advisories';
export const ISSUE_TITLE = 'Dependency advisories';
const IDS_MARKER = /<!-- advisory-ids: (\[.*?\]) -->/;

/**
 * @typedef {{
 *   source: string, package: string, version: string, id: string, aliases: string[],
 *   title: string, kind: string, patched: string, url: string,
 * }} Finding
 * @typedef {{
 *   advisory: { id: string, aliases?: string[], title: string } | null,
 *   package: { name: string, version: string }, versions?: { patched?: string[] },
 * }} CargoEntry
 * @typedef {{
 *   module_name: string, severity: string, github_advisory_id?: string, id?: number, cves?: string[],
 *   title: string, patched_versions?: string, url: string, findings?: { version: string }[],
 * }} PnpmAdvisory
 */

/** @param {Finding} f */
export const findingKey = (f) => `${f.source}|${f.package}|${f.id}`;

/**
 * Vulnerabilities plus unsound warnings; unmaintained and yanked stay out.
 * @param {any} json `cargo audit --json` output
 * @param {string} source lockfile path
 * @returns {Finding[]}
 */
export function parseCargoAudit(json, source) {
  /** @type {(entry: CargoEntry, kind: string) => Finding} */
  const toFinding = (entry, kind) => ({
    source,
    package: entry.package.name,
    version: entry.package.version,
    id: entry.advisory.id,
    aliases: entry.advisory.aliases ?? [],
    title: entry.advisory.title,
    kind,
    patched: entry.versions?.patched?.join(', ') || 'none',
    url: `https://rustsec.org/advisories/${entry.advisory.id}.html`,
  });
  /** @type {CargoEntry[]} */
  const list = json.vulnerabilities?.list ?? [];
  /** @type {CargoEntry[]} */
  const unsoundWarnings = json.warnings?.unsound ?? [];
  const vulns = list.map((v) => toFinding(v, 'vulnerability'));
  const unsound = unsoundWarnings
    .filter((w) => w.advisory)
    .map((w) => toFinding(w, 'unsound'));
  return [...vulns, ...unsound];
}

/**
 * @param {any} json `pnpm audit --json` output
 * @param {string} source
 * @returns {Finding[]}
 */
export function parsePnpmAudit(json, source) {
  /** @type {PnpmAdvisory[]} */
  const advisories = Object.values(json.advisories ?? {});
  return advisories
    .filter((a) => NPM_LEVELS.has(a.severity))
    .map((a) => ({
      source,
      package: a.module_name,
      version: [...new Set((a.findings ?? []).map((f) => f.version))].join(', '),
      id: a.github_advisory_id ?? String(a.id),
      aliases: a.cves ?? [],
      title: a.title,
      kind: a.severity,
      patched: a.patched_versions || 'none',
      url: a.url,
    }));
}

/**
 * @param {Finding[]} head
 * @param {Finding[]} base
 */
export function newFindings(head, base) {
  const known = new Set(base.map(findingKey));
  return head.filter((f) => !known.has(findingKey(f)));
}

/**
 * `cargo tree --prefix none -f '{p}'` lines to `name@version`.
 * @param {string} stdout
 */
export function parseCargoTree(stdout) {
  const packages = new Set();
  for (const line of stdout.split(/\r?\n/)) {
    const match = /^(\S+) v(\S+)/.exec(line);
    if (match) packages.add(`${match[1]}@${match[2]}`);
  }
  return packages;
}

/**
 * Which release targets carry each finding's package version.
 * @param {Finding[]} findings
 * @param {Record<string, Set<string>>} packagesByTarget
 * @returns {Map<string, string[]>} finding key to target labels
 */
export function shippedTargets(findings, packagesByTarget) {
  const shipped = new Map();
  for (const f of findings) {
    const targets = Object.entries(packagesByTarget)
      .filter(([, packages]) => packages.has(`${f.package}@${f.version}`))
      .map(([target]) => RELEASE_TARGETS[target] ?? target);
    if (targets.length > 0) shipped.set(findingKey(f), targets);
  }
  return shipped;
}

/**
 * `version` from the `[package]` section of a manifest.
 * @param {string} manifest
 */
export function packageVersion(manifest) {
  const section = manifest.split(/^\[package\]\s*$/m)[1]?.split(/^\[/m)[0] ?? '';
  const match = /^version\s*=\s*"([^"]+)"/m.exec(section);
  if (!match) throw new Error('manifest has no [package] version');
  return match[1];
}

/**
 * Numeric release parts only; a pre-release is no reason to move.
 * @param {string} left @param {string} right
 */
export function isBehind(left, right) {
  /** @param {string} version */
  const parts = (version) => version.split('-')[0].split('.').map((part) => {
    const n = Number(part);
    if (!Number.isInteger(n)) throw new Error(`unparseable version ${version}`);
    return n;
  });
  const [a, b] = [parts(left), parts(right)];
  for (let i = 0; i < Math.max(a.length, b.length); i += 1) {
    if ((a[i] ?? 0) !== (b[i] ?? 0)) return (a[i] ?? 0) < (b[i] ?? 0);
  }
  return false;
}

/**
 * A fork that upstream has released past, as an issue row.
 * @param {string} name @param {string} manifestPath @param {string} pinned @param {string} latest
 * @returns {Finding | null}
 */
export function forkFinding(name, manifestPath, pinned, latest) {
  if (!isBehind(pinned, latest)) return null;
  return {
    source: dirname(manifestPath),
    package: name,
    version: pinned,
    id: `upstream ${latest}`,
    aliases: [],
    title: `Review the release, then update the fork and ${dirname(manifestPath)}/SATCHEL_PATCH.md`,
    kind: 'fork behind upstream',
    patched: latest,
    url: `https://crates.io/crates/${name}/versions`,
  };
}

/** @param {string} body */
export function issueIds(body) {
  const match = IDS_MARKER.exec(body ?? '');
  if (!match) return [];
  try {
    return JSON.parse(match[1]);
  } catch {
    return [];
  }
}

/** @param {string} text */
const cell = (text) => text.replaceAll('|', '\\|').replaceAll('\n', ' ');

/**
 * @param {Finding[]} findings
 * @param {Map<string, string[]>} shipped finding key to where it ships
 */
export function renderIssue(findings, shipped) {
  const sorted = [...findings].sort((a, b) => findingKey(a).localeCompare(findingKey(b)));
  const ids = [...new Set(sorted.map(findingKey))];
  const rows = sorted.map((f) => {
    const where = shipped.get(findingKey(f));
    const aliases = f.aliases.length > 0 ? ` (${f.aliases.join(', ')})` : '';
    return `| \`${f.package}\` ${f.version} | ${f.source} | [${f.id}](${f.url})${cell(aliases)} | ${f.kind} | ${cell(f.patched)} | ${where ? where.join(', ') : 'no'} | ${cell(f.title)} |`;
  });
  return [
    `<!-- advisory-ids: ${JSON.stringify(ids)} -->`,
    'Kept current by the security audit workflow (`scripts/advisories.mjs report --issue`); it closes itself once the list is empty.',
    '',
    'Nothing here fails a build. PRs fail only on advisories they add, releases only on vulnerabilities in what they ship.',
    'Fix by updating the parent dependency, or document a dated exception in `.cargo/audit.toml` and `docs/RUST_SECURITY_AUDIT.md`.',
    'Rows of kind "fork behind upstream" are vendored forks with a newer upstream release.',
    '',
    '| Package | Lockfile | Advisory | Kind | Fixed in | Ships in | Title |',
    '| --- | --- | --- | --- | --- | --- | --- |',
    ...rows,
    '',
  ].join('\n');
}

/**
 * @param {{ number: number, body: string } | null} open
 * @param {Finding[]} findings
 * @returns {{ action: 'create' | 'update' | 'close' | 'none', added: string[] }}
 */
export function planIssue(open, findings) {
  const keys = [...new Set(findings.map(findingKey))];
  if (!open) return { action: keys.length > 0 ? 'create' : 'none', added: keys };
  if (keys.length === 0) return { action: 'close', added: [] };
  const known = new Set(issueIds(open.body));
  return { action: 'update', added: keys.filter((k) => !known.has(k)) };
}

// --- IO ---

/**
 * Runs an audit tool that exits non-zero when it finds something.
 * @param {string} command @param {string[]} args @param {string} cwd
 */
function runJson(command, args, cwd) {
  const result = spawnSync(command, args, { cwd, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
  let json;
  try {
    json = JSON.parse(result.stdout);
  } catch {
    throw new Error(`${command} ${args.join(' ')} gave no JSON (exit ${result.status}):\n${result.stderr}`);
  }
  if (json.error) throw new Error(`${command} ${args.join(' ')} failed: ${JSON.stringify(json.error)}`);
  return json;
}

/** @param {string} lockfile path relative to cwd */
function cargoAudit(lockfile) {
  return parseCargoAudit(runJson('cargo', ['audit', '--json', '--file', lockfile], process.cwd()), lockfile);
}

/** @param {string} dir @param {boolean} prod */
function pnpmAudit(dir, prod) {
  return parsePnpmAudit(runJson('pnpm', ['audit', '--json', ...(prod ? ['--prod'] : [])], dir), NPM_SOURCE);
}

/**
 * All findings for the tree under `root`; lockfiles missing there are skipped.
 * @param {string} root
 * @param {(path: string) => boolean} exists
 */
function collect(root, exists) {
  const findings = [];
  for (const lockfile of CARGO_LOCKFILES) {
    // The source stays the repo path so base and head findings compare.
    if (exists(lockfile)) findings.push(...cargoAudit(join(root, lockfile)).map((f) => ({ ...f, source: lockfile })));
  }
  if (exists('pnpm-lock.yaml')) findings.push(...pnpmAudit(root, false));
  return findings;
}

/** @param {string} ref */
function materialize(ref) {
  const dir = mkdtempSync(join(tmpdir(), 'satchel-advisories-'));
  /** @type {Set<string>} */
  const present = new Set();
  for (const path of [...CARGO_LOCKFILES, ...NPM_FILES]) {
    const shown = spawnSync('git', ['show', `${ref}:${path}`], { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
    if (shown.status !== 0) continue;
    mkdirSync(dirname(join(dir, path)), { recursive: true });
    writeFileSync(join(dir, path), shown.stdout);
    present.add(path);
  }
  return { dir, present };
}

/** @param {string} name */
async function latestRelease(name) {
  const response = await fetch(`https://crates.io/api/v1/crates/${name}`, {
    headers: { 'User-Agent': 'satchel-advisories (https://github.com/tbuck-software/satchel)' },
    signal: AbortSignal.timeout(20_000),
  });
  if (!response.ok) throw new Error(`crates.io answered ${response.status} for ${name}`);
  return (await response.json()).crate.max_stable_version;
}

async function forksBehind() {
  const rows = [];
  for (const [name, manifest] of Object.entries(TRACKED_FORKS)) {
    const row = forkFinding(name, manifest, packageVersion(readFileSync(manifest, 'utf8')), await latestRelease(name));
    if (row) rows.push(row);
  }
  return rows;
}

function releasePackages() {
  /** @type {Record<string, Set<string>>} */
  const byTarget = {};
  for (const target of Object.keys(RELEASE_TARGETS)) {
    const out = execFileSync('cargo', [
      'tree', '-p', 'satchel', '--locked', '--target', target, '--edges', 'normal,build',
      '--prefix', 'none', '--format', '{p}',
    ], { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, stdio: ['ignore', 'pipe', 'inherit'] });
    byTarget[target] = parseCargoTree(out);
  }
  return byTarget;
}

/** @param {Finding} f */
const describe = (f) => `${f.package} ${f.version} (${f.source}): ${f.id} ${f.kind}, fixed in ${f.patched} — ${f.title}`;

/** @param {string} base */
function gate(base) {
  const head = collect('.', () => true);
  const { dir, present } = materialize(base);
  let before;
  try {
    before = collect(dir, (path) => present.has(path));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
  const added = newFindings(head, before);
  for (const f of head) {
    if (!added.includes(f)) console.log(`::warning::Known advisory, tracked in the "${ISSUE_TITLE}" issue: ${describe(f)}`);
  }
  for (const f of added) console.log(`::error::This change adds an advisory: ${describe(f)}`);
  console.log(`${head.length} advisories in this tree, ${added.length} new against ${base}.`);
  return added.length === 0;
}

function release() {
  const vulns = cargoAudit('Cargo.lock').filter((f) => f.kind === 'vulnerability');
  const shipped = shippedTargets(vulns, releasePackages());
  const cargo = vulns.filter((f) => shipped.has(findingKey(f)));
  const npm = pnpmAudit('.', true);
  for (const f of cargo) console.log(`::error::Shipped in ${shipped.get(findingKey(f)).join(', ')}: ${describe(f)}`);
  for (const f of npm) console.log(`::error::Shipped in the frontend bundle: ${describe(f)}`);
  console.log(`${cargo.length + npm.length} vulnerabilities in the release.`);
  return cargo.length + npm.length === 0;
}

/** @param {string[]} args @param {string} [input] */
function gh(args, input) {
  return execFileSync('gh', args, { encoding: 'utf8', input });
}

/** @param {boolean} toIssue */
async function report(toIssue) {
  const advisories = collect('.', () => true);
  const shipped = shippedTargets(advisories.filter((f) => f.source === 'Cargo.lock'), releasePackages());
  for (const f of pnpmAudit('.', true)) shipped.set(findingKey(f), ['frontend']);
  const forks = await forksBehind();
  for (const f of forks) shipped.set(findingKey(f), ['all']);
  const findings = [...advisories, ...forks];
  const body = renderIssue(findings, shipped);
  if (!toIssue) {
    console.log(body);
    return true;
  }
  gh(['label', 'create', ISSUE_LABEL, '--color', 'B60205', '--force',
    '--description', 'Open security advisories in dependencies']);
  const open = JSON.parse(gh(['issue', 'list', '--label', ISSUE_LABEL, '--state', 'open',
    '--json', 'number,body', '--limit', '1']))[0] ?? null;
  const plan = planIssue(open, findings);
  const bodyArgs = ['--body-file', '-'];
  if (plan.action === 'create') {
    console.log(gh(['issue', 'create', '--title', ISSUE_TITLE, '--label', ISSUE_LABEL, ...bodyArgs], body));
  } else if (plan.action === 'update') {
    gh(['issue', 'edit', String(open.number), ...bodyArgs], body);
    if (plan.added.length > 0) {
      const added = findings.filter((f) => plan.added.includes(findingKey(f))).map((f) => `- ${describe(f)}`);
      gh(['issue', 'comment', String(open.number), ...bodyArgs], `New advisories:\n\n${added.join('\n')}\n`);
    }
    console.log(`Updated #${open.number}, ${plan.added.length} new.`);
  } else if (plan.action === 'close') {
    gh(['issue', 'close', String(open.number), '--comment', 'No open advisories left.']);
    console.log(`Closed #${open.number}.`);
  } else {
    console.log('No advisories.');
  }
  return true;
}

async function main() {
  const [mode, ...rest] = process.argv.slice(2);
  let ok;
  if (mode === 'gate') {
    const base = rest[rest.indexOf('--base') + 1];
    if (!rest.includes('--base') || !base) throw new Error('gate needs --base <ref>');
    ok = gate(base);
  } else if (mode === 'release') {
    ok = release();
  } else if (mode === 'report') {
    ok = await report(rest.includes('--issue'));
  } else {
    throw new Error('usage: advisories.mjs gate --base <ref> | release | report [--issue]');
  }
  if (!ok) process.exit(1);
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) await main();
