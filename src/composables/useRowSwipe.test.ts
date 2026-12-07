// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { defineComponent } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  SWIPE_LONG_COMMIT_OFFSET_PX,
  SWIPE_LONG_TRIGGER_PX,
  SWIPE_SHORT_COMMIT_OFFSET_PX,
  SWIPE_SHORT_TRIGGER_PX,
  useRowSwipe,
} from './useRowSwipe';

const swipeActions = { rightShort: 'toggle-read', rightLong: 'done', leftShort: 'pin', leftLong: 'none' };
vi.mock('@/stores/settings', () => ({ useSettingsStore: () => ({ swipeActions }) }));

function pointer(type: 'pointerdown' | 'pointermove' | 'pointerup', x: number, y = 0, extra: Partial<PointerEventInit> = {}) {
  const event = new Event(type, { cancelable: true }) as PointerEvent;
  Object.assign(event, { pointerId: 1, pointerType: 'touch', button: 0, clientX: x, clientY: y, ...extra });
  return event;
}

function setup(options: Partial<Parameters<typeof useRowSwipe>[0]> = {}) {
  const onCommit = vi.fn();
  let swipe!: ReturnType<typeof useRowSwipe>;
  mount(defineComponent({
    setup() {
      swipe = useRowSwipe({ actionLabel: (action) => action ?? '', onCommit, ...options });
      return () => null;
    },
  }));
  return { swipe, onCommit };
}

describe('useRowSwipe', () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it('ignores mouse input and rows that are not enabled', () => {
    const { swipe } = setup({ enabled: () => false });
    swipe.onSwipePointerDown(pointer('pointerdown', 0));
    expect(swipe.swipeTracking.value).toBe(false);

    const mouse = setup();
    mouse.swipe.onSwipePointerDown(pointer('pointerdown', 0, 0, { pointerType: 'mouse' }));
    expect(mouse.swipe.swipeTracking.value).toBe(false);
  });

  it('gives a vertical scroll back to the list instead of tracking it', () => {
    const { swipe, onCommit } = setup();
    swipe.onSwipePointerDown(pointer('pointerdown', 0));
    swipe.onSwipePointerMove(pointer('pointermove', 2, 30));
    expect(swipe.swipeTracking.value).toBe(false);
    expect(swipe.swipeDistance.value).toBe(0);
    swipe.onSwipePointerEnd(pointer('pointerup', 2, 30));
    expect(onCommit).not.toHaveBeenCalled();
  });

  it('arms the short action past the threshold and the long one further out', () => {
    const { swipe } = setup();
    swipe.onSwipePointerDown(pointer('pointerdown', 0));
    swipe.onSwipePointerMove(pointer('pointermove', SWIPE_SHORT_TRIGGER_PX - 10));
    expect(swipe.swipeAction.value).toBeNull();
    expect(swipe.swipeCandidateSlot.value).toBe('rightShort');

    swipe.onSwipePointerMove(pointer('pointermove', SWIPE_SHORT_TRIGGER_PX + 5));
    expect(swipe.swipeAction.value).toBe('toggle-read');

    swipe.onSwipePointerMove(pointer('pointermove', SWIPE_LONG_TRIGGER_PX + 5));
    expect(swipe.swipeAction.value).toBe('done');
    expect(swipe.swipeIsLong.value).toBe(true);
  });

  it('settles on the commit offset, then runs the action once', () => {
    const { swipe, onCommit } = setup();
    swipe.onSwipePointerDown(pointer('pointerdown', 0));
    swipe.onSwipePointerMove(pointer('pointermove', SWIPE_SHORT_TRIGGER_PX + 5));
    swipe.onSwipePointerEnd(pointer('pointerup', SWIPE_SHORT_TRIGGER_PX + 5));

    expect(swipe.swipeSettling.value).toBe(true);
    expect(swipe.swipeDistance.value).toBe(SWIPE_SHORT_COMMIT_OFFSET_PX);
    expect(onCommit).not.toHaveBeenCalled();
    vi.advanceTimersByTime(120);
    expect(onCommit).toHaveBeenCalledExactlyOnceWith('toggle-read');
    expect(swipe.swipeDistance.value).toBe(0);
    expect(swipe.isTouchSwiping.value).toBe(false);
  });

  it('commits left swipes to the left, with the long offset for the long action', () => {
    const { swipe, onCommit } = setup();
    swipe.onSwipePointerDown(pointer('pointerdown', 300));
    swipe.onSwipePointerMove(pointer('pointermove', 300 - SWIPE_SHORT_TRIGGER_PX - 5));
    swipe.onSwipePointerEnd(pointer('pointerup', 0));
    expect(swipe.swipeSurfaceStyle.value.transform).toContain(`-${SWIPE_SHORT_COMMIT_OFFSET_PX}px`);
    vi.advanceTimersByTime(120);
    expect(onCommit).toHaveBeenCalledWith('pin');
    expect(SWIPE_LONG_COMMIT_OFFSET_PX).toBeGreaterThan(SWIPE_SHORT_COMMIT_OFFSET_PX);
  });

  it('does nothing on release when the slot is set to none or the action is disabled', () => {
    const none = setup();
    none.swipe.onSwipePointerDown(pointer('pointerdown', 300));
    none.swipe.onSwipePointerMove(pointer('pointermove', 300 - SWIPE_LONG_TRIGGER_PX - 5));
    none.swipe.onSwipePointerEnd(pointer('pointerup', 0));
    vi.advanceTimersByTime(120);
    expect(none.onCommit).not.toHaveBeenCalled();

    const disabled = setup({ actionEnabled: (action) => action !== 'toggle-read' });
    disabled.swipe.onSwipePointerDown(pointer('pointerdown', 0));
    disabled.swipe.onSwipePointerMove(pointer('pointermove', SWIPE_SHORT_TRIGGER_PX + 5));
    expect(disabled.swipe.swipeAction.value).toBeNull();
    disabled.swipe.onSwipePointerEnd(pointer('pointerup', 0));
    vi.advanceTimersByTime(120);
    expect(disabled.onCommit).not.toHaveBeenCalled();
  });

  it('resists the pull beyond the soft limit and suppresses the click after a swipe', () => {
    const { swipe } = setup();
    swipe.onSwipePointerDown(pointer('pointerdown', 0));
    swipe.onSwipePointerMove(pointer('pointermove', 600));
    expect(swipe.swipeDistance.value).toBeLessThanOrEqual(224);
    expect(swipe.swipeDistance.value).toBeGreaterThan(184);
    expect(swipe.shouldSuppressClick()).toBe(true);
    vi.advanceTimersByTime(700);
    expect(swipe.shouldSuppressClick()).toBe(false);
  });
});
