import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';

const backend = vi.hoisted(() => ({
  list: vi.fn(),
  upsert: vi.fn(),
}));

vi.mock('@/services/backend', () => ({
  backendCancelFollowUp: vi.fn(),
  backendCommandsAvailable: () => true,
  backendListFollowUps: backend.list,
  backendUpsertFollowUp: backend.upsert,
}));

import { useFollowUpsStore } from './followUps';

const existing = { id: 'f1', thread_id: 't1', due_at: '2026-12-20T09:00:00Z', status: 'pending', note: null };

beforeEach(() => {
  setActivePinia(createPinia());
  backend.list.mockReset().mockImplementation(async (status: string) => (status === 'pending' ? [existing] : []));
  backend.upsert.mockReset().mockImplementation(async (input: { id: string | null; threadId: string; dueAt: string }) => ({
    ...existing, id: input.id ?? 'new', due_at: input.dueAt,
  }));
});

describe('scheduling a follow-up', () => {
  it('reads the stored reminders first, so a reschedule moves the one that exists', async () => {
    const store = useFollowUpsStore();
    await store.schedule('t1', '2026-12-24T09:00:00Z');
    expect(backend.upsert).toHaveBeenCalledWith(expect.objectContaining({ id: 'f1', threadId: 't1' }));
  });

  it('loads once for scheduling that overlaps a load', async () => {
    const store = useFollowUpsStore();
    const loading = store.load();
    await Promise.all([store.schedule('t1', '2026-12-24T09:00:00Z'), store.schedule('t2', '2026-12-24T09:00:00Z'), loading]);
    expect(backend.list).toHaveBeenCalledTimes(2);
  });
});
