/**
 * Whether an account's recorded OAuth grant covers an optional feature.
 *
 * Google reports exact scope URLs. Microsoft reports Graph permissions with
 * or without their resource prefix and in the registration's spelling, so
 * Outlook scopes compare by their bare, case-folded name — as the backend's
 * `outlook_scope_granted` does.
 */
/** Optional permissions a flow can ask for on top of mail; the backend's `OAuthPurpose`. */
export type OAuthPurpose = 'contacts' | 'contacts_write' | 'calendar' | 'calendar_write' | 'rules';

const GOOGLE_SCOPES = {
  calendar: 'https://www.googleapis.com/auth/calendar.readonly',
  contacts: 'https://www.googleapis.com/auth/contacts.readonly',
  contacts_write: 'https://www.googleapis.com/auth/contacts',
  calendar_write: 'https://www.googleapis.com/auth/calendar.events',
  rules: 'https://www.googleapis.com/auth/gmail.settings.basic',
} as const;

// No `contacts`: Outlook's mail sign-in reads them already.
const OUTLOOK_SCOPES: Partial<Record<OAuthPurpose, string>> = {
  calendar: 'calendars.readwrite',
  calendar_write: 'calendars.readwrite',
  contacts_write: 'contacts.readwrite',
  rules: 'mailboxsettings.readwrite',
};

function bareScope(scope: string): string {
  return scope.slice(scope.lastIndexOf('/') + 1).toLowerCase();
}

export function hasOptionalGrant(
  provider: 'gmail' | 'outlook',
  purpose: OAuthPurpose,
  grantedScopes: readonly string[] | null | undefined,
): boolean {
  const scopes = grantedScopes ?? [];
  if (provider === 'outlook') {
    return scopes.some((scope) => bareScope(scope) === OUTLOOK_SCOPES[purpose]);
  }
  // Writing events needs the read grant too: the mirror shows the result with it.
  if (purpose === 'calendar_write') return scopes.includes(GOOGLE_SCOPES.calendar_write) && scopes.includes(GOOGLE_SCOPES.calendar);
  // Write access reads too, as the backend's mirrors know.
  if (purpose === 'contacts' && scopes.includes(GOOGLE_SCOPES.contacts_write)) return true;
  if (purpose === 'calendar' && scopes.includes(GOOGLE_SCOPES.calendar_write)) return true;
  return scopes.includes(GOOGLE_SCOPES[purpose]);
}
