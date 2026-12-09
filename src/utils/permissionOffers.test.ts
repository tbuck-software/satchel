import { describe, expect, it } from 'vitest';
import type { Account } from '@/types/mail';
import { missingOffers, offersToHint } from './permissionOffers';

const google = 'https://www.googleapis.com/auth';
const mail = `${google}/gmail.modify`;

const account = (change: Partial<Account> = {}): Account => ({
  id: 'a', displayName: 'A', email: 'a@gmail.test', provider: 'gmail', kind: 'email', color: '',
  oauthScopes: [mail], ...change,
});
const ids = (offers: ReturnType<typeof offersToHint>) => offers.map((offer) => offer.id);

describe('optional permissions an account lacks', () => {
  it('lists only what is missing, down to the purpose', () => {
    expect(missingOffers('gmail', [mail, `${google}/calendar.readonly`, `${google}/gmail.settings.basic`])).toEqual([
      { id: 'calendar', purposes: ['calendar_write'], editing: true },
      { id: 'contacts', purposes: ['contacts', 'contacts_write'], editing: false },
    ]);
  });

  it('knows Outlook reads contacts with the mail sign-in', () => {
    expect(missingOffers('outlook', ['Mail.ReadWrite', 'Calendars.ReadWrite'])).toEqual([
      { id: 'contacts', purposes: ['contacts_write'], editing: true },
      { id: 'rules', purposes: ['rules'], editing: false },
    ]);
    expect(missingOffers('outlook', [
      'calendars.readwrite', 'https://graph.microsoft.com/Contacts.ReadWrite', 'MailboxSettings.ReadWrite',
    ])).toEqual([]);
  });

  it('never asks a password or feed account', () => {
    for (const provider of ['imap', 'pop3', 'rss']) {
      expect(offersToHint(account({ provider }))).toEqual([]);
    }
  });

  it('leaves an expired sign-in to the reauth notice', () => {
    expect(offersToHint(account({ lastOauthError: 'invalid_grant' }))).toEqual([]);
  });

  it('stays quiet until the granted scopes are known', () => {
    expect(offersToHint(account({ oauthScopes: null }))).toEqual([]);
  });

  it('remembers a dismissal per purpose, so a new one asks again', () => {
    const dismissedPermissions = ['calendar', 'calendar_write', 'contacts', 'contacts_write'];
    expect(ids(offersToHint(account({ dismissedPermissions })))).toEqual(['rules']);
    expect(offersToHint(account({ dismissedPermissions: [...dismissedPermissions, 'rules'] }))).toEqual([]);
  });
});
