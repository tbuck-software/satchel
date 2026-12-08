import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import {
  backendListDefaultPgpKeys,
  backendListPgpKeys,
  backendListPgpSenderIdentities,
  backendResolvePgpIdentities,
  backendPgpEngineStatus,
  backendCommandsAvailable,
  type BackendPgpEngineStatus,
  type BackendPgpKey,
} from '@/services/backend';
import { canSignFor } from '@/utils/pgpIdentity';

export type PgpSigningUnavailable = 'preference-unknown' | 'no-key' | 'locked';
export type PgpSigningChoice =
  | { key: BackendPgpKey; reason: null }
  | { key: null; reason: PgpSigningUnavailable };

export const usePgpStore = defineStore('pgp', () => {
  const keys = ref<BackendPgpKey[]>([]);
  const engine = ref<BackendPgpEngineStatus | null>(null);
  const loading = ref(false);
  const defaultKeys = ref<Record<string, string>>({});
  /** The key list or the defaults could not be read; Refresh retries them. */
  const keysFailed = ref(false);
  const defaultsFailed = ref(false);
  const sendersFailed = ref(false);
  /** Configured sender address to its backend-normalized identity. */
  const senderIdentities = ref<Record<string, string>>({});
  /** Typed addresses (recipients) to their backend identity; '' once the backend named none. */
  const recipientIdentities = ref<Record<string, string>>({});
  /** Any read failed: the cache may be stale, so nothing selects a key. */
  const unreadable = computed(() => keysFailed.value || defaultsFailed.value || sendersFailed.value);

  const privateKeys = computed(() => keys.value.filter((key) => key.key_type === 'private'));
  const publicKeys = computed(() => keys.value.filter((key) => key.key_type === 'public'));

  /**
   * Signing needs a key that is unlocked for this session — Satchel never
   * stores a usable passphrase, so a locked key cannot sign.
   */
  const unlockedPrivateKeys = computed(() => privateKeys.value.filter((key) => key.is_unlocked));

  /** PGP is offered when the selected in-process or optional CLI engine works. */
  const available = computed(() => engine.value?.available === true);

  async function load() {
    if (!backendCommandsAvailable()) return;
    loading.value = true;
    try {
      const [loadedKeys, status, defaults, senders] = await Promise.all([
        backendListPgpKeys().then((rows) => ({ rows }), () => null),
        backendPgpEngineStatus().catch(() => null),
        backendListDefaultPgpKeys().then((rows) => ({ rows }), () => null),
        backendListPgpSenderIdentities().then((rows) => ({ rows }), () => null),
      ]);
      keysFailed.value = loadedKeys === null;
      defaultsFailed.value = defaults === null;
      sendersFailed.value = senders === null;
      if (senders) {
        senderIdentities.value = Object.fromEntries(senders.rows.map((row) => [row.address, row.identity]));
      }
      if (loadedKeys) keys.value = loadedKeys.rows;
      engine.value = status;
      if (defaults) {
        // The backend keys its preferences by normalized mailbox.
        defaultKeys.value = Object.fromEntries(defaults.rows.map((row) => [row.address, row.key_id]));
      }
    } finally {
      loading.value = false;
    }
  }

  /**
   * The unlocked private key that signs for `address`: the one the user chose
   * for it, else another key that speaks for it. Every candidate must name the
   * sender identity, be able to sign and be unexpired. While any read has failed
   * nothing signs: a stale cache must not pick a key.
   */
  function signingChoice(address: string): PgpSigningChoice {
    if (unreadable.value) return { key: null, reason: 'preference-unknown' };
    const mailbox = senderIdentities.value[address.trim()];
    if (!mailbox) return { key: null, reason: 'no-key' };
    const candidates = privateKeys.value.filter((key) => canSignFor(key, mailbox));
    if (candidates.length === 0) return { key: null, reason: 'no-key' };
    const chosen = defaultKeys.value[mailbox];
    const ordered = [...candidates].sort(
      (left, right) => Number(right.id === chosen) - Number(left.id === chosen),
    );
    const key = ordered.find((candidate) => candidate.is_unlocked);
    return key ? { key, reason: null } : { key: null, reason: 'locked' };
  }

  function signingKeyFor(address: string): BackendPgpKey | null {
    return signingChoice(address).key;
  }

  /** Asks the backend for the identity of addresses not asked about yet. */
  async function resolveIdentities(addresses: string[]) {
    if (!backendCommandsAvailable()) return;
    const wanted = [...new Set(addresses.map((address) => address.trim()))].filter(
      (address) => address && !(address in recipientIdentities.value),
    );
    if (wanted.length === 0) return;
    try {
      const rows = await backendResolvePgpIdentities(wanted);
      const next = { ...recipientIdentities.value };
      for (const address of wanted) next[address] = '';
      for (const row of rows) next[row.address] = row.identity;
      recipientIdentities.value = next;
    } catch {
      // Asked again with the next change; until then no key counts as present.
    }
  }

  /** A usable public key whose backend mailboxes include the recipient's identity. */
  function hasKeyFor(email: string): boolean {
    const identity = recipientIdentities.value[email.trim()];
    if (!identity) return false;
    return keys.value.some(
      (key) => key.can_encrypt && !key.is_expired && key.mailboxes.includes(identity),
    );
  }

  return {
    keys,
    engine,
    loading,
    keysFailed,
    defaultsFailed,
    sendersFailed,
    senderIdentities,
    unreadable,
    privateKeys,
    publicKeys,
    unlockedPrivateKeys,
    defaultKeys,
    signingChoice,
    signingKeyFor,
    available,
    load,
    recipientIdentities,
    resolveIdentities,
    hasKeyFor,
  };
});

