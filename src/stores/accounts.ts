import { computed, onScopeDispose, ref } from 'vue';
import { defineStore } from 'pinia';
import type { Account } from '@/types/mail';
import {
  backendCommandsAvailable,
  backendGetAccountVisibility,
  type BackendAccountVisibilityPolicy,
  type BackendAccountVisibilityStatus,
  backendCredentialsStatus,
  backendGetSourceCapabilities,
  backendListAccounts,
  type SourceCapabilities,
} from '@/services/backend';
import { useConnectionStore } from '@/stores/connection';
import { t } from '@/i18n/runtime';
import { ACCOUNT_COLORS, DEFAULT_ACCOUNT_COLOR } from '@/config/accountColors';
import { createLazyLoader } from '@/utils/lazyOnce';
import { ensureBackendErrorMessages } from '@/utils/backendErrors';
import type { OAuthPurpose } from '@/utils/oauthGrants';

type ActionsModule = typeof import('@/stores/accounts/actions');
type CreateAccountActions = ActionsModule['createAccountActions'];
type AccountActions = ReturnType<CreateAccountActions>;
type AccountActionsDependencies = Parameters<CreateAccountActions>[0];

const actionsFactory = createLazyLoader<CreateAccountActions>(() =>
  import('@/stores/accounts/actions').then((mod) => mod.createAccountActions),
);

function normalizeProvider(input: string): Account['provider'] {
  return input || 'imap';
}

export const useAccountsStore = defineStore('accounts', () => {
  const connectionStore = useConnectionStore();
  const accounts = ref<Account[]>([]);
  const activeAccountId = ref('');
  let accountSelectionExplicit = false;
  const capabilities = ref<Record<string, SourceCapabilities>>({});
  const visibility = ref<BackendAccountVisibilityStatus[]>([]);
  const visibilityReady = ref(false);
  const visibilityBusy = ref(false);
  const restingAccountIds = computed(() => new Set(visibility.value.filter(row => !row.visible).map(row => row.account_id)));
  const visibilityKey = computed(() => [...restingAccountIds.value].sort().join(','));
  function isVisible(accountId: string): boolean {
    return !restingAccountIds.value.has(accountId);
  }
  function visibilityFor(accountId: string): BackendAccountVisibilityStatus | undefined {
    return visibility.value.find(row => row.account_id === accountId);
  }
  /** Shown today against its schedule, until local midnight. */
  function isPeeked(accountId: string): boolean {
    const row = visibilityFor(accountId);
    return Boolean(row && isVisible(accountId) && row.policy.mode !== 'always'
      && row.policy.override_date === row.local_date && row.policy.override_visible === true);
  }
  let visibilityRequest = 0;
  let visibilityTimer: ReturnType<typeof setInterval> | undefined;
  async function refreshVisibility() {
    if (!backendCommandsAvailable()) return false;
    const request = ++visibilityRequest;
    try {
      const next = await backendGetAccountVisibility();
      if (request !== visibilityRequest) return false;
      if (JSON.stringify(next) !== JSON.stringify(visibility.value)) visibility.value = next;
      // A single mailbox is selected automatically at startup. That is not
      // an explicit request to keep looking at it after its window ends.
      if (!accountSelectionExplicit && next.some(row => row.account_id === activeAccountId.value && !row.visible)) {
        activeAccountId.value = '';
      }
      visibilityReady.value = true;
      if (!visibilityTimer) {
        visibilityTimer = setInterval(() => void refreshVisibility(), 15_000);
        if (typeof window !== 'undefined') {
          window.addEventListener('focus', refreshVisibility);
          document.addEventListener('visibilitychange', refreshVisibility);
        }
      }
      return true;
    } catch (error) {
      connectionStore.reportBackendError('accounts', error);
      return false;
    }
  }
  onScopeDispose(() => {
    if (visibilityTimer) clearInterval(visibilityTimer);
    if (typeof window !== 'undefined') {
      window.removeEventListener('focus', refreshVisibility);
      document.removeEventListener('visibilitychange', refreshVisibility);
    }
  });
  let actions: AccountActions | null = null;
  function getActionDeps(): AccountActionsDependencies {
    return {
      accounts,
      visibilityBusy,
      visibilityFor,
      bumpVisibilityRequest: () => { ++visibilityRequest; },
      refreshVisibility,
      load,
      loadAccounts,
      loadCredentialLock,
      patchAccount,
      connectionStore,
    };
  }
  function withActions<R>(run: (a: AccountActions) => Promise<R>): Promise<R> {
    if (actions) return run(actions);
    if (actionsFactory.value) {
      actions = actionsFactory.value(getActionDeps());
      return run(actions);
    }
    return actionsFactory.load().then((factory) => {
      actions ??= factory(getActionDeps());
      return run(actions);
    });
  }

  function setVisibility(accountId: string, policy: BackendAccountVisibilityPolicy): Promise<boolean> {
    return withActions((a) => a.setVisibility(accountId, policy));
  }
  function showToday(accountId: string, visible: boolean) {
    return withActions((a) => a.showToday(accountId, visible));
  }


  const fallbackCapabilities: SourceCapabilities = {
    can_reply: false,
    can_forward: false,
    can_compose: false,
    has_folders: false,
    remote_flags: false,
    remote_archive: false,
    remote_delete: false,
    has_recipients: false,
    default_notify: false,
  };

  const activeAccount = computed(() =>
    accounts.value.find((account) => account.id === activeAccountId.value),
  );
  // An empty id is the deliberate cross-account scope. Keep that meaning
  // available before the asynchronous account list has arrived as well, so
  // startup never describes the aggregate Inbox as an invalid selection.
  const accountScopeLabel = computed(() => activeAccount.value?.email ?? t('folders.allAccounts'));
  const emailAccounts = computed(() =>
    accounts.value.filter((account) => capabilitiesFor(account).can_compose),
  );

  function capabilitiesFor(accountOrKind?: Account | Account['kind'] | null): SourceCapabilities {
    const kind = typeof accountOrKind === 'string' ? accountOrKind : accountOrKind?.kind;
    // POP3 accounts are kind "email" but the protocol has no folders or
    // server-side flags, so the provider wins when it has its own profile.
    const provider = typeof accountOrKind === 'string' ? undefined : accountOrKind?.provider;
    if (provider && capabilities.value[provider]) {
      return capabilities.value[provider];
    }
    return (kind && capabilities.value[kind]) || {
      ...fallbackCapabilities,
      ...(kind === 'email'
        ? {
            can_reply: true,
            can_forward: true,
            can_compose: true,
            has_folders: true,
            remote_flags: true,
            remote_archive: true,
            remote_delete: true,
            has_recipients: true,
            default_notify: true,
          }
        : {}),
    };
  }

  function setActiveAccount(accountId: string) {
    if (!accountId || accounts.value.some((account) => account.id === accountId)) {
      activeAccountId.value = accountId;
      accountSelectionExplicit = true;
    }
  }

  function addAccount(input: { displayName: string; label?: string; email: string; provider: Account['provider'] }): Account {
    const id = `acc-${Date.now().toString(36)}`;
    const colorIndex = accounts.value.length % ACCOUNT_COLORS.length;
    const senderName = input.displayName || input.email.split('@')[0]!;
    const label = input.label?.trim() || null;
    const account: Account = {
      id,
      displayName: label || senderName,
      label,
      senderName,
      email: input.email,
      provider: input.provider,
      kind: 'email',
      // colorIndex is taken modulo the palette length.
      color: ACCOUNT_COLORS[colorIndex]?.value ?? DEFAULT_ACCOUNT_COLOR,
    };
    accounts.value = [...accounts.value, account];
    activeAccountId.value = id;
    return account;
  }

  /**
   * Why stored credentials cannot be used: the key is out of reach, or rows
   * hold values Satchel did not encrypt. Either way the accounts stay locked,
   * and a log line nobody reads is not how the user should find out.
   */
  const credentialLock = ref<{
    keyUnavailable: boolean;
    keyLost: boolean;
    /** The system's keychain question: not asked yet, or refused. */
    keychain: 'prompt' | 'denied' | null;
    unreadableAccounts: number;
  } | null>(null);

  async function loadCredentialLock() {
    if (!backendCommandsAvailable()) return;
    try {
      const status = await backendCredentialsStatus();
      credentialLock.value = !status.master_key_present || status.plaintext_accounts > 0
        ? {
          keyUnavailable: !status.master_key_present,
          keyLost: status.master_key_lost,
          keychain: status.keychain_prompt_pending ? 'prompt'
            : status.keychain_access_denied ? 'denied' : null,
          unreadableAccounts: status.plaintext_accounts,
        }
        : null;
    } catch {
      credentialLock.value = null;
    }
  }

  /** Ask the system for the key now; the banner follows the outcome. */
  function unlockCredentialKey() {
    return withActions((a) => a.unlockCredentialKey());
  }

  /** Clear what a lost key sealed; mail and account ids stay, accounts ask for a new sign-in. */
  function resetStoredCredentials() {
    return withActions((a) => a.resetStoredCredentials());
  }

  let loadRequestId = 0;

  async function load() {
    void loadCredentialLock();
    await loadAccounts();
  }

  /** `load` without the status read, for callers that await their own. */
  async function loadAccounts() {
    const requestId = ++loadRequestId;
    try {
      const [rows] = await Promise.all([backendListAccounts(), refreshVisibility()]);
      const nextCapabilities = await backendGetSourceCapabilities().catch(() => null);
      if (requestId !== loadRequestId) return;
      // Persisted backend error keys (e.g. `backend.errors.transferSignIn`) are
      // rendered directly by AccountReauthBanner on cold start; ensure the error
      // catalogue is loaded before publishing accounts that carry one.
      if (rows.some((row) => row.last_oauth_error || row.last_sync_error)) {
        await ensureBackendErrorMessages();
        if (requestId !== loadRequestId) return;
      }
      if (nextCapabilities) capabilities.value = nextCapabilities;
      accounts.value = rows.map((row) => ({
        id: row.id,
        displayName: row.label?.trim() || row.display_name?.trim() || row.email,
        label: row.label ?? null,
        senderName: row.display_name,
        email: row.email,
        provider: normalizeProvider(row.provider),
        kind: row.kind ?? 'email',
        color: row.color || DEFAULT_ACCOUNT_COLOR,
        avatar: row.avatar ?? null,
        lastOauthError: row.last_oauth_error ?? null,
        lastOauthErrorAt: row.last_oauth_error_at ?? null,
        lastSyncAt: row.last_sync_at ?? null,
        syncStatus: row.sync_status ?? null,
        lastSyncError: row.last_sync_error ?? null,
        lastSyncErrorAt: row.last_sync_error_at ?? null,
        syncProgressJson: row.sync_progress_json ?? null,
        oauthScopes: row.oauth_scopes,
        dismissedPermissions: row.dismissed_permissions,
      }));
      connectionStore.clearBackendError('accounts');

      if (rows.length === 0) {
        activeAccountId.value = '';
        return;
      }

      if (!rows.some((account) => account.id === activeAccountId.value)) {
        if (!activeAccountId.value && accountSelectionExplicit) return;
        accountSelectionExplicit = false;
        const soleAccount = rows.length === 1 ? rows[0] : undefined;
        activeAccountId.value = soleAccount && isVisible(soleAccount.id) ? soleAccount.id : '';
      }
    } catch (error) {
      if (requestId !== loadRequestId) return;
      if (backendCommandsAvailable()) {
        connectionStore.reportBackendError('accounts', error);
      }
    }
  }

  const accountsWithAuthError = computed(() =>
    accounts.value.filter((a) => a.lastOauthError && a.lastOauthError.trim().length > 0),
  );

  function patchAccount(accountId: string, change: Partial<Account>) {
    const index = accounts.value.findIndex((account) => account.id === accountId);
    const before = accounts.value[index];
    if (before) accounts.value[index] = { ...before, ...change };
  }

  /** Mirrors what the backend recorded, without waiting for a reload. */
  function markPermissionsDismissed(accountId: string, purposes: readonly string[]) {
    const known = accounts.value.find((account) => account.id === accountId)?.dismissedPermissions;
    patchAccount(accountId, { dismissedPermissions: [...new Set([...(known ?? []), ...purposes])] });
  }

  function startReauth(
    accountId: string,
    purpose?: OAuthPurpose | OAuthPurpose[],
    wizard?: { offered: OAuthPurpose[]; onStarted?: (state: string) => void },
  ) {
    const account = accounts.value.find((a) => a.id === accountId);
    if (!account || (account.provider !== 'gmail' && account.provider !== 'outlook')) {
      return Promise.resolve(undefined);
    }
    return withActions((a) => a.startReauth(accountId, purpose, wizard));
  }

  function awaitOAuthFlow(state: string) {
    return withActions((a) => a.awaitOAuthFlow(state));
  }

  function setColor(accountId: string, color: string) {
    return withActions((a) => a.setColor(accountId, color));
  }

  function setAvatar(accountId: string, avatar: string | null) {
    return withActions((a) => a.setAvatar(accountId, avatar));
  }

  function setNames(accountId: string, label: string | null, senderName: string) {
    return withActions((a) => a.setNames(accountId, label, senderName));
  }

  function clearAuthError(accountId: string) {
    return withActions((a) => a.clearAuthError(accountId));
  }

  return {
    accounts,
    visibility,
    visibilityReady,
    visibilityBusy,
    visibilityKey,
    isVisible,
    isPeeked,
    visibilityFor,
    refreshVisibility,
    setVisibility,
    showToday,
    activeAccountId,
    activeAccount,
    accountScopeLabel,
    emailAccounts,
    capabilities,
    capabilitiesFor,
    accountsWithAuthError,
    credentialLock,
    loadCredentialLock,
    resetStoredCredentials,
    unlockCredentialKey,
    setActiveAccount,
    addAccount,
    load,
    startReauth,
    awaitOAuthFlow,
    markPermissionsDismissed,
    clearAuthError,
    setColor,
    setAvatar,
    setNames,
  };
});
