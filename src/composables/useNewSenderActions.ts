import { onScopeDispose, watch } from 'vue';
import { useRoute } from 'vue-router';
import { useSettingsStore } from '@/stores/settings';
import { useThreadsStore, type NewSenderGroup } from '@/stores/threads';
import { useThreadActions } from '@/composables/useThreadActions';
import { useToast } from '@/composables/useToast';
import { useConfirm } from '@/composables/useConfirm';
import { t } from '@/i18n/runtime';

/**
 * Review new senders and open the next message after each decision.
 *
 * The review list ticks a sender off locally and never shows it again. Doing
 * that before the backend confirmed the block files an unblocked sender as
 * handled — the mail keeps arriving and nothing ever asks about it again. Both
 * entry points (inbox stack and the review view) run through here so the order
 * cannot drift apart a second time.
 */
export function useNewSenderActions() {
  const route = useRoute();
  const settings = useSettingsStore();
  const threads = useThreadsStore();
  const threadActions = useThreadActions();
  const toast = useToast();
  const { ask } = useConfirm();

  // A committed block always removes its suggestion. Advancing the reader
  // is optional: don't overwrite newer navigation, even after returning to
  // the original route before the block finishes.
  let reviewRevision = 0;
  watch(() => [
    route.fullPath,
    threads.activeThreadId,
    threads.workflowFilter,
    threads.mailboxFilter.kind,
    threads.mailboxFilter.value,
    threads.activeContactEmail,
  ], () => { reviewRevision += 1; }, { flush: 'sync' });
  onScopeDispose(() => { reviewRevision += 1; });

  function selectNextSender(skipEmail?: string) {
    const next = threads.newSenderStack?.senders.find(sender => sender.senderEmail !== skipEmail);
    if (next) threads.selectThread(next.topThreadId);
  }

  function acceptSender(sender: NewSenderGroup) {
    settings.acceptSender(sender.senderEmail);
    selectNextSender();
  }

  /**
   * @param confirmMessage Translated question; the two entry points word it
   *   differently because only one of them also moves the mail away.
   * @returns whether the sender was blocked.
   */
  async function blockSender(sender: NewSenderGroup, confirmMessage: string): Promise<boolean> {
    const startedIn = reviewRevision;
    const confirmed = await ask({
      title: t('newSenders.blockTitle'),
      body: confirmMessage,
      confirmLabel: t('newSenders.block'),
      tone: 'danger',
    });
    if (!confirmed) return false;

    try {
      await threadActions.blockSender({
        pattern: sender.senderEmail,
        accountId: sender.accountId,
        threadIds: sender.threadIds,
      });
    } catch {
      toast.error(t('newSenders.blockFailed', { email: sender.senderEmail }));
      return false;
    }

    const advanceReader = startedIn === reviewRevision;
    settings.setDismissedNewSender(sender.senderEmail, sender.lastMessageAt);
    if (advanceReader) selectNextSender(sender.senderEmail);

    // Reconcile cached copies the block may have moved, including pages
    // below the head. This isn't part of the durable block receipt.
    void threads.refreshHead({ revalidateCachedRows: true })
      .catch(error => console.warn('refreshing mail after blocking a new sender failed', error));
    return true;
  }

  return { acceptSender, blockSender };
}
