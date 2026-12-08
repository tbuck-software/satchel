import { describe, expect, it } from 'vitest';
import { decideCi } from './ci-status.mjs';

/** @param {string} created_at @param {string} status @param {string | null} [conclusion] */
const run = (created_at, status, conclusion = null) => ({ created_at, status, conclusion });

describe('decideCi', () => {
  it('runs the full suite only when CI never ran', () => {
    expect(decideCi([]).action).toBe('fallback');
  });

  it('reuses a successful run', () => {
    expect(decideCi([run('2026-12-01T10:00:00Z', 'completed', 'success')]).action).toBe('reuse');
  });

  it('refuses a failed or cancelled run instead of retesting around it', () => {
    expect(decideCi([run('2026-12-01T10:00:00Z', 'completed', 'failure')]).action).toBe('fail');
    expect(decideCi([run('2026-12-01T10:00:00Z', 'completed', 'cancelled')]).action).toBe('fail');
  });

  it('waits for a run that is queued or in progress', () => {
    expect(decideCi([run('2026-12-01T10:00:00Z', 'in_progress')]).action).toBe('wait');
    expect(decideCi([run('2026-12-01T10:00:00Z', 'queued')]).action).toBe('wait');
  });

  it('follows the latest run: a re-run that passed beats an older failure, and vice versa', () => {
    expect(decideCi([
      run('2026-12-01T10:00:00Z', 'completed', 'failure'),
      run('2026-12-01T11:00:00Z', 'completed', 'success'),
    ]).action).toBe('reuse');
    expect(decideCi([
      run('2026-12-01T11:00:00Z', 'completed', 'failure'),
      run('2026-12-01T10:00:00Z', 'completed', 'success'),
    ]).action).toBe('fail');
  });
});
