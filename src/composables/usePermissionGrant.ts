import { useI18n } from 'vue-i18n';
import { backendDismissPermissionHint } from '@/services/backend';
import { useAccountsStore } from '@/stores/accounts';
import { useInvitesStore } from '@/stores/invites';
import { missingOffers, type PermissionOffer } from '@/utils/permissionOffers';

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

  /** One consent for all offers. Returns what the user left out on the provider's page. */
  async function grant(accountId: string, offers: PermissionOffer[]): Promise<PermissionOffer[]> {
    await accounts.startReauth(accountId, offers.flatMap((offer) => offer.purposes));
    const account = accounts.accounts.find((entry) => entry.id === accountId);
    const asked = new Set(offers.flatMap((offer) => offer.purposes));
    const declined = missingOffers(account?.provider ?? '', account?.oauthScopes).flatMap((offer) => {
      const purposes = offer.purposes.filter((purpose) => asked.has(purpose));
      return purposes.length ? [{ ...offer, purposes }] : [];
    });
    // Asked and left out counts as turned down.
    await dismiss(accountId, declined);
    if (offers.some((offer) => offer.id === 'calendar')) void useInvitesStore().syncRemote();
    return declined;
  }

  return { offerTitle, dismiss, grant };
}
