// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';

afterEach(() => { vi.restoreAllMocks(); localStorage.clear(); });

it('reports a recovery file that could not be stored, as the backend would', async () => {
  const { sendCommand } = await import('./mock');
  const stage = { key: 'composer-a', id: 'one', contentBase64: 'UmVwb3J0' };
  const full = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('quota'); });
  await expect(sendCommand('stage_recovery_attachment', stage)).rejects.toBeTruthy();
  await expect(sendCommand('missing_recovery_attachments', { key: 'composer-a', ids: ['one'] }))
    .resolves.toEqual(['one']);

  full.mockRestore();
  await sendCommand('stage_recovery_attachment', stage);
  await expect(sendCommand('missing_recovery_attachments', { key: 'composer-a', ids: ['one', 'two'] }))
    .resolves.toEqual(['two']);
});
