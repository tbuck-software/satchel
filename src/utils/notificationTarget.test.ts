import { afterEach, describe, expect, it, vi } from 'vitest';

const labs = vi.hoisted(() => ({ enabled: true, activated: Promise.resolve() }));
vi.mock('@/stores/labs', () => ({
  useLabsStore: () => ({ loadOnce: async () => {}, isEnabled: () => labs.enabled }),
}));
vi.mock('@/labs/activation', () => ({ whenLabsActivated: () => labs.activated }));
const chatMeta = vi.hoisted(() => vi.fn(async () => ({})));
vi.mock('@/stores/chats', () => ({ useChatsStore: () => ({ meta: chatMeta }) }));

import { openNotificationTarget } from './notificationTarget';

function fakeRouter() {
  const routes = new Set<string>();
  const push = vi.fn(async () => {});
  return { routes, push, router: { hasRoute: (n: string) => routes.has(n), push } as never };
}
const composer = { openWithOutcome: vi.fn() } as never;
const target = { thread_id: 't1', message_id: 'm1', action: 'chat' as const };

afterEach(() => {
  vi.useRealTimers();
  labs.enabled = true;
  labs.activated = Promise.resolve();
});

describe('notification target', () => {
  it('waits for a route that Labs registers late', async () => {
    const r = fakeRouter();
    let release!: () => void;
    labs.activated = new Promise<void>((resolve) => { release = resolve; });
    const open = openNotificationTarget(r.router, composer, target);
    await Promise.resolve();
    r.routes.add('chats');
    release();
    await open;
    expect(r.push).toHaveBeenCalledWith({ name: 'chats', query: { thread: 't1' } });
    expect(chatMeta).toHaveBeenCalledWith('t1');
  });

  it('opens the thread when Chats is off', async () => {
    const r = fakeRouter();
    labs.enabled = false;
    await openNotificationTarget(r.router, composer, target);
    expect(r.push).toHaveBeenCalledWith({ name: 'thread', params: { id: 't1' } });
  });

  it('opens the thread when the route does not come in time', async () => {
    vi.useFakeTimers();
    const r = fakeRouter();
    labs.activated = new Promise<void>(() => {});
    const open = openNotificationTarget(r.router, composer, target);
    await vi.advanceTimersByTimeAsync(3100);
    await open;
    expect(r.push).toHaveBeenCalledWith({ name: 'thread', params: { id: 't1' } });
  });

  it('opens the calendar event a reminder click names', async () => {
    const focusEvent = vi.fn();
    vi.doMock('@/stores/calendarUi', () => ({ useCalendarUiStore: () => ({ focusEvent }) }));
    const r = fakeRouter();
    await openNotificationTarget(r.router, composer, { thread_id: 'ev#occ:1', message_id: '2026-12-08T10:00:00Z', action: 'calendar' });
    expect(focusEvent).toHaveBeenCalledWith('ev#occ:1', '2026-12-08T10:00:00Z');
    expect(r.push).toHaveBeenCalledWith({ name: 'calendar' });
  });
});
