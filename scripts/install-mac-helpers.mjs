/**
 * @param {string} processList
 * @param {string} targetApp
 * @param {string} mainBinary
 */
export function processListContainsApp(processList, targetApp, mainBinary) {
  const expected = `${targetApp}/Contents/MacOS/${mainBinary}`;
  const translocated = `${targetApp.split('/').at(-1)}/Contents/MacOS/${mainBinary}`;
  return processList
    .split('\n')
    .map((line) => line.trim())
    .some((command) => {
      if (command === expected || command.startsWith(`${expected} `)) return true;
      // Quarantine hides the original app path, but preserves its exact bundle name.
      const prefix = /^\/(?:private\/)?var\/folders\/[^/]+\/[^/]+\/T\/AppTranslocation\/[^/]+\/d\//.exec(command);
      if (!prefix) return false;
      const relative = command.slice(prefix[0].length);
      return relative === translocated || relative.startsWith(`${translocated} `);
    });
}

/** @param {{ channel: string, branch: string, status: string, allowUnstable: boolean }} options */
export function stableInstallProblem({ channel, branch, status, allowUnstable }) {
  if (channel !== 'stable' || allowUnstable) return null;
  if (branch !== 'main' || status.trim()) {
    return 'Stable installs require a clean main checkout. Use the daily channel, or pass --allow-unstable-stable-install to deliberately override the guard.';
  }
  return null;
}

/**
 * @param {string} tag
 * @param {string} existingRevision
 * @param {string} revision
 */
export function versionTagProblem(tag, existingRevision, revision) {
  return existingRevision && existingRevision !== revision
    ? `${tag} already identifies another commit. Bump the release version before installing; release tags are immutable.`
    : null;
}

/** Certificate kinds whose designated requirement survives a rebuild, best first. */
const STABLE_IDENTITY_KINDS = ['Developer ID Application:', 'Apple Development:'];

/**
 * The identities in `security find-identity -v -p codesigning` output.
 * @param {string} output
 */
export function codesigningIdentities(output) {
  return output.split('\n').flatMap((line) => {
    const match = /^\s*\d+\)\s+([0-9A-F]{40})\s+"(.+)"\s*$/.exec(line);
    return match ? [{ hash: match[1] ?? '', name: match[2] ?? '' }] : [];
  });
}

/**
 * What to sign a local install with. `requested` (SATCHEL_CODESIGN_IDENTITY) is
 * a name or hash, or "-" to ask for ad-hoc.
 * @param {string} output
 * @param {string | undefined} requested
 * @returns {{ identity: { hash: string, name: string } | null, problem: string | null }}
 */
export function chooseSigningIdentity(output, requested) {
  const wanted = requested?.trim();
  if (wanted === '-') return { identity: null, problem: null };
  const identities = codesigningIdentities(output);
  if (wanted) {
    const identity = identities.find((entry) => entry.hash === wanted.toUpperCase() || entry.name === wanted);
    return identity
      ? { identity, problem: null }
      : { identity: null, problem: 'SATCHEL_CODESIGN_IDENTITY matches no valid code signing identity. See `security find-identity -v -p codesigning`.' };
  }
  const identity = STABLE_IDENTITY_KINDS
    .map((kind) => identities.find((entry) => entry.name.startsWith(kind)))
    .find((entry) => entry !== undefined);
  return { identity: identity ?? null, problem: null };
}

/**
 * `codesign` arguments for the staged bundle. A real identity gets the hardened
 * runtime and entitlements of a release; a local install is not notarized, so
 * it needs no timestamp server.
 * @param {{ hash: string } | null} identity
 * @param {string} appPath
 * @param {string} entitlements
 */
export function codesignArguments(identity, appPath, entitlements) {
  return identity
    ? ['--force', '--deep', '--options', 'runtime', '--entitlements', entitlements, '--timestamp=none', '--sign', identity.hash, appPath]
    : ['--force', '--deep', '--sign', '-', appPath];
}
