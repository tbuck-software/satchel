import { useI18n } from 'vue-i18n';
import { backendDismissPermissionHint, backendFinishPermissionStep, type BackendPendingPermissionStep } from '@/services/backend';
import { useAccountsStore } from '@/stores/accounts';
import { useInvitesStore } from '@/stores/invites';
import { backendErrorKey } from '@/utils/backendErrors';
import { hasOptionalGrant, type OAuthPurpose } from '@/utils/oauthGrants';
import { offersFor, type PermissionOffer } from '@/utils/permissionOffers';

export type RecoveredConsent = BackendPendingPermissionStep;

/** Ask for, and turn down, the optional permissions of one account. */
export function usePermissionGrant() {
  const { t } = useI18n();
  const accounts = useAccountsStore();

  function offerTitle(offer: PermissionOffer): string {
    return t(`permissions.offer.${offer.id}.${offer.editing ? 'editTitle' : 'title'}`);
  }

  /** Remember "not now", so the hint stays away until a new purpose appears. */
  async function dismiss(accountId: string, offers: PermissionOffer[]) {
    if (offers.length === 0) return;
    await backendDismissPermissionHint(accountId, offers.flatMap((offer) => offer.purposes));
    await accounts.load();
  }

  /**
   * Judged from the flow's own answer, not from a reloaded account list. The
   * backend has already recorded what was offered and not granted.
   */
  async function settle(
    accountId: string,
    asked: OAuthPurpose[],
    offered: OAuthPurpose[],
    flow: () => Promise<{ granted_scopes?: string[] | null } | undefined>,
  ): Promise<PermissionOffer[]> {
    const provider = accounts.accounts.find((entry) => entry.id === accountId)?.provider;
    if (provider !== 'gmail' && provider !== 'outlook') return [];
    let granted: string[] | null | undefined;
    try {
      granted = (await flow())?.granted_scopes;
    } catch (error) {
      // Saying no on the provider's page turns everything down; the rest stays retryable.
      const cause = error instanceof Error ? error.cause : error;
      if (backendErrorKey(cause) !== 'backend.errors.oauthAuthorizationCancelled') throw error;
      accounts.markPermissionsDismissed(accountId, offered);
      return offersFor(provider, asked);
    }
    const missing = (purpose: OAuthPurpose) => !hasOptionalGrant(provider, purpose, granted);
    accounts.markPermissionsDismissed(accountId, offered.filter(missing));
    if (offersFor(provider, asked.filter((purpose) => !missing(purpose))).some((offer) => offer.id === 'calendar')) {
      void useInvitesStore().syncRemote();
    }
    return offersFor(provider, asked.filter(missing));
  }

  const purposesOf = (offers: PermissionOffer[]) => offers.flatMap((offer) => offer.purposes);

  /**
   * One consent for all offers. Returns what the user left out on the provider's
   * page. `wizard`: everything the setup step showed, ticked or not.
   */
  function grant(
    accountId: string,
    offers: PermissionOffer[],
    wizard?: { offered: PermissionOffer[]; onStarted?: (state: string) => void },
  ) {
    const asked = purposesOf(offers);
    const offered = wizard && purposesOf(wizard.offered);
    return settle(accountId, asked, offered ?? asked, () =>
      accounts.startReauth(accountId, asked, wizard && { offered: offered ?? asked, onStarted: wizard.onStarted }));
  }

  /** `grant`, for a consent another process started. */
  function resume(pending: RecoveredConsent) {
    return settle(pending.account_id, pending.selected as OAuthPurpose[], pending.offered as OAuthPurpose[],
      () => accounts.awaitOAuthFlow(pending.state));
  }

  /** Acknowledge one wizard flow's recorded consent; a retry's newer one stays. */
  const finish = (accountId: string, state: string) => backendFinishPermissionStep(accountId, state);

  return { offerTitle, dismiss, grant, resume, finish };
}
