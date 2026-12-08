import type { BackendPgpKey } from '@/services/backend';

/** Mirrors `extract_email_address` in satchel-core: angle brackets win, quoted names are skipped. */
function extractMailbox(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  let quoted = false;
  let escaped = false;
  let current: string | null = null;
  for (const character of trimmed) {
    if (escaped) {
      escaped = false;
    } else if (character === '\\' && quoted) {
      escaped = true;
    } else if (character === '"' && current === null) {
      quoted = !quoted;
    } else if (quoted) {
      continue;
    } else if (character === '<') {
      current = '';
    } else if (character === '>') {
      if (current !== null && current.trim()) return current.trim();
      current = null;
    } else if (current !== null) {
      current += character;
    }
  }
  for (const token of trimmed.split(/[\s,;]+/)) {
    const candidate = token.replace(/^[<>()[\]{}"':]+|[<>()[\]{}"':]+$/g, '');
    const at = candidate.indexOf('@');
    if (at > 0 && at + 1 < candidate.length && /[.-]/.test(candidate.slice(at + 1))) return candidate;
  }
  return null;
}

/** The local part is case-sensitive; only the domain is folded (RFC 5321). */
export function normalizeMailbox(raw: string): string {
  const mailbox = extractMailbox(raw) ?? raw.trim();
  const at = mailbox.lastIndexOf('@');
  if (at < 0) return mailbox;
  return `${mailbox.slice(0, at).trim()}@${mailbox.slice(at + 1).trim().toLowerCase()}`;
}

export function mailboxMatches(left: string, right: string): boolean {
  const a = normalizeMailbox(left);
  const b = normalizeMailbox(right);
  return a.includes('@') && a === b;
}

/** A key speaks for an address through a user ID naming that mailbox. */
export function keySpeaksFor(key: Pick<BackendPgpKey, 'user_ids'>, address: string): boolean {
  const from = extractMailbox(address);
  if (!from) return false;
  return key.user_ids.some((userId) => {
    const mailbox = extractMailbox(userId);
    return mailbox !== null && mailboxMatches(mailbox, from);
  });
}

export function canSignFor(key: BackendPgpKey, address: string): boolean {
  return key.key_type === 'private' && key.can_sign && !key.is_expired && keySpeaksFor(key, address);
}
