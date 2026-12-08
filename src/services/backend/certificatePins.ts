// Not re-exported by the barrel: only lazy surfaces import it, so startup does not carry it.
import { invoke } from './core';
import type { CertificatePinDto as WireCertificatePinDto } from './generated/app/commands/tls_exceptions/CertificatePinDto';
import type { TrustLocalCertificateInput as WireTrustLocalCertificateInput } from './generated/app/commands/tls_exceptions/TrustLocalCertificateInput';

/** A certificate pinned for a mail server on this computer. */
export type BackendCertificatePin = WireCertificatePinDto;

export async function backendTrustLocalCertificate(
  input: WireTrustLocalCertificateInput,
): Promise<BackendCertificatePin[]> {
  return invoke<BackendCertificatePin[]>('trust_local_certificate', { input });
}

export async function backendListCertificatePins(): Promise<BackendCertificatePin[]> {
  return invoke<BackendCertificatePin[]>('list_certificate_pins');
}

export async function backendRemoveCertificatePin(accountId: string, host: string, port: number): Promise<boolean> {
  return invoke<boolean>('remove_certificate_pin', { accountId, host, port });
}
