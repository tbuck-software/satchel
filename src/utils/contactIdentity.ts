import { isValidEmailAddress } from './recipients';

// Inline attachment names can look like addresses, for example logo@2x.png.
const IMAGE_DOMAIN = /\.(?:png|jpe?g|gif|webp|svg|ico|bmp|tiff?)$/i;

export function isContactEmail(value: string): boolean {
  const email = value.trim();
  if (!isValidEmailAddress(email) || /[\\:]/u.test(email)) return false;
  for (const character of email) {
    if (character.charCodeAt(0) < 32) return false;
  }
  return !IMAGE_DOMAIN.test(email.slice(email.indexOf('@') + 1));
}

/** Decode quoted mail phrases, including legacy names with escaped outer quotes. */
export function cleanContactName(value?: string | null): string {
  let name = value?.trim().replace(/\\+"/g, '"') ?? '';
  if (name.startsWith('"')) {
    name = name.replace(/^"+/, '').replace(/"+(?=\s*(?:\(|$))/, '').trim();
  }
  // A service suffix without the sender's name is not a contact name.
  return /^\((?:(?:via|über) )?Google (?:Docs|Drive|Keep)\)$/i.test(name) ? '' : name;
}

export function contactLabel(name: string | null | undefined, email: string): string {
  const cleaned = cleanContactName(name);
  return cleaned && cleaned.toLowerCase() !== email.toLowerCase() ? cleaned : contactFallbackName(email);
}

export function contactFallbackName(email: string): string {
  // Calendar addresses use an opaque local part; the domain identifies the service.
  const [local = '', domain = ''] = email.split('@');
  return /^[a-f\d]{24,}$/i.test(local) ? domain : local;
}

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
