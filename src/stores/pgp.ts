import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import {
  backendListDefaultPgpKeys,
  backendListPgpKeys,
  backendPgpEngineStatus,
  backendCommandsAvailable,
  type BackendPgpEngineStatus,
  type BackendPgpKey,
} from '@/services/backend';
import { canSignFor, senderMailbox } from '@/utils/pgpIdentity';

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
      const [loadedKeys, status, defaults] = await Promise.all([
        backendListPgpKeys().then((rows) => ({ rows }), () => null),
        backendPgpEngineStatus().catch(() => null),
        backendListDefaultPgpKeys().then((rows) => ({ rows }), () => null),
      ]);
      keysFailed.value = loadedKeys === null;
      defaultsFailed.value = defaults === null;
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
   * sender, be able to sign and be unexpired. While either read has failed
   * nothing signs: a stale cache must not pick a key.
   */
  function signingChoice(address: string): PgpSigningChoice {
    if (defaultsFailed.value || keysFailed.value) return { key: null, reason: 'preference-unknown' };
    const mailbox = senderMailbox(address);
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

  /** Public key present for this recipient, matched via the key's user IDs. */
  function hasKeyFor(email: string): boolean {
    const needle = asciiLowercase(email.trim());
    if (!needle) return false;
    return keys.value.some((key) =>
      key.can_encrypt && !key.is_expired && key.user_ids.some((userId) => {
        const normalized = asciiLowercase(userId.trim());
        return normalized === needle || normalized.includes(`<${needle}>`);
      }),
    );
  }

  return {
    keys,
    engine,
    loading,
    keysFailed,
    defaultsFailed,
    privateKeys,
    publicKeys,
    unlockedPrivateKeys,
    defaultKeys,
    signingChoice,
    signingKeyFor,
    available,
    load,
    hasKeyFor,
  };
});

function asciiLowercase(value: string): string {
  return value.replace(/[A-Z]/g, (character) => character.toLowerCase());
}
