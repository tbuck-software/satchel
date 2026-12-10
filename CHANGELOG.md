# Changelog

Notes per published stable release. Changes that have not shipped yet are listed under Unreleased. Nightlies are not listed.

## Unreleased

- Drafts: the sidebar shows a POP3 account's drafts, and the Drafts view follows the account chosen there.
- Escape and Back cancel a dialog, menu or sheet that is still loading. A window that fails to load offers a retry and keeps its content.
- Bottom sheets slide up on their first opening and slide down when closed.
- macOS: a new profile no longer asks for another installation's keychain entry. When macOS has to ask for the keychain password, Satchel says why first and offers a retry after a refusal. Local installs are signed with your code signing identity when there is one, so the question does not return after every build.
- Mail you send while the credential key is locked waits and goes out after you unlock, instead of failing. A restore that is still waiting for the key asks at the next start and keeps everything if you cancel. The command-line installers back up the database without copying any key.
- iOS: share text, links, images and files from other apps into a new message.
- Android: Satchel now uses exact alarms for calendar reminders on Android 13 and later. On Android 12, calendar settings say when exact alarms are switched off.
- DeepL translation, mail merge and tags are removed. Data you already saved stays on your device, unused, and old backups still restore. Rules that added a tag keep their other actions.

## 0.1.23 - 2026-12-06

- Thread rows keep their start still while you hover them or the scrollbar appears.
- The Outbox loads its queue labels together with its views.
- Security updates for Wasmtime and the i18n packages.

## 0.1.22 - 2026-12-04

- Drafts: restored IMAP drafts stay unscheduled after you discard one, pending discards are hidden, failed revisions come back, and an untouched reply no longer saves a draft.
- Triage actions settle at the durable local receipt, and settled rows stay out of the swipe layers.
- New sender review advances on the block receipt.

## 0.1.21 - 2026-12-04

- The reading and reply flow is settled: a calmer move between messages and reply bar.

## 0.1.20 - 2026-11-23

- File answered threads as done instead of parking them in Later.
- Pair Android push senders with the desktop and transfer mail accounts between devices; Android wakes mail sync from paired devices and delivers background mail while the UI is idle.
- Icons now come from Lucide.
- Drafts survive quitting, recovery, sync and restore; Reply no longer reopens a draft that was already sent.
- Search indexes are repaired and restores are staged safely; POP3 bounds server responses and skips rejected messages.
- Failed loads can be retried, image previews are accessible, and the thread menu no longer scrolls sideways.
- "Allow domain" works for mail without a DMARC pass; the paperclip shows only for attachments the reader lists.
- Compose shows list markers and pastes without formatting on Cmd/Ctrl+Shift+V.

## 0.1.18 - 2026-11-15

- Unsubscribing by mail shows the recipient, subject and text before anything is sent, and goes to exactly one address. One-click unsubscribe over HTTPS stays one click.
- Only the organizer's own mail can move or cancel a meeting invite you already have.
- Copying from a mail no longer loads images Satchel blocked, and remote images and styles stay blocked in more of the forms mail can carry them.
- Attachments open without asking only for common documents, images, audio, video and zip files; everything else asks first. Attachment names are always plain file names.
- Tighter boundaries between windows: the `.eml`/`.msg` viewer reads only its own file, import and restore read only what was picked in Satchel's dialog, and pages outside the app are no longer opened from a window's navigation.
- On Linux, notification text is shown as text.
- Translate mail with DeepL: Translate in a message's header when the mail is not already in your language, and from its ⋯ sheet, the palette or `L` (language) for any open message; Show original goes back. Links and addresses starting with `http(s)://`, `//`, `www.` or `mailto:` stay on the device as Satchel recognises them, in HTML and plain-text mail (a link broken across lines of a plain-text mail may go in part; host names without those prefixes and e-mail addresses in the text go along as text), encrypted mail is never sent, and translation needs a DeepL API Pro key (DeepL's free API rules out personal data). The translation renders in the same protected frame as the original and is kept on the device, so opening it again sends nothing. Settings → Translation holds the API key (stored encrypted, never shown again), the target language, a Test button with the characters left, which accounts may be sent, what is sent, and a 30-day log of every request.
- See who is free when you schedule: the event editor shows a strip per attendee and for you on the proposed day, with the slot drawn across it, day steps and "Next time everyone is free", which moves the slot (a short list on a phone). Google accounts ask Google Calendar, Outlook accounts Microsoft Graph, CalDAV servers their scheduling outbox where they offer one; people nobody answers for show as unknown. Your own time comes from your calendars, without events marked free; Settings → Calendar → Availability sets your working hours and which calendars make you busy. In the composer, "Insert my availability" puts your free times for a chosen length over the next 3, 5 or 10 working days into the message as a short list, time zone included.
- Send one personalised copy of a message to everyone on a list (composer → More options → Mail merge…, the palette, or Contacts). The list comes from a CSV file (comma or semicolon, UTF-8 or Windows-1252; the header names the fields) or from contacts. `{{FirstName}}` placeholders, with `{{FirstName|there}}` as a fallback, fill subject and message; Review steps through every recipient's copy and lists the rows it skips and why. Each copy goes to one recipient alone through the Outbox, a few seconds apart per account (15 s on Gmail by default), at most 500 per job; the Outbox shows progress with pause, resume, cancel and a retry for failed copies. A job that was sending when Satchel quit comes back paused; finished jobs drop their attachments and are removed after 30 days.
- Run rules and the out-of-office reply on IMAP servers that offer ManageSieve, so they work while Satchel is closed (Settings → Accounts → Server rules). A filter script of your own stays as it is unless you choose to run both or replace it; rules only Satchel can carry out keep running in the app and say so with "Local only".
- Clean up a sender from a mail, its sender menu, the palette or `E`: archive or move to Trash all of their Inbox mail, or all but the latest, with one Undo; or set a rule that from now on archives their mail, moves it to Trash after 1 to 3650 days, or moves it to a folder. Only conversations the sender wrote alone are touched: anything with another participant, your reply, a draft or a pin stays, and the dialog says how many. A cleanup assistant (palette, or an account's sidebar menu) lists the senders who filled the Inbox in the last 90 days with unread share and unsubscribe, one key per action. Rules are listed and removable under Settings → Rules.
- Keep tasks: local lists that need no account, and the task lists of a CalDAV account (Nextcloud, Fastmail, iCloud and other servers that offer VTODO), synced both ways. Turn a mail into a task from its menu, the palette or `T`; the task links back to the mail. The Tasks area (sidebar, the phone's drawer, `g k`) groups tasks by due date, quick-adds with dates like "tomorrow 15:00" or "morgen", and takes the mail keys: `j`/`k` to move, `x` or `d` to tick off, Enter to edit, `n` to add, `#` to delete. Completing a repeating task moves it to its next date, as Apple Reminders does; a rule Satchel cannot step asks before it ends the series on every device. Tasks due today show on the sidebar's Today card, and reminders arrive as notifications (ones more than a day old stay quiet). When the server's version wins over a change made here, or a list turns out read-only, Satchel says so.

## 0.1.16 - 2026-11-02

- On a phone, keep Send, Add and the other docked actions above the on-screen keyboard; the compose button stays behind it.
- Give the phone a calendar that fits: the month title with Import and + in the app bar, a month of dots, and the picked day's events listed below. New and edited events have Cancel and Add in their bar and show times as "Tue, Oct 27 · 11:00".
- Run the phone drawer edge to edge with Mail, Calendar, Contacts and Settings named at its foot, an "All folders" row, and no keyboard-only controls.
- Make the Inbox's search field the phone's app bar; while a search runs, the title gives way and Cancel ends it.
- Give touch screens thumb-sized targets for rows, segmented controls and small buttons, and show hover states only where a pointer can hover.
- Confirm a send with "Mail sent." after the docked composer closes, and give a phone toast's action a row of its own.
- Stack settings choices under their description on a phone and name the section once; drop the mail button from Calendar and Contacts.
- Drag a mail from the list onto the composer to attach the original as an `.eml` file, one per selected conversation.
- File mail from the keyboard: `v` focuses the File… picker, Enter files into the highlighted folder or topic, and the footer says what Enter will do.
- Keep a thread's draft card in step with the composer: it shows the saved text and time after closing, and steps aside while the draft is open. Rows mark drafts with "Draft," and a pencil, and counts leave the draft out.
- Show a multi-selection as what it holds: the reader lists the selected conversations instead of one of them under "Done (n)". Selected rows show a check.
- Place receipts beside the sidebar and, in the split inbox, at the reader instead of over the list; no queue toasts on the Outbox itself; undo reads "Marked as done · Undo"; "Saved as draft" offers Continue editing.
- Say which account rests and until when: "Work resting" in the list header, "Resting" in its row, a clock while it is shown until midnight, and a menu that leads with its state.
- Read your own unformatted replies as text in the app's type, without the mail frame or its view switch.
- Mark list search hits, show the inbox's unread count beside its scope, and keep a selected row's time and pin visible.
- Set quoted history in the composer as reference, drop the second view of a conversation the quote already holds, and mark the focused field.
- Mark timed calendar events with a dot and all-day events with a tinted bar, and straighten the edge of week blocks.
- On a phone, show failed items as a banner with Review issues, and fade the reader's last line above the action bar.
- Show each account in the sidebar with its unread Inbox count and an avatar: its initial on its colour, or a picture you chose; All accounts shows the visible accounts' colours. Change an account's colour from the sidebar's right-click menu or in its settings, and new accounts start in a colour no other account wears.

## 0.1.15 - 2026-10-27

- Merge Snoozed and Waiting into one Later view: snoozed mail by return time, mail waiting for a reply longest wait first.
- File mail into folders and topics from one File… picker (`v`, `t` still works), in place of Move and Add to topic.
- Take tags out of the mail interface; they stay in the backend and in rules.
- Make the mail keys work in every mail list (search page, topics, sender review) and give every view a `g` key.
- Keep your place after Undo: the restored mail and the selection come back in focus.
- Act on several selected mails from one bar with the common actions first.
- Schedule a send from a menu anchored at the Send button, to the minute.
- Pick dates and times to the minute, without a seconds column.
- Open a sender's or contact's mail in the list search instead of a separate page.
- Search the whole Inbox, and every other list, with the list's own filter instead of the first pages of hits.
- Offer newer stable releases to nightly users.
- Trim the startup bundle by loading native APIs and hidden inbox controls on demand.

## 0.1.14 - 2026-10-27

- Patch the plugin cache to use fixed zstd dependencies and document a crypto-bigint audit exception through 2026-12-31 UTC.
- Rework the interface across inbox, reader, composer, search, contacts, settings, calendar and command palette: quieter collections, one reading column with drafts in place, recipients before subject, grouped settings, shared search fields and keycaps.
- Fix English labels showing German text, German weekdays in the week view, the sidebar highlighting the wrong page, and the calendar filter for local and CalDAV calendars.

## 0.1.10 - 2026-10-22

- Switch between the stable and nightly update channels inside the installed app.
- Mail sync is more robust: IMAP fetches are bounded, IDLE reconnects back off and survive a failed run, and send and Sent-folder deadlines scale with the size of the message.
- Faster mail: search ranks on indexes and caps broad matches, thread lists and the smart inbox summary load with less work, and settings sections load on demand.
- PGP decryption works again and cached mail is refreshed; S/MIME mail that cannot be fixed is no longer refetched on every open.
- Composer and drafts: drafts stay consistent, attachment-only messages can be sent, mail addressed through Cc or Bcc alone is accepted, and undoing a discard restores the saved draft.
- Spam gets a receipt and undo, Satchel never blocks your own address or domain, and List-Unsubscribe headers are delivered with the message body.
- The sidebar sync status keeps a stable header button.

## 0.1.8 - 2026-10-19

- Identities, undo and composer state are preserved across more actions.

## 0.1.7 - 2026-10-19

- Plugin contributions that are unfinished or unavailable are skipped instead of shown.

## 0.1.6 - 2026-10-18

- Google consent is simpler, and macOS updates are repaired (quarantine handling).
- Release builds retry transient macOS packaging failures.

## 0.1.4 - 2026-10-18

- A reconnected account is bound to the client it was authorized with, and the Google desktop OAuth client configuration works again.

## 0.1.3 - 2026-10-18

- Bundled plugins are signed before packaging.

## 0.1.2 - 2026-10-18

- Settings has a dedicated About Satchel page.
- Release builds reserve immutable source tags, reuse binaries for notarization retries and require valid notarization tickets in packaged Mac apps.

## 0.1.1 - 2026-10-18

- Update the plugin runtime to Wasmtime 36.0.17 and patch ammonia and quinn-proto security advisories.
- Bound SMTP response lines and complete replies in the vendored lettre fork.
- Apply the macOS sqlx macro linker workaround to local checks and CI.
- Guard additive migration versions and stable installs; verify upgrades from an older database.
- Restore mobile builds on relevant pull requests and nightly Android runtime checks.
- Keep fork pull requests off self-hosted runners and check dependency licenses and sources.
- Run the complete release gate and use the lockfile-installed Tauri CLI.
