import { describe, expect, it } from 'vitest';
import { hasOptionalGrant } from './oauthGrants';

describe('hasOptionalGrant', () => {
  it('matches Google scopes exactly', () => {
    const scopes = ['https://www.googleapis.com/auth/gmail.modify', 'https://www.googleapis.com/auth/calendar.readonly'];
    expect(hasOptionalGrant('gmail', 'calendar', scopes)).toBe(true);
    expect(hasOptionalGrant('gmail', 'contacts', scopes)).toBe(false);
  });

  it('treats Google calendar write access as its own grant', () => {
    const readOnly = ['https://www.googleapis.com/auth/calendar.readonly'];
    expect(hasOptionalGrant('gmail', 'calendar_write', readOnly)).toBe(false);
    expect(hasOptionalGrant('gmail', 'calendar_write', [...readOnly, 'https://www.googleapis.com/auth/calendar.events'])).toBe(true);
    // The events grant alone cannot be mirrored back, so it does not count.
    expect(hasOptionalGrant('gmail', 'calendar_write', ['https://www.googleapis.com/auth/calendar.events'])).toBe(false);
    expect(hasOptionalGrant('gmail', 'calendar_write', null)).toBe(false);
  });

  it('reads the Google calendar with the events grant alone, as the backend does', () => {
    expect(hasOptionalGrant('gmail', 'calendar', ['https://www.googleapis.com/auth/calendar.events'])).toBe(true);
  });

  it('matches Outlook calendar access with or without the Graph prefix', () => {
    expect(hasOptionalGrant('outlook', 'calendar', ['https://graph.microsoft.com/Calendars.ReadWrite'])).toBe(true);
    expect(hasOptionalGrant('outlook', 'calendar', ['calendars.readwrite'])).toBe(true);
    expect(hasOptionalGrant('outlook', 'calendar', ['Calendars.Read', 'Mail.ReadWrite'])).toBe(false);
    expect(hasOptionalGrant('outlook', 'calendar', null)).toBe(false);
    // Outlook contacts are part of the sign-in, not an optional grant.
    expect(hasOptionalGrant('outlook', 'contacts', ['Contacts.Read'])).toBe(false);
  });

  it('knows the server rules grants of both providers', () => {
    expect(hasOptionalGrant('gmail', 'rules', ['https://www.googleapis.com/auth/gmail.settings.basic'])).toBe(true);
    expect(hasOptionalGrant('gmail', 'rules', ['https://www.googleapis.com/auth/gmail.modify'])).toBe(false);
    expect(hasOptionalGrant('outlook', 'rules', ['https://graph.microsoft.com/MailboxSettings.ReadWrite'])).toBe(true);
    expect(hasOptionalGrant('outlook', 'rules', ['https://graph.microsoft.com/Calendars.ReadWrite'])).toBe(false);
    expect(hasOptionalGrant('outlook', 'rules', null)).toBe(false);
  });
});
