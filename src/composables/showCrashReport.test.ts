import { afterEach, describe, expect, it, vi } from 'vitest';
import { useToast } from '@/composables/useToast';
import { showCrashReport } from './showCrashReport';

vi.mock('@/i18n/runtime', () => ({ t: (key: string) => key }));

describe('showCrashReport', () => {
  afterEach(() => {
    useToast().clear();
    vi.unstubAllGlobals();
  });

  it('keeps the previous crash visible with a working clipboard action', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal('navigator', { clipboard: { writeText } });

    showCrashReport('panic detail\ntrace_encoding: base64\ntrace:\nprivate_binary_trace');
    const { state } = useToast();
    expect(state.toasts[0]).toMatchObject({
      message: 'app.crash.crashed',
      timeout: 0,
      action: { label: 'app.crash.copyReport' },
    });
    await state.toasts[0]?.action?.handler();
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining('panic detail'));
    expect(writeText.mock.calls[0]?.[0]).not.toContain('private_binary_trace');
    expect(state.toasts.some(toast => toast.message === 'app.crash.copied')).toBe(true);
  });

  it('distinguishes Android freezes and reports clipboard rejection', async () => {
    vi.stubGlobal('navigator', { clipboard: { writeText: vi.fn().mockRejectedValue(new Error('unavailable')) } });
    showCrashReport('==== android anr at test');
    const { state } = useToast();
    expect(state.toasts[0]?.message).toBe('app.crash.notResponding');
    await state.toasts[0]?.action?.handler();
    expect(state.toasts.some(toast => toast.message === 'app.crash.copyFailed')).toBe(true);
  });
});
