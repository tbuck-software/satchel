import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const source = readFileSync('src/components/layout/Sidebar.vue', 'utf8');

describe('the frequent-contact pin', () => {
  it('is inert while hidden, and only hover, focus or a pinned state arms it', () => {
    const base = /\.contact-pin \{[^}]*\}/.exec(source)?.[0] ?? '';
    expect(base).toContain('opacity: 0');
    expect(base).toContain('pointer-events: none');
    expect(/\.contact-pin:focus-visible \{[^}]*pointer-events: auto/.test(source)).toBe(true);
    expect(/@media \(hover: hover\) \{\s*\.group\\\/contact:hover \.contact-pin \{[^}]*pointer-events: auto/.test(source)).toBe(true);
    expect(/\.contact-pin--pinned \{[^}]*pointer-events: auto/.test(source)).toBe(true);
  });

  it('shows the control where there is no hover, so an unpinned contact can be pinned', () => {
    expect(/@media \(hover: none\) \{\s*\.contact-pin \{[^}]*pointer-events: auto/.test(source)).toBe(true);
  });

  it('gives the row the pin\'s 44px on coarse pointers so the two never overlap', () => {
    expect(/\.contact-row \{\s*height: 34px;/.test(source)).toBe(true);
    expect(/@media \(pointer: coarse\) \{\s*\.contact-row \{\s*height: 44px;/.test(source)).toBe(true);
  });
});
