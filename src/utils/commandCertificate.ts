import { t } from '@/i18n/runtime';
import { backendErrorStringParam } from '@/utils/backendErrors';
import { certificateRejection, type CertificateRejection } from './certificateRejection';

/**
 * The certificate rejection behind a failed command. Its `message` is already a
 * sentence, so the facts are read from the cause, bare or wrapped as `reason`.
 */
export function commandCertificateRejection(error: unknown): CertificateRejection | null {
  const sent = error instanceof Error ? error.cause ?? error.message : error;
  const raw = typeof sent === 'string' ? sent : JSON.stringify(sent) ?? '';
  return certificateRejection(raw) ?? certificateRejection(backendErrorStringParam(raw, 'reason'));
}

/** What to do about the certificate of a server on this computer. */
export function localCertificateDetail({ host, reason }: CertificateRejection): string {
  return reason === 'pinChanged'
    ? t('certificates.local.changedDetail', { host })
    : t('certificates.local.detail', { host });
}
