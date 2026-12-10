// @vitest-environment jsdom

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { useConfirm } from '@/composables/useConfirm';
import { useKeychainAccess } from './useKeychainAccess';

const unlock = vi.hoisted(() => vi.fn());

vi.mock('@/services/backend/backup', () => ({ backendUnlockCredentialKey: unlock }));
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }));

const failure = (key: string) => new Error(JSON.stringify({ key }));

describe('useKeychainAccess', () => {
  beforeEach(() => {
    unlock.mockReset().mockResolvedValue(undefined);
  });

  it('says why before the system asks, then runs the action again', async () => {
    const { state, answer } = useConfirm();
    const action = vi.fn()
      .mockRejectedValueOnce(failure('backend.errors.keychainPromptPending'))
      .mockResolvedValueOnce('done');
    const result = useKeychainAccess().withKeychainAccess(action);

    await vi.waitFor(() => expect(state.pending).not.toBeNull());
    expect(state.pending?.title).toBe('settings.accounts.credentialLock.promptTitle');
    expect(unlock).not.toHaveBeenCalled();
    answer(true);

    await expect(result).resolves.toBe('done');
    expect(unlock).toHaveBeenCalledOnce();
  });

  it('offers a retry after a refusal and leaves things alone when declined', async () => {
    const { state, answer } = useConfirm();
    const action = vi.fn().mockRejectedValue(failure('backend.errors.keychainAccessDenied'));
    const result = useKeychainAccess().withKeychainAccess(action);

    await vi.waitFor(() => expect(state.pending).not.toBeNull());
    expect(state.pending?.body).toBe('settings.accounts.credentialLock.deniedDetail');
    expect(state.pending?.confirmLabel).toBe('settings.accounts.credentialLock.retry');
    answer(false);

    await expect(result).resolves.toBeNull();
    expect(unlock).not.toHaveBeenCalled();
    expect(action).toHaveBeenCalledOnce();
  });

  it('explains again when a second entry has to ask', async () => {
    const { state, answer } = useConfirm();
    const action = vi.fn()
      .mockRejectedValueOnce(failure('backend.errors.keychainPromptPending'))
      .mockRejectedValueOnce(failure('backend.errors.keychainPromptPending'))
      .mockResolvedValueOnce('done');
    unlock.mockRejectedValueOnce(failure('backend.errors.keychainPromptPending'));
    const result = useKeychainAccess().withKeychainAccess(action);

    for (let round = 1; round <= 2; round += 1) {
      await vi.waitFor(() => {
        expect(action).toHaveBeenCalledTimes(round);
        expect(state.pending).not.toBeNull();
      });
      answer(true);
    }

    await expect(result).resolves.toBe('done');
    expect(unlock).toHaveBeenCalledTimes(2);
  });

  it('passes every other failure on', async () => {
    const error = failure('backend.errors.restoreKeyMismatch');
    await expect(useKeychainAccess().withKeychainAccess(() => Promise.reject(error))).rejects.toBe(error);
  });
});
