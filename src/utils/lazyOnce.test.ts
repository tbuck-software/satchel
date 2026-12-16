import { describe, expect, it, vi } from 'vitest';
import { createLazyLoader } from './lazyOnce';

describe('createLazyLoader', () => {
  it('memoizes a resolved value and avoids duplicate loads', async () => {
    const factory = vi.fn().mockResolvedValue('runtime');
    const loader = createLazyLoader(factory);

    const [a, b] = await Promise.all([loader.load(), loader.load()]);
    expect(a).toBe('runtime');
    expect(b).toBe('runtime');
    expect(loader.value).toBe('runtime');
    expect(factory).toHaveBeenCalledTimes(1);
  });

  it('clears a rejected promise so subsequent attempts can recover', async () => {
    const factory = vi.fn()
      .mockRejectedValueOnce(new Error('transient chunk failure'))
      .mockResolvedValueOnce('recovered');
    const loader = createLazyLoader(factory);

    await expect(loader.load()).rejects.toThrow('transient chunk failure');
    expect(loader.value).toBeNull();

    await expect(loader.load()).resolves.toBe('recovered');
    expect(loader.value).toBe('recovered');
    expect(factory).toHaveBeenCalledTimes(2);
  });
});
