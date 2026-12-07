// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { scrollBehavior } from './scrollBehavior';

function mockMotion(reduce: boolean) {
  window.matchMedia = ((query: string) => ({
    matches: reduce && query === '(prefers-reduced-motion: reduce)',
  })) as typeof window.matchMedia;
}

describe('scrollBehavior', () => {
  it('scrolls smoothly by default', () => {
    mockMotion(false);
    expect(scrollBehavior()).toBe('smooth');
  });

  it('jumps when the user asked for reduced motion', () => {
    mockMotion(true);
    expect(scrollBehavior()).toBe('auto');
  });
});
