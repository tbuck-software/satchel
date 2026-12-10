// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';

afterEach(() => { vi.restoreAllMocks(); localStorage.clear(); });

it('reports a recovery file that could not be stored, as the backend would', async () => {
  const { sendCommand } = await import('./mock');
  const stage = { key: 'composer-a', id: 'one', contentBase64: 'UmVwb3J0' };
  const full = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('quota'); });
  await expect(sendCommand('stage_recovery_attachment', stage)).rejects.toBeTruthy();
  await expect(sendCommand('missing_recovery_attachments', { key: 'composer-a', files: [{ id: 'one', size: 6 }] }))
    .resolves.toEqual(['one']);

  full.mockRestore();
  await sendCommand('stage_recovery_attachment', stage);
  const files = [{ id: 'one', size: 6 }, { id: 'two', size: 1 }];
  await expect(sendCommand('missing_recovery_attachments', { key: 'composer-a', files }))
    .resolves.toEqual(['two']);
  // A file of the wrong length does not count.
  await expect(sendCommand('missing_recovery_attachments', { key: 'composer-a', files: [{ id: 'one', size: 7 }] }))
    .resolves.toEqual(['one']);
});
