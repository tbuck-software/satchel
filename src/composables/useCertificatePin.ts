import { backendRemoveCertificatePin, backendTrustLocalCertificate } from '@/services/backend/certificatePins';
import { useCertificateTrustStore } from '@/stores/certificateTrust';
import type { CertificateRejection } from '@/utils/certificateRejection';

/** Pins the certificate a connection ran into. Setup has no account yet. */
export function trustRejectedCertificate(rejection: CertificateRejection, accountId?: string) {
  return backendTrustLocalCertificate({
    account_id: accountId,
    host: rejection.host,
    port: Number(rejection.port),
    login: rejection.login ?? '',
    fingerprint: rejection.fingerprint,
  });
}

/** Pinning from the certificate dialog; kept out of the store, which loads at startup. */
export function useCertificatePin() {
  const trust = useCertificateTrustStore();

  /** Pins the certificate and returns the undo. */
  async function pin(accountId: string, accepted: CertificateRejection): Promise<() => Promise<void>> {
    // The same certificate is pinned on the other local server, so two may come back.
    const pins = await trustRejectedCertificate(accepted, accountId);
    trust.rerun(accountId, accepted);
    return async () => {
      for (const added of pins) await backendRemoveCertificatePin(accountId, added.host, added.port);
      trust.rerun(accountId);
    };
  }

  return { pin };
}
