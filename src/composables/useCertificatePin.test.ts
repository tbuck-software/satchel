import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const trustLocal = vi.fn();
const undoPin = vi.fn();
vi.mock('@/services/backend/certificatePins', () => ({
  backendTrustLocalCertificate: (...args: unknown[]) => trustLocal(...args),
  backendUndoCertificatePin: (...args: unknown[]) => undoPin(...args),
}));
const rerun = vi.fn();
vi.mock('@/stores/certificateTrust', () => ({ useCertificateTrustStore: () => ({ rerun }) }));

import { trustRejectedCertificate, useCertificatePin } from './useCertificatePin';

const accepted = {
  protocol: 'smtp', host: '127.0.0.1', port: '1025', fingerprint: 'AA:BB',
  reason: 'pinChanged' as const, subject: null, issuer: null, notBefore: null, notAfter: null,
  exceptionAllowed: false, pinAllowed: true,
};
const shown = { protocol: 'smtp', host: '127.0.0.1', port: 1025, fingerprint: 'AA:BB' };

describe('pinning a local certificate from the dialog', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    trustLocal.mockReset().mockResolvedValue(shown);
    undoPin.mockReset().mockResolvedValue(true);
    rerun.mockReset();
  });

  it('confirms exactly the refused server, and undo hands the same one back', async () => {
    const undo = await useCertificatePin().pin('acc-1', accepted);
    expect(trustLocal).toHaveBeenCalledWith({ account_id: 'acc-1', ...shown });
    expect(rerun).toHaveBeenLastCalledWith('acc-1', accepted);

    await undo();
    expect(undoPin).toHaveBeenCalledWith({ account_id: 'acc-1', ...shown });
    expect(rerun).toHaveBeenLastCalledWith('acc-1');
  });

  it('confirms for a setup session before the account exists', async () => {
    await trustRejectedCertificate(accepted, { setupId: 'setup-1' });
    expect(trustLocal).toHaveBeenCalledWith({ setup_id: 'setup-1', ...shown });
  });
});
