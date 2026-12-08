/**
 * Whether an account's recorded OAuth grant covers an optional feature.
 *
 * Google reports exact scope URLs. Microsoft reports Graph permissions with
 * or without their resource prefix and in the registration's spelling, so
 * Outlook scopes compare by their bare, case-folded name — as the backend's
 * `outlook_scope_granted` does.
 */
const GOOGLE_SCOPES = {
  calendar: 'https://www.googleapis.com/auth/calendar.readonly',
  contacts: 'https://www.googleapis.com/auth/contacts.readonly',
  calendar_write: 'https://www.googleapis.com/auth/calendar.events',
  rules: 'https://www.googleapis.com/auth/gmail.settings.basic',
} as const;

const OUTLOOK_SCOPES = {
  calendar: 'calendars.readwrite',
  rules: 'mailboxsettings.readwrite',
} as const;

function bareScope(scope: string): string {
  return scope.slice(scope.lastIndexOf('/') + 1).toLowerCase();
}

export function hasOptionalGrant(
  provider: 'gmail' | 'outlook',
  purpose: 'contacts' | 'calendar' | 'calendar_write' | 'rules',
  grantedScopes: readonly string[] | null | undefined,
): boolean {
  const scopes = grantedScopes ?? [];
  if (provider === 'outlook') {
    if (purpose === 'rules') return scopes.some((scope) => bareScope(scope) === OUTLOOK_SCOPES.rules);
    return (purpose === 'calendar' || purpose === 'calendar_write')
      && scopes.some((scope) => bareScope(scope) === OUTLOOK_SCOPES.calendar);
  }
  // Writing events needs the read grant too: the mirror shows the result with it.
  if (purpose === 'calendar_write') return scopes.includes(GOOGLE_SCOPES.calendar_write) && scopes.includes(GOOGLE_SCOPES.calendar);
  return scopes.includes(GOOGLE_SCOPES[purpose]);
}
