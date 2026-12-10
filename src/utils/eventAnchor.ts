import type { AnchorBox } from './popoverPlacement';

/**
 * Where a popover opened by `event` belongs: the pointer for a click, the
 * trigger's lower-left corner for Enter or Space (`detail` 0), else null.
 * Its own module: list rows load at startup, the placement math does not.
 */
export function anchorFromEvent(event?: Event | null): AnchorBox | null {
  if (!event) return null;
  if (event instanceof MouseEvent && event.detail > 0) {
    return { left: event.clientX, top: event.clientY, right: event.clientX, bottom: event.clientY };
  }
  const target = event.currentTarget;
  if (!(target instanceof Element)) return null;
  const rect = target.getBoundingClientRect();
  return { left: rect.left, top: rect.bottom, right: rect.left, bottom: rect.bottom };
}
