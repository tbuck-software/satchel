export const COMPOSER_DEFAULT_SIZE = { width: 620, height: 540 } as const;
export const COMPOSER_MINIMUM_SIZE = { width: 520, height: 500 } as const;
export const COMPOSER_DOCK_GAP = 18;

export type ResizeDirection = 'n' | 'ne' | 'e' | 'se' | 's' | 'sw' | 'w' | 'nw';

export interface ComposerRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

/**
 * Default dock size yields to the available space on short or narrow windows.
 * With a `column` (the reading pane, in layer coordinates) wide enough for the
 * minimum, the window docks inside it rather than across its edge.
 */
export function dockComposerRect(
  bounds: { width: number; height: number },
  size: { width: number; height: number },
  minimum: { width: number; height: number },
  gap: number,
  column?: { left: number; right: number },
): ComposerRect {
  const left = Math.max(0, column?.left ?? 0);
  const right = Math.min(bounds.width, column?.right ?? bounds.width);
  const [from, to] = right - left >= minimum.width ? [left, right] : [0, bounds.width];
  const [x, width] = dockAxis(from, to, size.width, minimum.width, gap);
  const [y, height] = dockAxis(0, bounds.height, size.height, minimum.height, gap);
  return { x, y, width, height };
}

/** Start and length on one axis, at the far end of `from..to`. */
function dockAxis(from: number, to: number, size: number, minimum: number, gap: number): [number, number] {
  const available = to - from;
  const length = Math.min(available, Math.max(minimum, Math.min(size, available - gap * 2)));
  return [to - length - Math.min(gap, (available - length) / 2), length];
}

export function fitComposerRect(
  rect: ComposerRect,
  bounds: { width: number; height: number },
  minimum: { width: number; height: number },
): ComposerRect {
  const width = Math.min(bounds.width, Math.max(minimum.width, rect.width));
  const height = Math.min(bounds.height, Math.max(minimum.height, rect.height));
  return { x: clamp(rect.x, 0, bounds.width - width), y: clamp(rect.y, 0, bounds.height - height), width, height };
}

export function resizeComposerRect(
  start: ComposerRect,
  direction: ResizeDirection,
  deltaX: number,
  deltaY: number,
  bounds: { width: number; height: number },
  minimum: { width: number; height: number },
): ComposerRect {
  // The viewport wins over the nominal minimum on very small windows.
  minimum = { width: Math.min(minimum.width, bounds.width), height: Math.min(minimum.height, bounds.height) };
  let { x, y, width, height } = start;

  if (direction.includes('e')) {
    width = clamp(start.width + deltaX, minimum.width, bounds.width - start.x);
  }
  if (direction.includes('s')) {
    height = clamp(start.height + deltaY, minimum.height, bounds.height - start.y);
  }
  if (direction.includes('w')) {
    x = clamp(start.x + deltaX, 0, start.x + start.width - minimum.width);
    width = start.width + start.x - x;
  }
  if (direction.includes('n')) {
    y = clamp(start.y + deltaY, 0, start.y + start.height - minimum.height);
    height = start.height + start.y - y;
  }

  return { x, y, width, height };
}

function clamp(value: number, minimum: number, maximum: number) {
  return Math.min(Math.max(value, minimum), Math.max(minimum, maximum));
}
