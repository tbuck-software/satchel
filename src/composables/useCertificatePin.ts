import {
  backendDiscardCertificateSetup,
  backendTrustLocalCertificate,
  backendUndoCertificatePin,
  type BackendLocalCertificate,
} from '@/services/backend/certificatePins';
import { useCertificateTrustStore } from '@/stores/certificateTrust';
import { backendErrorKey } from '@/utils/backendErrors';
import type { CertificateRejection } from '@/utils/certificateRejection';

/** Whose server refused: a stored account's, or one still being set up. */
export type CertificateOwner = { accountId: string } | { setupId: string };

function localCertificate(rejection: CertificateRejection, owner: CertificateOwner): BackendLocalCertificate {
  return {
    ...('accountId' in owner ? { account_id: owner.accountId } : { setup_id: owner.setupId }),
    protocol: rejection.protocol as BackendLocalCertificate['protocol'],
    host: rejection.host,
    port: Number(rejection.port),
    fingerprint: rejection.fingerprint,
    refusal_id: rejection.refusalId,
  };
}

/** The refusal was taken back or replaced: nothing was granted, connect again to see the current one. */
export function isStaleRefusal(error: unknown): boolean {
  return backendErrorKey(error) === 'backend.errors.tlsExceptionNoRejection';
}

/** Pins the certificate a connection ran into. */
export function trustRejectedCertificate(rejection: CertificateRejection, owner: CertificateOwner) {
  return backendTrustLocalCertificate(localCertificate(rejection, owner));
}

/** Drops what an abandoned account setup confirmed or was refused. */
export function discardCertificateSetup(setupId: string): void {
  void backendDiscardCertificateSetup(setupId).catch(() => undefined);
}

/** Pinning from the certificate dialog; kept out of the store, which loads at startup. */
export function useCertificatePin() {
  const trust = useCertificateTrustStore();

  /** Pins the certificate and returns the undo. */
  async function pin(accountId: string, accepted: CertificateRejection): Promise<() => Promise<void>> {
    try {
      await trustRejectedCertificate(accepted, { accountId });
    } catch (error) {
      // Connecting again shows what the server presents now.
      if (isStaleRefusal(error)) trust.rerun(accountId);
      throw error;
    }
    trust.rerun(accountId, accepted);
    return async () => {
      // The backend restores the certificate this one replaced.
      await backendUndoCertificatePin(localCertificate(accepted, { accountId }));
      trust.rerun(accountId);
    };
  }

  return { pin };
}
