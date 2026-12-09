import type { Account } from '@/types/mail';
import { hasOptionalGrant, type OAuthPurpose } from '@/utils/oauthGrants';

/**
 * What "grant more" offers, one checkbox each. A new purpose gets a row or
 * joins one. `editOnly`: the mail sign-in already covers reading.
 */
const OFFERS = [
  { id: 'calendar', gmail: ['calendar', 'calendar_write'], outlook: ['calendar'], editOnly: null },
  { id: 'contacts', gmail: ['contacts', 'contacts_write'], outlook: ['contacts_write'], editOnly: 'outlook' },
  { id: 'rules', gmail: ['rules'], outlook: ['rules'], editOnly: null },
] as const;

export interface PermissionOffer {
  id: typeof OFFERS[number]['id'];
  /** The purposes of this offer that are still missing. */
  purposes: OAuthPurpose[];
  /** Reading works already; only changing is missing. */
  editing: boolean;
}

/** The offers covering `purposes`. */
export function offersFor(provider: string, purposes: readonly string[]): PermissionOffer[] {
  if (provider !== 'gmail' && provider !== 'outlook') return [];
  return OFFERS.flatMap((offer) => {
    const all: readonly OAuthPurpose[] = offer[provider];
    const covered = all.filter((purpose) => purposes.includes(purpose));
    if (covered.length === 0) return [];
    return [{ id: offer.id, purposes: covered, editing: offer.editOnly === provider || covered.length < all.length }];
  });
}

export function missingOffers(
  provider: string,
  grantedScopes: readonly string[] | null | undefined,
): PermissionOffer[] {
  if (provider !== 'gmail' && provider !== 'outlook') return [];
  const purposes = OFFERS.flatMap((offer): readonly OAuthPurpose[] => offer[provider]);
  return offersFor(provider, purposes.filter((purpose) => !hasOptionalGrant(provider, purpose, grantedScopes)));
}

/**
 * What the hint asks an existing account for: missing and not yet turned down.
 * Nothing while the sign-in is broken (the reauth notice comes first) or the
 * granted scopes are unknown.
 */
export function offersToHint(account: Account): PermissionOffer[] {
  if (account.kind !== 'email' || account.lastOauthError || !account.oauthScopes) return [];
  const dismissed = new Set(account.dismissedPermissions);
  return missingOffers(account.provider, account.oauthScopes).flatMap((offer) => {
    const purposes = offer.purposes.filter((purpose) => !dismissed.has(purpose));
    return purposes.length ? [{ ...offer, purposes }] : [];
  });
}
