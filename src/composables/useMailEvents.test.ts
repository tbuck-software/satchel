import { afterEach, describe, expect, it, vi } from 'vitest';
import { useMailEvents } from '@/composables/useMailEvents';

const listen = vi.fn();

vi.mock('@tauri-apps/api/event', () => ({ listen: (...args: unknown[]) => listen(...args) }));
vi.mock('@/services/backend', () => ({ backendSupportsNativeCommands: () => true }));

afterEach(() => {
  listen.mockReset();
  vi.restoreAllMocks();
});

describe('useMailEvents', () => {
  it('keeps the listeners that registered when a later listen() rejects', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    const offIncoming = vi.fn();
    listen.mockImplementation(async (name: string) => {
      if (name === 'mail:incoming') return offIncoming;
      throw new Error('denied');
    });

    const dispose = useMailEvents({ onIncoming: () => {}, onResync: () => {} });
    await vi.waitFor(() => expect(listen).toHaveBeenCalledTimes(2));
    await new Promise((resolve) => setTimeout(resolve, 0));
    dispose();

    expect(offIncoming).toHaveBeenCalledTimes(1);
  });

  it('releases listeners that registered after the caller already disposed', async () => {
    const off = vi.fn();
    listen.mockResolvedValue(off);

    const dispose = useMailEvents({ onIncoming: () => {}, onResync: () => {} });
    dispose();
    await vi.waitFor(() => expect(off).toHaveBeenCalledTimes(2));
  });
});
