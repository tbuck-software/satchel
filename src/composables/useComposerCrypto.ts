import { computed, ref, watch, type Ref } from 'vue';
import { usePgpStore } from '@/stores/pgp';
import { useSmimeStore } from '@/stores/smime';

export type ComposerCryptoMethod = 'none' | 'smime' | 'pgp';

export type ComposerCryptoTranslator = (
  key: string,
  params?: Record<string, string | number>,
) => string;

export interface ComposerCryptoOptions {
  to: Ref<string[]>;
  cc: Ref<string[]>;
  bcc: Ref<string[]>;
  fromAddress: Ref<string>;
  t: ComposerCryptoTranslator;
}

/**
 * Calls `onChange` when a settled answer changes. A pending address says
 * nothing, so a restored draft keeps its choices until there is a real answer.
 */
function watchSettled<T>(
  value: Ref<T>,
  pending: Ref<boolean>,
  initial: T,
  onChange: (value: T) => void,
) {
  let last = initial;
  watch(
    [value, pending],
    () => {
      if (pending.value || value.value === last) return;
      last = value.value;
      onChange(last);
    },
    { immediate: true },
  );
}

/**
 * Owns the message-level S/MIME/PGP policy for the composer.
 *
 * The backend accepts either S/MIME or PGP, never both. This composable keeps
 * that invariant, derives recipient gating from the stores, and exposes only
 * the controls and payload values the composer needs.
 */
export function useComposerCrypto(options: ComposerCryptoOptions) {
  const smimeStore = useSmimeStore();
  const pgpStore = usePgpStore();

  const smimeSignCertId = ref<string | null>(null);
  const smimeEncrypt = ref(false);
  const pgpSignKeyId = ref<string | null>(null);
  const pgpEncrypt = ref(false);

  const allRecipients = computed(() => [
    ...options.to.value,
    ...options.cc.value,
    ...options.bcc.value,
  ]);
  const identityOf = (email: string): string | undefined =>
    pgpStore.recipientIdentities[email.trim()];
  /** An address the backend has not answered for yet: "no key" is not known. */
  const recipientsPending = computed(() =>
    allRecipients.value.some((email) => email.trim() !== '' && identityOf(email) === undefined),
  );
  // Configured senders are loaded up front, so switching between them is immediate.
  const fromIdentity = computed(
    () => pgpStore.senderIdentities[options.fromAddress.value.trim()]
      ?? identityOf(options.fromAddress.value),
  );
  const senderPending = computed(
    () => options.fromAddress.value.trim() !== '' && fromIdentity.value === undefined,
  );
  const smimeSigningCert = computed(() => smimeStore.privateCertFor(fromIdentity.value));
  const missingSmimeRecipients = computed(() =>
    allRecipients.value.filter((email) => !smimeStore.certFor(identityOf(email))),
  );
  const canSmimeEncrypt = computed(
    () => allRecipients.value.length > 0 && missingSmimeRecipients.value.length === 0,
  );

  watch(
    () => [...allRecipients.value, options.fromAddress.value],
    (list) => void pgpStore.resolveIdentities(list),
    { immediate: true },
  );
  const pgpSigning = computed(() => pgpStore.signingChoice(options.fromAddress.value));
  const pgpSigningKey = computed(() => pgpSigning.value.key);
  const missingPgpRecipients = computed(() =>
    allRecipients.value.filter((email) => !pgpStore.hasKeyFor(email)),
  );
  const canPgpEncrypt = computed(
    () => pgpStore.available && allRecipients.value.length > 0 && missingPgpRecipients.value.length === 0,
  );

  /** PGP and S/MIME selections are mutually exclusive. */
  const cryptoMethod = ref<ComposerCryptoMethod>('none');

  /** Whether the chosen certificate is known to name the current From. */
  const smimeSigner = computed<'none' | 'pending' | 'confirmed' | 'foreign'>(() => {
    const certId = smimeSignCertId.value;
    if (!certId) return 'none';
    if (!smimeStore.loaded || !options.fromAddress.value.trim() || senderPending.value) {
      return 'pending';
    }
    return smimeStore.privateCertSpeaksFor(certId, fromIdentity.value) ? 'confirmed' : 'foreign';
  });
  watch(smimeSigner, (signer) => {
    if (signer === 'foreign') smimeSignCertId.value = null;
  });

  // Unreadable keys keep a restored signing choice; Send waits (`signingBlocked`).
  watch([pgpSigningKey, () => pgpStore.unreadable], ([key, unreadable]) => {
    if (!unreadable && pgpSignKeyId.value && pgpSignKeyId.value !== key?.id) {
      pgpSignKeyId.value = null;
    }
  });
  /** A chosen signature that cannot be vouched for yet holds Send back. */
  const signingBlocked = computed(
    () => (cryptoMethod.value === 'pgp' && Boolean(pgpSignKeyId.value) && pgpStore.unreadable)
      || (cryptoMethod.value === 'smime' && !['none', 'confirmed'].includes(smimeSigner.value)),
  );

  watchSettled(canSmimeEncrypt, recipientsPending, false, (canEncrypt) => {
    if (!canEncrypt) smimeEncrypt.value = false;
  });

  watchSettled(canPgpEncrypt, recipientsPending, false, (canEncrypt) => {
    if (!canEncrypt) pgpEncrypt.value = false;
  });

  watch(cryptoMethod, () => {
    smimeSignCertId.value = null;
    smimeEncrypt.value = false;
    pgpSignKeyId.value = null;
    pgpEncrypt.value = false;
  });

  const cryptoOptions = computed(() => [
    { value: 'none' as const, label: options.t('common.none') },
    { value: 'smime' as const, label: 'S/MIME' },
    {
      value: 'pgp' as const,
      label: 'PGP',
      disabled: !pgpStore.available,
      title: pgpStore.available ? undefined : options.t('compose.crypto.pgpUnavailable'),
    },
  ]);

  const canSignSelected = computed(() =>
    cryptoMethod.value === 'smime'
      ? Boolean(smimeSigningCert.value)
      : cryptoMethod.value === 'pgp'
        ? Boolean(pgpSigningKey.value)
        : false,
  );

  const canEncryptSelected = computed(() =>
    cryptoMethod.value === 'smime'
      ? canSmimeEncrypt.value
      : cryptoMethod.value === 'pgp'
        ? canPgpEncrypt.value
        : false,
  );

  const cryptoSign = computed({
    get: () =>
      cryptoMethod.value === 'smime'
        ? Boolean(smimeSignCertId.value)
        : cryptoMethod.value === 'pgp'
          ? Boolean(pgpSignKeyId.value)
          : false,
    set: (value: boolean) => {
      if (cryptoMethod.value === 'smime') {
        smimeSignCertId.value = value && smimeSigningCert.value ? smimeSigningCert.value.id : null;
      } else if (cryptoMethod.value === 'pgp') {
        pgpSignKeyId.value = value && pgpSigningKey.value ? pgpSigningKey.value.id : null;
      }
    },
  });

  const cryptoEncrypt = computed({
    get: () =>
      cryptoMethod.value === 'smime'
        ? smimeEncrypt.value
        : cryptoMethod.value === 'pgp'
          ? pgpEncrypt.value
          : false,
    set: (value: boolean) => {
      if (cryptoMethod.value === 'smime') smimeEncrypt.value = value && canSmimeEncrypt.value;
      else if (cryptoMethod.value === 'pgp') pgpEncrypt.value = value && canPgpEncrypt.value;
    },
  });

  const cryptoHint = computed(() => {
    const parts: string[] = [];
    if (cryptoMethod.value === 'smime') {
      if (smimeSigner.value === 'pending') {
        parts.push(options.t('compose.crypto.smimeSignerPending'));
      } else if (!smimeSigningCert.value) {
        parts.push(options.t('compose.crypto.noSmimeCertificate'));
      }
      if (!canSmimeEncrypt.value) {
        parts.push(
          allRecipients.value.length === 0
            ? options.t('compose.crypto.addRecipientsFirst')
            : options.t('compose.crypto.missingSmimeCertificates', {
                recipients: missingSmimeRecipients.value.join(', '),
              }),
        );
      }
    } else if (cryptoMethod.value === 'pgp') {
      if (!pgpSigningKey.value) {
        const reason = pgpSigning.value.reason;
        parts.push(
          options.t(
            reason === 'locked'
              ? 'compose.crypto.pgpKeyLocked'
              : reason === 'preference-unknown'
                ? 'compose.crypto.pgpPreferenceUnknown'
                : 'compose.crypto.noPgpKey',
          ),
        );
      }
      if (!canPgpEncrypt.value) {
        parts.push(
          allRecipients.value.length === 0
            ? options.t('compose.crypto.addRecipientsFirst')
            : options.t('compose.crypto.missingPgpKeys', {
                recipients: missingPgpRecipients.value.join(', '),
              }),
        );
      }
    }
    return parts.join(' ');
  });

  /** Rejects when the PGP keys or preferences are unreadable, so the composer offers its retry. */
  async function load(): Promise<unknown[]> {
    const results = await Promise.all([smimeStore.load(), pgpStore.load()]);
    if (pgpStore.unreadable) {
      throw new Error(options.t('compose.crypto.pgpPreferenceUnknown'));
    }
    return results;
  }

  return {
    load,
    smimeSignCertId,
    smimeEncrypt,
    pgpSignKeyId,
    pgpEncrypt,
    cryptoMethod,
    cryptoOptions,
    canSignSelected,
    canEncryptSelected,
    cryptoSign,
    cryptoEncrypt,
    cryptoHint,
    signingBlocked,
  };
}
