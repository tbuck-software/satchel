import { cleanContactName, contactFallbackName } from './contactIdentity';

interface CardTitleSource {
  display_name?: string | null;
  given_name?: string | null;
  family_name?: string | null;
  organization?: string | null;
  emails: Array<{ value: string; primary?: boolean }>;
  phones: Array<{ value: string }>;
}

/** The address a card is known by: the primary one, else the first. */
export function cardPrimaryEmail(fields: Pick<CardTitleSource, 'emails'>): string | null {
  const email = (fields.emails.find((item) => item.primary) ?? fields.emails[0])?.value.trim().toLowerCase();
  return email || null;
}

/** What a card is called in a list; a card with only a phone number still has a title. */
export function cardTitle(fields: CardTitleSource): string | null {
  const email = cardPrimaryEmail(fields);
  return cleanContactName(fields.display_name)
    || [fields.given_name, fields.family_name].filter(Boolean).join(' ').trim()
    || fields.organization?.trim()
    || (email ? contactFallbackName(email) : '')
    || fields.phones[0]?.value.trim()
    || null;
}
