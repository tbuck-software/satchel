import { describe, expect, it } from 'vitest';
import {
  findingKey,
  forkFinding,
  isBehind,
  issueIds,
  newFindings,
  packageVersion,
  parseCargoAudit,
  parseCargoTree,
  parsePnpmAudit,
  planIssue,
  renderIssue,
  shippedTargets,
} from './advisories.mjs';

/** @param {string} id @param {string} [title] */
const advisory = (id, title = 'Something unsound') => ({ id, aliases: [`GHSA-${id}`], title });

const cargoJson = {
  vulnerabilities: {
    list: [{
      advisory: advisory('RUSTSEC-2026-0691', 'Guest can abort host'),
      package: { name: 'wasmtime', version: '48.0.11' },
      versions: { patched: ['>=48.0.12, <49.0.0', '>=51.0.2'] },
    }],
  },
  warnings: {
    unsound: [{ kind: 'unsound', advisory: advisory('RUSTSEC-2024-0429'), package: { name: 'glib', version: '0.18.5' }, versions: { patched: ['>=0.20.0'] } }],
    unmaintained: [{ kind: 'unmaintained', advisory: advisory('RUSTSEC-2026-0543'), package: { name: 'chrono', version: '0.4.0' } }],
    yanked: [{ kind: 'yanked', advisory: /** @type {null} */ (null), package: { name: 'serde', version: '1.0.0' } }],
  },
};

const pnpmJson = {
  advisories: {
    1: { module_name: 'semver', severity: 'moderate', github_advisory_id: 'GHSA-rfgr-cjwv-66j6', cves: ['CVE-1'], title: 'ReDoS', patched_versions: '>=7.8.6', url: 'https://example.test/a', findings: [{ version: '7.8.5' }, { version: '7.8.5' }] },
    2: { module_name: 'tiny', severity: 'low', github_advisory_id: 'GHSA-low', title: 'Low', patched_versions: '>=2', url: 'u', findings: /** @type {{ version: string }[]} */ ([]) },
  },
};

describe('parseCargoAudit', () => {
  it('keeps vulnerabilities and unsound warnings, drops unmaintained and yanked', () => {
    const findings = parseCargoAudit(cargoJson, 'Cargo.lock');
    expect(findings.map((f) => [f.package, f.id, f.kind])).toEqual([
      ['wasmtime', 'RUSTSEC-2026-0691', 'vulnerability'],
      ['glib', 'RUSTSEC-2024-0429', 'unsound'],
    ]);
    expect(findings[0].patched).toBe('>=48.0.12, <49.0.0, >=51.0.2');
  });

  it('accepts a clean report', () => {
    expect(parseCargoAudit({ vulnerabilities: { list: [] }, warnings: {} }, 'Cargo.lock')).toEqual([]);
  });
});

describe('parsePnpmAudit', () => {
  it('keeps moderate and above, one row per advisory', () => {
    const findings = parsePnpmAudit(pnpmJson, 'pnpm-lock.yaml');
    expect(findings).toHaveLength(1);
    expect(findings[0]).toMatchObject({ package: 'semver', version: '7.8.5', id: 'GHSA-rfgr-cjwv-66j6', kind: 'moderate' });
  });
});

describe('newFindings', () => {
  it('ignores advisories the base already had, even at another version', () => {
    const base = parseCargoAudit(cargoJson, 'Cargo.lock').map((f) => ({ ...f, version: '48.0.10' }));
    expect(newFindings(parseCargoAudit(cargoJson, 'Cargo.lock'), base)).toEqual([]);
  });

  it('reports what the change adds, per lockfile', () => {
    const head = [...parseCargoAudit(cargoJson, 'Cargo.lock'), ...parseCargoAudit(cargoJson, 'fuzz/Cargo.lock')];
    const added = newFindings(head, parseCargoAudit(cargoJson, 'Cargo.lock'));
    expect(added.map(findingKey)).toEqual([
      'fuzz/Cargo.lock|wasmtime|RUSTSEC-2026-0691',
      'fuzz/Cargo.lock|glib|RUSTSEC-2024-0429',
    ]);
  });
});

describe('shippedTargets', () => {
  it('matches package and version against each release target', () => {
    const tree = parseCargoTree('glib v0.18.5\nglib v0.18.5 (*)\nsatchel v0.1.0 (/src-tauri)\nwasmtime v48.0.10\n');
    const shipped = shippedTargets(parseCargoAudit(cargoJson, 'Cargo.lock'), {
      'x86_64-unknown-linux-gnu': tree,
      'aarch64-apple-darwin': new Set(['satchel@0.1.0']),
    });
    expect([...shipped]).toEqual([['Cargo.lock|glib|RUSTSEC-2024-0429', ['Linux']]]);
  });
});

describe('tracking issue', () => {
  const findings = parseCargoAudit(cargoJson, 'Cargo.lock');

  it('embeds the advisory keys it lists', () => {
    const body = renderIssue(findings, new Map([['Cargo.lock|glib|RUSTSEC-2024-0429', ['Linux']]]));
    expect(issueIds(body)).toEqual(['Cargo.lock|glib|RUSTSEC-2024-0429', 'Cargo.lock|wasmtime|RUSTSEC-2026-0691']);
    expect(body).toContain('| `glib` 0.18.5 | Cargo.lock |');
    expect(body).toContain('| Linux |');
  });

  it('creates an issue only when there is something to track', () => {
    expect(planIssue(null, findings).action).toBe('create');
    expect(planIssue(null, []).action).toBe('none');
  });

  it('updates with the advisories that are new since the last run', () => {
    const open = { number: 7, body: renderIssue(findings.slice(0, 1), new Map()) };
    expect(planIssue(open, findings)).toEqual({ action: 'update', added: ['Cargo.lock|glib|RUSTSEC-2024-0429'] });
    expect(planIssue(open, findings.slice(0, 1))).toEqual({ action: 'update', added: [] });
  });

  it('closes once everything is fixed', () => {
    expect(planIssue({ number: 7, body: renderIssue(findings, new Map()) }, []).action).toBe('close');
  });

  it('treats an issue body without keys as knowing nothing', () => {
    expect(issueIds('edited by hand')).toEqual([]);
    expect(planIssue({ number: 7, body: 'edited by hand' }, findings).added).toHaveLength(2);
  });
});

describe('vendored forks', () => {
  it('reads the [package] version, not a dependency version', () => {
    const manifest = '[package]\nname = "lettre"\nversion = "0.11.24"\n\n[dependencies.base64]\nversion = "0.22"\n';
    expect(packageVersion(manifest)).toBe('0.11.24');
    expect(() => packageVersion('[dependencies]\nversion = "1"\n')).toThrow();
  });

  it('compares numeric release parts and ignores pre-releases', () => {
    expect(isBehind('0.11.24', '0.11.26')).toBe(true);
    expect(isBehind('0.11.24', '0.12.0')).toBe(true);
    expect(isBehind('0.11.24', '0.11.24')).toBe(false);
    expect(isBehind('0.11.24', '0.11.24-rc.1')).toBe(false);
    expect(isBehind('0.12.0', '0.11.26')).toBe(false);
    expect(() => isBehind('0.11.x', '0.11.26')).toThrow();
  });

  it('becomes an issue row keyed by the upstream release', () => {
    expect(forkFinding('lettre', 'vendor/lettre/Cargo.toml', '0.11.24', '0.11.24')).toBeNull();
    const row = forkFinding('lettre', 'vendor/lettre/Cargo.toml', '0.11.24', '0.11.26');
    expect(row && findingKey(row)).toBe('vendor/lettre|lettre|upstream 0.11.26');
    expect(row?.title).toContain('vendor/lettre/SATCHEL_PATCH.md');
  });
});
