// Not re-exported by the barrel: only lazy surfaces import it, so startup does not carry it.
import { invoke } from './core';
import type { CertificatePinDto as WireCertificatePinDto } from './generated/app/commands/tls_exceptions/CertificatePinDto';
import type { LocalCertificateInput as WireLocalCertificateInput } from './generated/app/commands/tls_exceptions/LocalCertificateInput';

/** A certificate pinned for a mail server on this computer. */
export type BackendCertificatePin = WireCertificatePinDto;

/** One server's certificate, as refused or pinned. */
export type BackendLocalCertificate = WireLocalCertificateInput;

export async function backendTrustLocalCertificate(
  input: BackendLocalCertificate,
): Promise<BackendCertificatePin> {
  return invoke<BackendCertificatePin>('trust_local_certificate', { input });
}

export async function backendUndoCertificatePin(input: BackendLocalCertificate): Promise<boolean> {
  return invoke<boolean>('undo_certificate_pin', { input });
}

/** Forgets what an abandoned account setup confirmed. */
export async function backendDiscardCertificateSetup(setupId: string): Promise<void> {
  return invoke<void>('discard_certificate_setup', { setupId });
}

export async function backendListCertificatePins(): Promise<BackendCertificatePin[]> {
  return invoke<BackendCertificatePin[]>('list_certificate_pins');
}

export async function backendRemoveCertificatePin(pin: BackendCertificatePin): Promise<boolean> {
  return invoke<boolean>('remove_certificate_pin', {
    accountId: pin.account_id,
    protocol: pin.protocol,
    host: pin.host,
    port: pin.port,
  });
}
