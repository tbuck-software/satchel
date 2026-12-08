import type { BackendPgpKey } from '@/services/backend';

/**
 * Whether a key may sign for a sender identity. Identities come from the
 * backend (`BackendPgpKey.mailboxes`, `BackendPgpSenderIdentity.identity`) and
 * are compared as plain strings; nothing here parses or normalizes an address.
 */
export function canSignFor(key: BackendPgpKey, identity: string): boolean {
  return key.key_type === 'private'
    && key.can_sign
    && !key.is_expired
    && key.mailboxes.includes(identity);
}
