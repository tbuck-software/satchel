// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from 'vitest';
import { setPersistenceStorageProvider } from '@/persistence';
import { sweepRecoveryFiles } from './sweepRecoveryFiles';

const sweep = vi.hoisted(() => vi.fn(async (_keys: string[]) => {}));
vi.mock('@/services/backend/composer', () => ({ backendSweepRecoveryAttachments: sweep }));

beforeEach(() => { sweep.mockClear(); localStorage.clear(); });

it('names every stored copy to the sweep', async () => {
  localStorage.setItem('satchel.composer.backup.v2:composer-a', '{}');
  await sweepRecoveryFiles();
  expect(sweep).toHaveBeenCalledExactlyOnceWith(['composer-a']);
});

it('deletes nothing when the stored copies cannot be listed', async () => {
  const restore = setPersistenceStorageProvider(() => null);
  try {
    await sweepRecoveryFiles();
    expect(sweep).not.toHaveBeenCalled();
  } finally { restore(); }
});
