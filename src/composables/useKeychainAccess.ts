import { useI18n } from 'vue-i18n';
import { useConfirm } from '@/composables/useConfirm';
import { backendUnlockCredentialKey } from '@/services/backend/backup';
import { backendErrorKey } from '@/utils/backendErrors';

/**
 * For an action that may need the credential key from the macOS keychain: say
 * why the system will ask before it does, and offer another go after a refusal.
 */
export function useKeychainAccess() {
  const { t } = useI18n();
  const { ask } = useConfirm();

  function isKeychainError(error: unknown) {
    const key = backendErrorKey(error);
    return key === 'backend.errors.keychainAccessDenied' || key === 'backend.errors.keychainPromptPending';
  }

  /** Resolves to `null` when the user does not want the system to ask. */
  async function withKeychainAccess<T>(action: () => Promise<T>): Promise<T | null> {
    // Each round is one explanation for one entry; Cancel ends it.
    for (;;) {
      try {
        return await action();
      } catch (error) {
        if (!isKeychainError(error)) throw error;
        const denied = backendErrorKey(error) === 'backend.errors.keychainAccessDenied';
        const ok = await ask({
          title: t(denied ? 'settings.accounts.credentialLock.deniedTitle' : 'settings.accounts.credentialLock.promptTitle'),
          body: t(denied ? 'settings.accounts.credentialLock.deniedDetail' : 'settings.accounts.credentialLock.promptDetail'),
          confirmLabel: t(denied ? 'settings.accounts.credentialLock.retry' : 'settings.accounts.credentialLock.promptAction'),
        });
        if (!ok) return null;
        try {
          await backendUnlockCredentialKey();
        } catch (unlockError) {
          // A second entry has to ask: the next round explains it.
          if (!isKeychainError(unlockError)) throw unlockError;
        }
      }
    }
  }

  return { withKeychainAccess };
}
