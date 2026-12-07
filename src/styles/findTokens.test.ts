import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const css = readFileSync('src/styles/tokens.css', 'utf8');

function hex(name: string): [number, number, number] {
  const match = new RegExp(`${name}:\\s*#([0-9a-f]{6})`, 'i').exec(css);
  if (!match) throw new Error(`${name} is not an opaque hex colour`);
  const value = parseInt(match[1]!, 16);
  return [(value >> 16) & 255, (value >> 8) & 255, value & 255];
}

function luminance([r, g, b]: [number, number, number]): number {
  const channel = (v: number) => {
    const s = v / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
}

function contrast(a: [number, number, number], b: [number, number, number]): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi! + 0.05) / (lo! + 0.05);
}

describe('find marks inside a mail frame', () => {
  it.each(['match', 'current'])('keep 4.5:1 between the %s background and its text', (kind) => {
    expect(contrast(hex(`--find-frame-${kind}-bg`), hex(`--find-frame-${kind}-fg`))).toBeGreaterThanOrEqual(4.5);
  });
});
