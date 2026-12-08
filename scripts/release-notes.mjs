// @ts-check
// Release notes from the Conventional Commits between two refs:
//   node scripts/release-notes.mjs <previous-ref> [<ref>]
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

/** @typedef {{sha: string, subject: string, body: string}} Commit */

const SECTIONS = /** @type {const} */ ([
  ['breaking', 'Breaking changes'],
  ['feat', 'Features'],
  ['fix', 'Fixes'],
  ['perf', 'Performance'],
  ['refactor', 'Refactoring'],
  ['docs', 'Documentation'],
  ['build', 'Build and dependencies'],
  ['other', 'Other changes'],
]);
const SKIPPED = new Set(['chore', 'ci', 'test']);
// GitHub rejects release bodies over 125000 characters.
const MAX_LENGTH = 100_000;

// A code span, a backtick run that opens none, "<", or a mention.
const MARKUP = /(?<!`)(`+)(?!`)[\s\S]*?(?<!`)\1(?!`)|(`+)|<|(?<!\w)@[\w/-]+(?:\.[\w-]+)*/g;

/**
 * Commit text must neither open an HTML comment (the notes carry the source
 * marker) nor notify whoever an `@word` happens to name.
 * @param {string} text
 */
function inert(text) {
  return text.replace(MARKUP, (match, span, loose) => {
    // Entities show literally inside code, but the marker is matched in the raw body.
    if (span) return match.replaceAll('<!--', '<! --');
    if (loose) return '\\`'.repeat(loose.length);
    return match === '<' ? '&lt;' : `\`${match}\``;
  });
}

/** @param {Commit[]} commits */
export function formatReleaseNotes(commits) {
  /** @type {Map<string, Map<string, string>>} */
  const groups = new Map();
  for (const { sha, subject, body } of commits) {
    const match = /^([a-z]+)(?:\(([^)]*)\))?(!)?:\s*(.+)$/i.exec(subject.trim());
    const type = match?.[1].toLowerCase() ?? '';
    const breaking = Boolean(match?.[3]) || /^BREAKING[ -]CHANGE:/m.test(body);
    if (!breaking && SKIPPED.has(type)) continue;
    const section = breaking ? 'breaking' : SECTIONS.some(([key]) => key === type) ? type : 'other';
    const scope = match?.[2] ? `**${inert(match[2])}:** ` : '';
    const line = scope + inert(match ? match[4] : subject.trim());
    const lines = groups.get(section) ?? new Map();
    if (!lines.has(line)) lines.set(line, `- ${line} (${sha.slice(0, 8)})`);
    groups.set(section, lines);
  }

  let notes = '';
  let omitted = 0;
  for (const [key, title] of SECTIONS) {
    const lines = [...(groups.get(key)?.values() ?? [])];
    if (!lines.length) continue;
    let heading = `${notes ? '\n' : ''}### ${title}\n\n`;
    for (const line of lines) {
      if (omitted || notes.length + heading.length + line.length >= MAX_LENGTH) {
        omitted += 1;
        continue;
      }
      notes += `${heading}${line}\n`;
      heading = '';
    }
  }
  if (omitted) notes += `\nAnd ${omitted} more changes.\n`;
  return notes;
}

/**
 * Non-merge commits reachable from `to` but not from `from`, oldest first.
 * @param {string} from @param {string} to @param {string} [cwd]
 * @returns {Commit[]}
 */
export function commitsBetween(from, to, cwd = process.cwd()) {
  const log = execFileSync('git', ['log', '--no-merges', '--reverse', '--format=%H%x00%s%x00%b%x00', `${from}..${to}`, '--'], {
    cwd, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, stdio: ['ignore', 'pipe', 'pipe'],
  });
  const fields = log.split('\0');
  /** @type {Commit[]} */
  const commits = [];
  for (let index = 0; index + 2 < fields.length; index += 3) {
    commits.push({ sha: fields[index].trim(), subject: fields[index + 1], body: fields[index + 2] });
  }
  return commits;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [from, to = 'HEAD'] = process.argv.slice(2);
  if (!from) {
    console.error('Usage: node scripts/release-notes.mjs <previous-ref> [<ref>]');
    process.exit(2);
  }
  process.stdout.write(formatReleaseNotes(commitsBetween(from, to)));
}
