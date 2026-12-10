import { composerBackupPersistence } from '@/persistence/composerBackup';
import { backendSweepRecoveryAttachments } from '@/services/backend/composer';

/** Removes the recovery files no stored copy names any more. Run at startup. */
export async function sweepRecoveryFiles(): Promise<void> {
  const keys = composerBackupPersistence.keys();
  // Not knowing the copies is no reason to delete their files.
  if (keys === null) return;
  await backendSweepRecoveryAttachments(keys)
    .catch((error) => console.warn('recovery file sweep failed', error));
}
