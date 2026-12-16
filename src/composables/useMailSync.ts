import { computed, ref } from 'vue';
import { useConnectionStore } from '@/stores/connection';
import { useMailboxesStore } from '@/stores/mailboxes';
import { useThreadsStore } from '@/stores/threads';
import { useToast } from '@/composables/useToast';
import { backendRunImapSync } from '@/services/backend';
import { transportErrorCause } from '@/utils/transportLabels';
import { t } from '@/i18n/runtime';

// The sidebar and command palette share an in-flight manual request, including
// the interval before the backend publishes its first connection event.
const pending = ref(false);

let imapSyncInFlight: ReturnType<typeof backendRunImapSync> | null = null;

/** One sync at a time; a manual request never rides on an automatic run, which skipped rejected accounts. */
export function runImapSyncOnce(manual = false): ReturnType<typeof backendRunImapSync> {
  if (imapSyncInFlight && !manual) return imapSyncInFlight;
  const run: ReturnType<typeof backendRunImapSync> = backendRunImapSync({ manual }).finally(() => {
    if (imapSyncInFlight === run) imapSyncInFlight = null;
  });
  imapSyncInFlight = run;
  return run;
}

export function useMailSync() {
  const connection = useConnectionStore();
  const toast = useToast();
  const syncing = computed(() => pending.value || connection.syncing);

  async function syncMail() {
    if (syncing.value || !connection.online) return;
    pending.value = true;
    try {
      const summary = await backendRunImapSync({ manual: true });
      connection.applySyncSummary(summary);
      // A manual sync may have read a fresh quota; the automatic path reloads too.
      void import('@/stores/accountQuota').then(({ useAccountQuotaStore }) => useAccountQuotaStore().load());
      if (summary.messages_synced > 0) {
        // The sync itself succeeded; a failing list refresh must not read as a failed sync.
        await Promise.allSettled([
          useThreadsStore().refreshHead({ revalidateCachedRows: true }),
          useMailboxesStore().load(),
        ]);
      }
      // The run's own verdict replaces the banner's: a clean run clears a
      // failure the last automatic run left standing, a failing one is shown
      // there, where it names the account — not as a "done" toast.
      connection.reportSyncFailures(summary.failures);
      if (summary.failures.length === 0) toast.success(t('commands.syncDone'));
    } catch (error) {
      const cause = transportErrorCause(error);
      toast.error(cause ? t('commands.syncFailedCause', { cause }) : t('commands.syncFailed'));
    } finally {
      pending.value = false;
    }
  }

  return { syncing, syncMail };
}
