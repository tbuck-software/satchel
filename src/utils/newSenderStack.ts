import type { NewSenderGroup, NewSenderStack } from '@/stores/threads';
import { NEW_SENDER_PREVIEW_LIMIT } from '@/utils/threadList';

/** The sender rows an expanded review shows in the list; collapsed, it shows none. */
export function visibleNewSenders(stack: NewSenderStack, expanded: boolean): NewSenderGroup[] {
  return expanded ? stack.senders.slice(0, NEW_SENDER_PREVIEW_LIMIT) : [];
}

/** Senders past the preview, which only the review page lists. */
export function hiddenNewSenderCount(stack: NewSenderStack): number {
  return Math.max(0, stack.count - NEW_SENDER_PREVIEW_LIMIT);
}

/**
 * The expanded card's two optional footer lines: the domain shortcut, and one
 * for the rest of the senders plus the first-run "allow all" — either is enough
 * to need the line.
 */
export function newSenderFooter(
  stack: NewSenderStack,
  setupComplete: boolean,
): { domain: boolean; more: boolean } {
  return {
    domain: Boolean(stack.domainSuggestion),
    more: hiddenNewSenderCount(stack) > 0 || !setupComplete,
  };
}

/** Who is waiting, for the collapsed line: the newest few names. */
export function newSenderNames(stack: NewSenderStack): string {
  return stack.senders.slice(0, NEW_SENDER_PREVIEW_LIMIT).map((sender) => sender.senderName).join(', ');
}
