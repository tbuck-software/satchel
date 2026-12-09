import { describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import { useReminderLimit } from './useReminderLimit';

const lookup = vi.hoisted(() => vi.fn<(accountId: string) => Promise<number>>());
vi.mock('@/composables/calendarWriteGrant', () => ({ calendarReminderLimit: lookup }));

describe('useReminderLimit', () => {
  it('keeps one limit per account and forgets it when the lookup fails', async () => {
    const account = ref<string | undefined>('outlook');
    const { limit, refresh } = useReminderLimit(account);

    lookup.mockResolvedValueOnce(1);
    await refresh();
    expect(limit.value).toBe(1);

    // Google's lookup fails: Outlook's single reminder must not stand in.
    account.value = 'google';
    expect(limit.value).toBeUndefined();
    lookup.mockRejectedValueOnce(new Error('offline'));
    await refresh();
    expect(limit.value).toBeUndefined();

    account.value = 'outlook';
    expect(limit.value).toBe(1);
  });

  it('does not ask without an account', async () => {
    lookup.mockClear();
    const { limit, refresh } = useReminderLimit(ref(undefined));
    await refresh();
    expect(lookup).not.toHaveBeenCalled();
    expect(limit.value).toBeUndefined();
  });

  it('shows the limit of the account now selected, not of a lookup that finished late', async () => {
    const account = ref<string | undefined>('google');
    const { limit, refresh } = useReminderLimit(account);
    let finish: (limit: number) => void = () => {};
    lookup.mockReturnValueOnce(new Promise<number>((resolve) => (finish = resolve)));
    const pending = refresh();
    account.value = 'outlook';
    finish(5);
    await pending;
    expect(limit.value).toBeUndefined();
    account.value = 'google';
    expect(limit.value).toBe(5);
  });
});
