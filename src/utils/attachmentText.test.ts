import { describe, expect, it, vi } from 'vitest';
import { findTextOf } from './attachmentText';

const file = (remote_uidvalidity: number) => ({
  remote_uidvalidity, filename: 'log.txt', mime_type: 'text/plain', data_base64: btoa('needle'), cached_path: null,
});

describe('findTextOf', () => {
  it('takes the text only from the generation the message is in', async () => {
    const stale = vi.fn();
    await expect(findTextOf(file(7), 7, stale)).resolves.toBe('needle');
    expect(stale).not.toHaveBeenCalled();
    await expect(findTextOf(file(8), 7, stale)).resolves.toBe('');
    expect(stale).toHaveBeenCalledOnce();
  });

  it('passes on that the file still needs a download', async () => {
    await expect(findTextOf(null, 7, vi.fn())).resolves.toBeNull();
  });
});
