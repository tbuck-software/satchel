import { onBeforeUnmount, watch, type Ref } from 'vue';
import {
  backendClaimDraftEditor,
  backendCommandsAvailable,
  backendReleaseDraftEditor,
} from '@/services/backend';

/**
 * Registers this composer as the one window editing its draft. When another
 * window already has it, the backend brings that window forward and
 * `onRefused` lets this composer step aside.
 */
export function useDraftEditorClaim(
  draftId: Ref<string | null>,
  options: { onRefused: () => void },
) {
  let claimed: string | null = null;
  let generation = 0;
  let pending: Promise<unknown> = Promise.resolve();
  let watchedClaim: Promise<boolean | undefined> | undefined;

  async function releaseClaim(id: string) {
    try {
      await backendReleaseDraftEditor(id);
    } catch (error) {
      console.warn('draft editor release failed', error);
    }
  }

  async function claim(id: string, requested: number, signal?: AbortSignal) {
    if (requested !== generation || signal?.aborted || !backendCommandsAvailable()) return;
    if (id === claimed) return true;
    try {
      if (!await backendClaimDraftEditor(id)) return false;
      // A window holds one claim. Release an obsolete grant before the next request.
      claimed = null;
      if (requested !== generation || signal?.aborted) {
        await releaseClaim(id);
        return;
      }
      claimed = id;
      return true;
    } catch (error) {
      console.warn('draft editor claim failed', error);
    }
  }

  function releaseHeldClaim() {
    const id = claimed;
    claimed = null;
    if (id) pending = pending.then(() => releaseClaim(id));
  }

  /** The draft has left this editor (sent, discarded, popped out). */
  function release() {
    generation += 1;
    watchedClaim = undefined;
    releaseHeldClaim();
  }

  /** Preflight reuse without invoking the normal duplicate-window close handler. */
  function claimForRecovery(id: string, signal: AbortSignal) {
    if (id === draftId.value && watchedClaim) return watchedClaim;
    const requested = generation;
    const result = pending.then(() => claim(id, requested, signal));
    pending = result;
    return result;
  }

  function releaseUnusedRecoveryClaim(id: string) {
    if (claimed === id && draftId.value !== id) releaseHeldClaim();
  }

  watch(draftId, (id) => {
    if (!id) {
      release();
      return;
    }
    const requested = ++generation;
    watchedClaim = pending.then(() => claim(id, requested));
    pending = watchedClaim;
    void watchedClaim.then((granted) => {
      if (granted === false && requested === generation) options.onRefused();
    });
  }, { immediate: true, flush: 'sync' });
  onBeforeUnmount(release);

  return { release, claimForRecovery, releaseUnusedRecoveryClaim };
}
