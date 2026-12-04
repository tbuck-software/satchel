# Mail notification cutoffs

`accounts.last_sync_at` records the start of the last successfully stored
INBOX fetch. Archive, Sent and history fetches do not move it. A failed INBOX
fetch or an ingest waiting for another quarantine attempt leaves it unchanged.
The next run therefore keeps the interval that still needs downloading.

The notification trigger compares each arrival against the previous cutoff.
IMAP uses INTERNALDATE, Gmail uses internalDate, and Graph uses
receivedDateTime. Providers without a receive timestamp fall back to the
message date. The sender's Date remains the date shown in the mailbox. Fetch and session
cutoffs use whole seconds to match INTERNALDATE's precision. The overlap within
one second cannot create another intent for a message already stored.

```mermaid
flowchart TD
    A[Read previous successful INBOX cutoff] --> B[Capture INBOX fetch start time]
    B --> C[Fetch INBOX messages]
    C -->|Fetch fails| D[Keep previous cutoff and report account failure]
    C -->|Fetch succeeds| E[Store messages and notification intents]
    E --> F{Any ingest still needs retry?}
    F -->|Yes| G[Keep cursor and cutoff for the next run]
    F -->|No| H[Persist cursor, then set cutoff to fetch start]
    E --> I[Compare receive time with previous cutoff]
    I --> J{Delivery process}
    J -->|Non-Android foreground| K[Dismiss mail received before app session start]
    J -->|Android foreground| M[Leave older eligible mail to the worker]
    J -->|Android headless worker| L[Deliver without a session-start filter]
```

A new account with no previous cutoff keeps the existing fifteen-minute
bootstrap window. Foreground startup also suppresses arrivals from before the
current app session. On Android, the foreground dispatcher skips earlier
eligible mail rather than dismissing it. Reopening the app neither consumes
pending alerts nor cancels a claim already held by WorkManager. The worker
uses the persisted INBOX cutoff and the current mailbox state, without a
foreground session-start filter.

Quarantine holds the folder's previous cursor whenever an ingest fails, even
if every other message in the batch succeeds. A later run retries the batch.
After three failed ingest attempts, the message is skipped and remains in
`sync_quarantine` for diagnosis. Successfully stored messages are idempotent.
POP3 deletion intents include only successfully stored messages without a
previous quarantine failure, even while the cursor is held for another mail.

An IMAP UIDVALIDITY reset clears the old generation's cursor and quarantine
before storing new messages. Retrying an ingest then keeps the new generation
instead of resetting and removing the same messages on every attempt.

## Removing already shown alerts

Android, iOS and bundled macOS reconcile individually tracked OS alerts
against the local mailbox after sync. Local changes use the same path. A
message that is now read, deleted, moved from Inbox, or in a Done thread
cannot keep its alert. An unread sibling is retained. Android's headless
worker also runs this reconciliation, and adjusts account group summaries
without canceling the remaining children.

Another client only affects alerts after this device learns the provider's
change. This is not a new cross-device push protocol: an offline device,
OS-deferred background work, or a protocol without shared read state (POP3)
cannot guarantee immediate removal. Old iOS alerts without stable IDs, the
generic macOS burst summary, and Windows/Linux fallback alerts are not covered.

On Android and Apple devices, put two unread messages in the same thread, plus
a separate thread. From another client, read just one of the first thread's
messages, then archive or delete the separate thread. Verify after sync that
only the affected notifications vanish and the Android group retains the
unread child. Repeat in both directions. Include Android background refresh
with the activity stopped, a cold app launch, and an offline-to-online
transition with the notifications already shown.
