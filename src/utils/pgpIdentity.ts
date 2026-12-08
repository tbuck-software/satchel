import type { BackendPgpKey } from '@/services/backend';

/**
 * The normal form of a bare sender address (an account or alias): local part as
 * written, domain lowercase ASCII with IDN labels as punycode. It matches the
 * backend's `Mailbox` form for such addresses, so keys are compared exactly
 * against `BackendPgpKey.mailboxes` and never parsed here.
 */
export function senderMailbox(address: string): string {
  const trimmed = address.trim();
  const at = trimmed.lastIndexOf('@');
  if (at <= 0 || at === trimmed.length - 1) return trimmed;
  const domain = trimmed.slice(at + 1);
  let ascii = domain.toLowerCase();
  try {
    // The URL host parser applies the same UTS 46 mapping as the backend.
    ascii = new URL(`http://${domain}`).hostname || ascii;
  } catch {
    // Keep the lowercase form.
  }
  return `${trimmed.slice(0, at)}@${ascii}`;
}

export function canSignFor(key: BackendPgpKey, mailbox: string): boolean {
  return key.key_type === 'private'
    && key.can_sign
    && !key.is_expired
    && key.mailboxes.includes(mailbox);
}
