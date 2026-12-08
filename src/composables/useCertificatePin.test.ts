import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const trustLocal = vi.fn();
const removePin = vi.fn();
vi.mock('@/services/backend/certificatePins', () => ({
  backendTrustLocalCertificate: (...args: unknown[]) => trustLocal(...args),
  backendRemoveCertificatePin: (...args: unknown[]) => removePin(...args),
}));
const rerun = vi.fn();
vi.mock('@/stores/certificateTrust', () => ({ useCertificateTrustStore: () => ({ rerun }) }));

import { useCertificatePin } from './useCertificatePin';

const accepted = {
  protocol: 'imap', host: '127.0.0.1', port: '1143', login: 'me@proton.test', fingerprint: 'AA:BB',
  reason: 'pinChanged' as const, subject: null, issuer: null, notBefore: null, notAfter: null,
  exceptionAllowed: false, pinAllowed: true,
};

describe('pinning a local certificate from the dialog', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    trustLocal.mockReset().mockResolvedValue([
      { host: '127.0.0.1', port: 1143 },
      { host: '127.0.0.1', port: 1025 },
    ]);
    removePin.mockReset().mockResolvedValue(true);
    rerun.mockReset();
  });

  it('sends what was shown, and undo removes every pin it added', async () => {
    const undo = await useCertificatePin().pin('acc-1', accepted);
    expect(trustLocal).toHaveBeenCalledWith({
      account_id: 'acc-1', host: '127.0.0.1', port: 1143, login: 'me@proton.test', fingerprint: 'AA:BB',
    });
    expect(rerun).toHaveBeenLastCalledWith('acc-1', accepted);

    await undo();
    expect(removePin.mock.calls).toEqual([['acc-1', '127.0.0.1', 1143], ['acc-1', '127.0.0.1', 1025]]);
    expect(rerun).toHaveBeenLastCalledWith('acc-1');
  });
});
