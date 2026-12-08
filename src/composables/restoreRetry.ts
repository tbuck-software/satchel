/**
 * What a restore does when the restored rows could not be read, loaded on first
 * use so the startup bundle does not carry it.
 */
import type { useThreadsStore } from '@/stores/threads';
import type { useToast } from '@/composables/useToast';
import { t } from '@/i18n/runtime';

/** A row still to be shown, and whether it has been taken out again since its restore. */
interface UnshownRow {
  id: string;
  removed: (id: string) => boolean;
}

interface RestoreRetryContext {
  threads: ReturnType<typeof useThreadsStore>;
  toast: ReturnType<typeof useToast>;
  restorePlace: (ids: string[]) => Promise<void>;
}

/**
 * The restore itself stands; only the list could not be read. Offers a retry
 * and makes one of its own once writes go quiet, without moving the cursor:
 * by then the reader may be somewhere else.
 */
export function offerRestoreRetry(
  { threads, toast, restorePlace }: RestoreRetryContext,
  ids: string[],
  removed: (id: string) => boolean,
) {
  const rows: UnshownRow[] = ids.map((id) => ({ id, removed }));
  const stillWanted = (all: UnshownRow[]) => all.filter((row) => !row.removed(row.id)).map((row) => row.id);
  const reload = async (all: UnshownRow[]) => {
    const wanted = stillWanted(all);
    return wanted.length === 0 || await threads.ensureThreadsLoaded(wanted, { refreshLoaded: true }) !== false;
  };
  // Batched Undo hands in the rows of several restores, each with its own guard.
  const retry = async (items: unknown[]) => {
    const all = items as UnshownRow[];
    if (!await reload(all)) return false;
    await restorePlace(stillWanted(all));
    return true;
  };
  const toastId = toast.warning(t('thread.result.restoreNotShown'), {
    timeout: 30_000,
    action: {
      label: t('common.retry'),
      handler: () => retry(rows),
      batch: { key: 'restore:reload', items: rows, handler: retry },
    },
  });
  void threads.whenListWritesQuiet()
    .then(() => reload(rows))
    .then((loaded) => { if (loaded) toast.dismiss(toastId); });
}
