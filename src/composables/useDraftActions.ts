import { ref } from 'vue';
import { t } from '@/i18n/runtime';
import type { BackendDraft } from '@/services/backend';
import { useDraftsStore } from '@/stores/drafts';
import { useToast } from '@/composables/useToast';
import { backendErrorLabel } from '@/utils/backendErrorLabels';

/** Matches the undo window the thread actions use. */
const UNDO_TIMEOUT_MS = 9000;
const UNDO_SNAPSHOT_BUDGET_MS = 400;

function reason(err: unknown): string {
  return backendErrorLabel(err);
}

/**
 * Discarding a draft, with the same undo affordance everywhere it can happen.
 *
 * A draft lives in two places at once — the drafts list and, once it belongs to
 * a conversation, inside that thread. Both need identical behaviour, down to
 * the toast, so neither becomes the one that quietly deletes without recourse.
 */
export function useDraftActions() {
  const drafts = useDraftsStore();
  const toast = useToast();

  /** Ids with a running delete — keeps a double click from firing twice. */
  const busy = ref(new Set<string>());

  function isBusy(draftId: string): boolean {
    return busy.value.has(draftId) || drafts.isDiscarding(draftId);
  }

  function markBusy(draftId: string, value: boolean) {
    const next = new Set(busy.value);
    if (value) next.add(draftId);
    else next.delete(draftId);
    busy.value = next;
  }

  /** Only a successful fresh read can establish a safe Undo snapshot. */
  async function snapshot(draftId: string): Promise<BackendDraft | null> {
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const draft = await Promise.race([
        drafts.snapshotForDiscard(draftId),
        new Promise<null>(resolve => { timer = setTimeout(() => resolve(null), UNDO_SNAPSHOT_BUDGET_MS); }),
      ]);
      return draft?.content_error ? null : draft;
    } catch {
      return null;
    } finally {
      clearTimeout(timer);
    }
  }

  async function restore(draft: BackendDraft) {
    try {
      await drafts.restore(draft);
      toast.success(t('drafts.restored'));
    } catch (err) {
      toast.error(t('drafts.restoreFailed', { error: reason(err) }));
    }
  }

  /** Resolves to `false` when the draft was left in place. */
  async function discard(draftId: string): Promise<boolean> {
    if (!draftId || isBusy(draftId)) return false;
    markBusy(draftId, true);

    const undo: { previous?: BackendDraft | null } = {};
    try {
      if (await drafts.remove(draftId, async () => { undo.previous = await snapshot(draftId); })) return true;
    } catch (err) {
      toast.error(t('drafts.deleteFailed', { error: reason(err) }));
      return false;
    } finally {
      markBusy(draftId, false);
    }

    const previous = undo.previous;
    // Without a snapshot there is nothing to restore, so no dead undo button.
    toast.info(t('drafts.deleted'), {
      timeout: UNDO_TIMEOUT_MS,
      action: previous
        ? { label: t('drafts.undo'), handler: () => void restore(previous) }
        : undefined,
    });
    return true;
  }

  return { busy, isBusy, discard };
}
