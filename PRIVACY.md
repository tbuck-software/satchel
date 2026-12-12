# Satchel privacy and data handling

Updated: 11 December 2026

Satchel is an open-source mail client maintained by tbuck-software. This notice
describes the app distributed from [the Satchel repository](https://github.com/tbuck-software/satchel).
Modified builds and third-party plugins can behave differently.

## Your accounts and Google data

When you connect Google, Satchel requests Gmail access to identify the account,
synchronize and display messages, manage labels and message state, and send
messages you compose. The initial Google sign-in requests only mail access.
Additional permissions depend on the features you choose.

- Connecting Google Contacts lets Satchel read contacts and their photos.
  Editing contacts requires separate permission to create, change and delete
  contacts. Existing grants for Google’s Other Contacts remain supported.
  New connections do not request this permission.
- Connecting Google Calendar grants read access. Editing events requires
  additional permission to create, change and delete events.
- Setting up server rules or automatic replies requires Gmail settings access.
  It allows Satchel to manage filters and update your vacation response.

Outlook sign-in includes read access to contacts. Editing contacts requires
write access. Connecting an Outlook calendar requests read and write access.
Server rules and automatic replies use Outlook mailbox settings access.
Reconnecting an account also requests its previously granted optional
permissions to keep those features working.

Authorization happens in your browser. Satchel receives OAuth tokens rather than
your Google password. You can refuse consent or revoke access through
[your Google account](https://myaccount.google.com/connections).

## Storage and retention

Mail, attachments, contacts, calendar data, settings and search indexes are
stored locally in the app profile. Account credentials and OAuth tokens are
encrypted with a key held in the operating system's credential store, subject
to the documented legacy desktop fallback. Message content in the SQLite
database is not encrypted by Satchel. Protect your device and backups accordingly.

Local data remains until you remove it through the app or delete its profile.
Revoking provider access stops authorized access; it does not erase previously
synchronized local copies. Backups and exported files remain until you delete
them. Logs and crash reports are kept locally; diagnostic export is initiated
by you. Review exported reports before sharing them.

## Network requests and sharing

Satchel connects directly to the accounts and services you configure. Sending a
message transfers it to your mail provider and recipients. Mail synchronization
also sends the changes you request to your provider.

Remote mail content, external links, feeds, integrations and plugins can contact
their respective services when enabled or used. Plugin permissions and the
service's own privacy practices apply. Update checks and downloads contact
GitHub, whose servers receive normal request metadata such as your IP address.

Feeds are fetched by Satchel itself, directly from the address you subscribed
to; that server sees your IP address and the feed address. Feed notifications
are off until you switch them on per feed. A feed on your local network or this
device is read only after you allow it for that feed; the permission covers that
one server and port (scheme, host name and port), and importing settings never
brings or keeps it. A public feed needs no permission, over unencrypted http
too. It can never redirect Satchel into your network, and cloud metadata and
link-local addresses are refused in every case.

Webhooks are outbound only and sent only to addresses you add. A request is a
JSON POST carrying event metadata: for a new message the event name, account,
thread, sender name and address and subject, and a short text preview (about
200 characters, for feed articles too) only if you switch it on for that
webhook. Webhooks that existed before this setting keep their previous
behaviour and keep sending the preview until you switch it off; new webhooks
start without it. For thread changes the request carries the ids of the
threads and their new workflow state (for example done, or snoozed until a
time), and only the threads your account, folder and sender filters allow. Message
bodies, attachments, recipients and credentials are never sent. A sender filter
matches an exact address or an exact domain; for a thread change, one message of
the thread has to match it (and sit in a listed folder, if folders are set). A
filter that cannot be read sends nothing. Changing a webhook's address, secret, preview setting or filter
discards deliveries still waiting for it. With a secret, requests carry an
HMAC-SHA256 signature; the secret stays in the local database, is never shown
again after it is created and is redacted by default in the portable settings
export. Importing a webhook leaves it switched off, and discards deliveries still
waiting for the one it replaces. Redirects are not followed.

Pairing a push device on Android registers Satchel with Firebase Cloud Messaging.
Google receives the installation identifier, network metadata, delivery time and
an authenticated wake signal. The phone fetches the messages from the mail
provider. Each paired computer uses its own local Satchel profile or the IMAP
accounts configured on that computer. When you choose the shared push service,
Satchel advertises a temporary pairing ID on your local network for up to five
minutes. The relay at Cloudflare stores the pairing ID, phone model, FCM delivery
address, verification key, hashed device credentials and last delivery time.
The relay receives connection metadata such as IP addresses. Wake requests
contain no mailbox address, subject, sender, message body or mail login.
Removing a shared pairing deletes its record at the relay once the request reaches it.
Removing a device in Satchel revokes its
wake signals. The computer owner can stop its watcher and remove its credentials.

The distributed app does not upload your mailbox to a tbuck-software server.
tbuck-software does not sell Google user data, use it for advertising, or use it
to train general-purpose machine learning models.

Satchel's use and transfer of information received from Google APIs adheres to
the [Google API Services User Data Policy](https://developers.google.com/terms/api-services-user-data-policy),
including its Limited Use requirements.

## Questions

Use the [repository's issue tracker](https://github.com/tbuck-software/satchel/issues)
for general questions. Do not include messages, account tokens or private logs
in public issues. Report security issues through the private reporting route in
[SECURITY.md](SECURITY.md).
