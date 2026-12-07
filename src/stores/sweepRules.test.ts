import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  backendCommandsAvailable,
  backendDeleteSweepRule,
  backendListCleanupSenders,
  backendListSweepRules,
  backendSenderSweepSummary,
  backendUpsertSweepRule,
  type BackendSweepRule,
} from '@/services/backend';
import { useSweepRulesStore } from './sweepRules';

vi.mock('@/services/backend', () => ({
  backendCommandsAvailable: vi.fn(() => true),
  backendDeleteSweepRule: vi.fn(),
  backendListCleanupSenders: vi.fn(),
  backendListSweepRules: vi.fn(),
  backendSenderSweepSummary: vi.fn(),
  backendThreadSweepSender: vi.fn(),
  backendUpsertSweepRule: vi.fn(),
}));

const rule = (id: string, over: Partial<BackendSweepRule> = {}) =>
  ({ id, account_id: 'a1', sender_email: 'news@example.com', ...over }) as BackendSweepRule;

describe('sweep rules store', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.resetAllMocks();
    vi.mocked(backendCommandsAvailable).mockReturnValue(true);
  });

  it('finds a rule by account and case-insensitive sender', async () => {
    vi.mocked(backendListSweepRules).mockResolvedValue([rule('r1'), rule('r2', { account_id: 'a2' })]);
    const store = useSweepRulesStore();
    await store.load();

    expect(store.forSender('a1', '  News@Example.COM ')?.id).toBe('r1');
    expect(store.forSender('a2', 'news@example.com')?.id).toBe('r2');
    expect(store.forSender('a1', 'other@example.com')).toBeUndefined();
  });

  it('replaces the earlier rule when the same one is saved again and drops it on remove', async () => {
    vi.mocked(backendListSweepRules).mockResolvedValue([rule('r1', { older_than_days: 10 } as never)]);
    const store = useSweepRulesStore();
    await store.load();
    vi.mocked(backendUpsertSweepRule).mockResolvedValue(rule('r1', { older_than_days: 30 } as never));

    await store.save({} as never);
    expect(store.items).toHaveLength(1);
    expect((store.items[0] as { older_than_days?: number }).older_than_days).toBe(30);

    vi.mocked(backendDeleteSweepRule).mockResolvedValue(undefined as never);
    await store.remove('r1');
    expect(store.items).toEqual([]);
  });

  it('keeps the list when a delete fails', async () => {
    vi.mocked(backendListSweepRules).mockResolvedValue([rule('r1')]);
    const store = useSweepRulesStore();
    await store.load();
    vi.mocked(backendDeleteSweepRule).mockRejectedValue(new Error('denied'));

    await expect(store.remove('r1')).rejects.toThrow('denied');
    expect(store.items).toHaveLength(1);
  });

  it('maps the preview and sender list arguments to the backend shape', async () => {
    vi.mocked(backendSenderSweepSummary).mockResolvedValue({} as never);
    vi.mocked(backendListCleanupSenders).mockResolvedValue([]);
    const store = useSweepRulesStore();

    await store.previewSummary({ accountId: 'a1', email: 'x@example.com' });
    expect(backendSenderSweepSummary).toHaveBeenCalledWith({
      account_id: 'a1', sender_email: 'x@example.com', keep_latest: false, older_than_days: null,
    });
    await store.listSenders({ days: 90, limit: 50 });
    expect(backendListCleanupSenders).toHaveBeenCalledWith({ days: 90, limit: 50, account_id: null });
  });

  it('answers empty without a backend to ask', async () => {
    vi.mocked(backendCommandsAvailable).mockReturnValue(false);
    const store = useSweepRulesStore();
    await store.load();
    expect(backendListSweepRules).not.toHaveBeenCalled();
    expect(await store.listSenders({ days: 90, limit: 10 })).toEqual([]);
    expect(await store.threadSender('t1')).toBeNull();
  });
});
