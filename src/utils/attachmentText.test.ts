import { describe, expect, it } from 'vitest';
import { findReading } from './attachmentText';

describe('findReading', () => {
  const log = { contentType: 'text/plain', size: 3_000_000, cachedPath: null };

  it('reads small or already local text files by itself', () => {
    expect(findReading({ ...log, size: 12_000 })).toBe('auto');
    expect(findReading({ ...log, cachedPath: '/cache/log.txt' })).toBe('auto');
  });

  it('asks before downloading a large one', () => {
    expect(findReading(log)).toBe('onRequest');
  });

  it('leaves files the preview cannot show as text to their name', () => {
    expect(findReading({ ...log, contentType: 'application/pdf' })).toBeNull();
  });
});
