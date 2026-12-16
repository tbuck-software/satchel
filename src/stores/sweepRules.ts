import { defineStore } from 'pinia';
import {
  backendCommandsAvailable,
  backendDeleteSweepRule,
  backendListCleanupSenders,
  backendListSweepRules,
  backendSenderSweepSummary,
  backendThreadSweepSender,
  backendUpsertSweepRule,
  type BackendCleanupSender,
  type BackendSweepRule,
  type BackendSweepSummary,
  type BackendThreadSweepSender,
} from '@/services/backend';
import { createEntityCollection } from './internal/entityCollection';

export type CleanupSender = BackendCleanupSender;
export type SweepRule = BackendSweepRule;
export type SweepSummary = BackendSweepSummary;

/**
 * Sender sweeps. The recurring rules ("from now on: archive mail from this
 * sender older than 10 days") are stored and run by the backend; this mirrors
 * their list for Settings and the sender rows, and carries the two reads the
 * cleanup view and the sweep dialog need.
 */
export const useSweepRulesStore = defineStore('sweepRules', () => {
  const { items, loading, loadFailed, load, upsert: save, remove: removeItem } = createEntityCollection({
    list: () => backendListSweepRules(),
    save: (input: Parameters<typeof backendUpsertSweepRule>[0]) => backendUpsertSweepRule(input),
    delete: (id) => backendDeleteSweepRule(id),
  });

  function forSender(accountId: string, email: string): BackendSweepRule | undefined {
    const normalized = email.trim().toLowerCase();
    return items.value.find((rule) => rule.account_id === accountId && rule.sender_email === normalized);
  }

  async function remove(id: string): Promise<void> {
    await removeItem(id);
  }

  /** The cleanup view's senders: Inbox volume over the last `days`, busiest first. */
  async function listSenders(input: { days: number; limit: number; accountId?: string | null }): Promise<BackendCleanupSender[]> {
    if (!backendCommandsAvailable()) return [];
    return backendListCleanupSenders({ days: input.days, limit: input.limit, account_id: input.accountId || null });
  }

  /** How much a sweep (one-shot, or a rule run now) would file, and what it skips. */
  function previewSummary(input: {
    accountId: string;
    email: string;
    keepLatest?: boolean;
    olderThanDays?: number | null;
  }): Promise<BackendSweepSummary> {
    return backendSenderSweepSummary({
      account_id: input.accountId,
      sender_email: input.email,
      keep_latest: input.keepLatest ?? false,
      older_than_days: input.olderThanDays ?? null,
    });
  }

  /** Who started a thread; `null` when only the user wrote in it. */
  async function threadSender(threadId: string): Promise<BackendThreadSweepSender | null> {
    if (!backendCommandsAvailable()) return null;
    return backendThreadSweepSender(threadId);
  }

  return { items, loading, loadFailed, load, forSender, save, remove, listSenders, previewSummary, threadSender };
});
