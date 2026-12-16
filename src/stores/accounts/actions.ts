import type { Ref } from 'vue';
import type { Account } from '@/types/mail';
import {
  backendClearAccountOauthError,
  backendPollOauthFlow,
  backendResetStoredCredentials,
  backendSetAccountAvatar,
  backendSetAccountColor,
  backendSetAccountNames,
  backendSetAccountVisibility,
  backendStartOauthFlow,
  backendUnlockCredentialKey,
  translateBackendError,
  type BackendAccountVisibilityPolicy,
  type BackendAccountVisibilityStatus,
} from '@/services/backend';
import { t } from '@/i18n/runtime';
import { ensureBackendErrorMessages } from '@/utils/backendErrors';
import { useToast } from '@/composables/useToast';
import type { OAuthPurpose } from '@/utils/oauthGrants';

export interface AccountActionsDependencies {
  accounts: Ref<Account[]>;
  visibilityBusy: Ref<boolean>;
  visibilityFor(accountId: string): BackendAccountVisibilityStatus | undefined;
  bumpVisibilityRequest(): void;
  refreshVisibility(): Promise<boolean>;
  load(): Promise<void>;
  loadAccounts(): Promise<void>;
  loadCredentialLock(): Promise<void>;
  patchAccount(accountId: string, change: Partial<Account>): void;
  connectionStore: {
    clearBackendError(source: string): void;
    reportBackendError(source: string, error: unknown): void;
    clearAccountSyncFailure(accountId: string): void;
    requestRetry(): void;
  };
}

/**
 * Write, OAuth, visibility, and credential recovery actions for accounts,
 * loaded lazily on the first mutation so startup keeps only the read surface.
 */
export function createAccountActions({
  accounts,
  visibilityBusy,
  visibilityFor,
  bumpVisibilityRequest,
  refreshVisibility,
  load,
  loadAccounts,
  loadCredentialLock,
  patchAccount,
  connectionStore,
}: AccountActionsDependencies) {
  const toast = useToast();

  async function setVisibility(accountId: string, policy: BackendAccountVisibilityPolicy): Promise<boolean> {
    if (visibilityBusy.value) return false;
    visibilityBusy.value = true;
    bumpVisibilityRequest();
    try {
      await backendSetAccountVisibility(accountId, policy);
      if (!await refreshVisibility()) {
        toast.error(t('accountVisibility.saveFailed'));
        return false;
      }
      connectionStore.clearBackendError('accounts');
      return true;
    } catch (error) {
      connectionStore.reportBackendError('accounts', error);
      toast.error(t('accountVisibility.saveFailed'));
      return false;
    } finally {
      visibilityBusy.value = false;
    }
  }

  async function showToday(accountId: string, visible: boolean) {
    if (!await refreshVisibility()) return false;
    const row = visibilityFor(accountId);
    if (!row) return;
    return setVisibility(accountId, { ...row.policy, override_date: row.local_date, override_visible: visible });
  }

  /** Ask the system for the key now; the banner follows the outcome. */
  async function unlockCredentialKey() {
    try {
      await backendUnlockCredentialKey();
    } finally {
      await Promise.all([loadCredentialLock(), loadAccounts()]);
    }
  }

  /** Clear what a lost key sealed; mail and account ids stay, accounts ask for a new sign-in. */
  async function resetStoredCredentials() {
    await backendResetStoredCredentials();
    await Promise.all([loadCredentialLock(), loadAccounts()]);
  }

  /** A single purpose must be granted; the members of a list may each be declined. */
  async function startReauth(
    accountId: string,
    purpose?: OAuthPurpose | OAuthPurpose[],
    wizard?: { offered: OAuthPurpose[]; onStarted?: (state: string) => void },
  ) {
    const account = accounts.value.find((a) => a.id === accountId);
    if (!account) return;
    if (account.provider !== 'gmail' && account.provider !== 'outlook') {
      return;
    }
    const flow = await backendStartOauthFlow({
      accountId,
      provider: account.provider,
      ...(typeof purpose === 'string' ? { purpose } : { purposes: purpose }),
      ...(wizard && { offered: wizard.offered, wizardStep: true }),
    });
    wizard?.onStarted?.(flow.state);
    // A phone has no desktop session for the Rust opener; open it from the shell.
    if (!flow.browser_opened) {
      const { openOAuthAuthorizationUrl } = await import('@/utils/mobileOAuth');
      await openOAuthAuthorizationUrl(flow.authorization_url);
    }
    return awaitOAuthFlow(flow.state);
  }

  /** Wait for a flow and take over what it connected. */
  async function awaitOAuthFlow(state: string) {
    const connection = await waitForOAuthCompletion(state);
    if (connection) {
      connectionStore.clearAccountSyncFailure(connection.account_id);
      // The reload may be late, superseded or failing; the flow's answer is not.
      if (connection.granted_scopes) {
        patchAccount(connection.account_id, { oauthScopes: connection.granted_scopes });
      }
    }
    connectionStore.requestRetry();
    await load();
    return connection;
  }

  async function waitForOAuthCompletion(state: string) {
    const deadline = Date.now() + 2 * 60_000;
    while (Date.now() < deadline) {
      await new Promise((resolve) => {
        window.setTimeout(resolve, 1_000);
      });
      const result = await backendPollOauthFlow(state);
      if (result.status === 'completed') {
        return result.result ?? undefined;
      }
      if (result.status === 'failed') {
        await ensureBackendErrorMessages();
        // The cause keeps the key, which says whether the user said no.
        throw new Error(t('settings.accounts.reauth.failed', {
          error: translateBackendError(result.error) || t('errors.backendUnknown'),
        }), { cause: result.error });
      }
    }
    throw new Error(t('settings.accounts.reconnect.timeout'));
  }

  /** Change an account in place; the backend call decides, a refusal rolls back with a toast. */
  async function updateAccount(accountId: string, change: Partial<Account>, send: () => Promise<unknown>, failed: string) {
    const index = accounts.value.findIndex((account) => account.id === accountId);
    const before = accounts.value[index];
    if (!before) return false;
    accounts.value[index] = { ...before, ...change };
    try {
      await send();
      return true;
    } catch (error) {
      const current = accounts.value.findIndex((account) => account.id === accountId);
      if (current >= 0) accounts.value[current] = before;
      toast.error(translateBackendError(error) || failed);
      return false;
    }
  }

  function setColor(accountId: string, color: string) {
    return updateAccount(accountId, { color }, () => backendSetAccountColor(accountId, color), t('accountAppearance.saveFailed'));
  }

  function setAvatar(accountId: string, avatar: string | null) {
    return updateAccount(accountId, { avatar }, () => backendSetAccountAvatar(accountId, avatar), t('accountAppearance.saveFailed'));
  }

  function setNames(accountId: string, label: string | null, senderName: string) {
    const cleanLabel = label?.trim() || null;
    const cleanSender = senderName.trim();
    const email = accounts.value.find((account) => account.id === accountId)?.email ?? '';
    return updateAccount(
      accountId,
      { label: cleanLabel, senderName: cleanSender, displayName: cleanLabel || cleanSender || email },
      () => backendSetAccountNames(accountId, cleanLabel, cleanSender),
      t('settings.accounts.names.saveFailed'),
    );
  }

  async function clearAuthError(accountId: string) {
    try {
      await backendClearAccountOauthError(accountId);
    } catch {}
    const idx = accounts.value.findIndex((a) => a.id === accountId);
    const existing = idx >= 0 ? accounts.value[idx] : undefined;
    if (idx >= 0 && existing) {
      accounts.value[idx] = {
        ...existing,
        lastOauthError: null,
        lastOauthErrorAt: null,
      };
    }
  }

  return {
    setVisibility,
    showToday,
    unlockCredentialKey,
    resetStoredCredentials,
    startReauth,
    awaitOAuthFlow,
    setColor,
    setAvatar,
    setNames,
    clearAuthError,
  };
}

export type AccountActions = ReturnType<typeof createAccountActions>;
