import { backendErrorKey } from '@/utils/backendErrors';

// Queue state used at startup. The user-facing formatting lives with the
// lazy outbox surfaces in outboxLabels.ts.
/** Failed background work, as opposed to a mail send. */
export function isSyncAction(actionType: string): boolean {
  return actionType === 'remote_mutation' || actionType === 'sync_draft' || actionType === 'rule_forward';
}

/**
 * A queued send whose draft changed after it was queued cannot become a draft
 * again. It is still queued, and the Outbox is where it can be read or stopped.
 */
export function queuedDraftNeedsOutbox(error: unknown): boolean {
  return backendErrorKey(error) === 'backend.errors.queuedDraftNotRestorable';
}

export function outboxVisibleCount(pendingSends: number, failedSends: number): number {
  return Math.max(0, pendingSends) + Math.max(0, failedSends);
}
