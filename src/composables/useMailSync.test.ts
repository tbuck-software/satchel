// @vitest-environment jsdom
import { flushPromises } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { backendRunImapSync } from '@/services/backend';
import { useMailboxesStore } from '@/stores/mailboxes';
import { useThreadsStore } from '@/stores/threads';
import { runImapSyncOnce, useMailSync } from '@/composables/useMailSync';
import { useToast } from '@/composables/useToast';

vi.mock('@/services/backend', async (importOriginal) => ({
  ...await importOriginal<typeof import('@/services/backend')>(),
  backendCommandsAvailable: () => true,
  backendRunImapSync: vi.fn(),
}));

const summary = {
  accounts_synced: 1, accounts_failed: 0, folders_synced: 1, messages_synced: 0,
  backfill_pending_accounts: 0, backfill_remaining_messages: 0, backfill_total_messages: 0,
  failures: [],
};

let refreshHead: ReturnType<typeof vi.fn>;
let loadMailboxes: ReturnType<typeof vi.fn>;

beforeEach(() => {
  setActivePinia(createPinia());
  refreshHead = vi.fn().mockResolvedValue(undefined);
  loadMailboxes = vi.fn().mockResolvedValue(undefined);
  vi.spyOn(useThreadsStore(), 'refreshHead').mockImplementation(refreshHead as never);
  vi.spyOn(useMailboxesStore(), 'load').mockImplementation(loadMailboxes as never);
  vi.mocked(backendRunImapSync).mockReset().mockResolvedValue(summary);
});

afterEach(() => useToast().clear());

describe('useMailSync', () => {
  it('refreshes the list and the counts when a manual sync brought mail', async () => {
    vi.mocked(backendRunImapSync).mockResolvedValue({ ...summary, messages_synced: 3 });

    await useMailSync().syncMail();

    expect(refreshHead).toHaveBeenCalledWith({ revalidateCachedRows: true });
    expect(loadMailboxes).toHaveBeenCalledTimes(1);
  });

  it('leaves the list alone when nothing arrived', async () => {
    await useMailSync().syncMail();

    expect(refreshHead).not.toHaveBeenCalled();
    expect(loadMailboxes).not.toHaveBeenCalled();
  });

  it('shares one run between automatic callers but starts its own for a manual click', async () => {
    let finish!: (value: typeof summary) => void;
    vi.mocked(backendRunImapSync).mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));

    const automatic = runImapSyncOnce();
    expect(runImapSyncOnce()).toBe(automatic);
    expect(backendRunImapSync).toHaveBeenCalledTimes(1);
    // An automatic run skips rejected accounts: a click must not ride on it.
    const manual = useMailSync().syncMail();
    expect(backendRunImapSync).toHaveBeenLastCalledWith({ manual: true });
    expect(backendRunImapSync).toHaveBeenCalledTimes(2);

    finish(summary);
    await automatic;
    await manual;
    await flushPromises();
    // A later run starts fresh.
    await runImapSyncOnce();
    expect(backendRunImapSync).toHaveBeenCalledTimes(3);
  });
});
