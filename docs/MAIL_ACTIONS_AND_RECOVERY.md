# Mail actions and recovery

Commands and notification callbacks call `satchel_core::mail_actions`. The module
selects message copies, records provider intent and updates the local projection
in one SQLite write transaction. Archive excludes Sent, Drafts, Trash and existing
Archive copies from both the queued work and the local change. Explicit folder
moves validate the destination account within that transaction.

`messages.folder_id` and `remote_id` describe the confirmed provider identity.
`pending_folder_id` is a presentation override while a move is queued. Mailbox
lists use the pending destination; provider operations continue to resolve the
confirmed source. Follow-up flags and moves are rejected until reconciliation
finishes. Renaming or deleting a folder cannot invalidate a queued move; these
checks and folder mutations share a write transaction. Deactivating an account
clears pending destinations together with its discarded queue. IMAP moves use the existing workflow executor's UIDVALIDITY snapshots,
completion markers and exact destination reconciliation. Providers with stable
message IDs clear the pending destination after applying the confirmed move.

The Core queue worker runs at most one action per account and bounds concurrency
across accounts. Its Tauri adapter tries an account's sync permit without waiting.
A busy account therefore does not occupy a worker slot. Pending mutations keep
insertion order across retries; due sends receive priority. Retry classification
and terminal delivery bookkeeping live in Core and are exercised by the real
worker tests, with a fake provider executor.

The frontend persistence layer serializes optimistic flag/category changes and
restores their previous fields when native persistence fails. Browser fixture
mode keeps its explicit local fallback. UI actions turn failures into an error
toast and return a success indicator; bulk success feedback depends on that
result.

## Restore files

Restore preparation creates a consistent SQLite snapshot, checks integrity and
rewraps encrypted account configs, PGP keys/passphrases, S/MIME private keys and
OAuth verifiers under the destination's active key. It does not replace the OS
keychain key of the destination profile. Backup export includes the active key even
when the installation has no fallback key file. For a portable backup, export
the key wrapped with a passphrase in `pgp-master-key-v1`.

The [automatic pre-install snapshot](RELEASE.md#installer-backups) contains
only the database and a `sealed-with-profile-key` marker. The installer never
accesses the Keychain. Use this snapshot to roll back an update on the same
Mac with the original profile and its working key. It cannot recover a lost
key or transfer credentials to a new profile.

Restore drops no protected row except OAuth sessions past their expiry. If any
other secret cannot be re-sealed, nothing is staged.

The one exception to keeping the destination key is a profile whose key is lost.
After the user confirms, one of the backup's keys must by itself open every
secret in it. It waits in the keychain as
`<profile account>:restore-pending-<id>`, never in a file. At startup it replaces
the profile key only after the recovery copy and the applying manifest are on
disk, and only if the key still reads as lost under the key lock; an unreadable
keychain defers the restore. If the swap then fails or the process dies, recovery
puts the old key back together with the old database. Whatever the install or a
credentials reset overwrites is first copied to `<account>:previous-<fingerprint>`
and left there. After the swap the staged entry is kept, with a note in
`satchel.restore-key-check.json`, until a later process finds the profile entry
opening the database; a write the key store lost is repeated from it.

A prepared restore consists of `satchel.db.restore-pending-<id>` and
`satchel.restore-ready.json`, published last. The manifest names the database
file and the staged key of the same id, and records the database hash and, when
protected fields exist, the destination key fingerprint. A file the manifest does
not name is never activated.

Before opening the pool, activation checks both fingerprints and preserves the
previous database and its WAL/SHM in a `satchel.db.replaced-*` directory. These
files are a startup rollback image; normal user backups still use `VACUUM INTO`.
An applying journal is synced before sidecars are removed and the database is
atomically replaced. Recovery uses the consumption of the staging file as well
as its hash to distinguish an interrupted swap from a completed one. Before the
swap the live database file is still the old one: recovery only moves the WAL and
journal back and removes the recovery copy, so it needs no free space. After the
swap it completes cleanup.

An invalid prepared restore leaves the existing profile available for cancellation
or restaging. So does a recovery that cannot finish before the swap: the app
starts, shows the pending restore, and Cancel retries only the key rollback. The
pool stays closed while the swapped-in database has not had its copied work held,
or while a WAL or journal still waits in the recovery copy.

## Pending work in a copied profile

Backup restore and Stable-to-Daily import hold queued server work before any
worker opens the copy. A request marked in flight may already have reached its
server. Check the current server state before repeating an operation.

| Copied work | Disposition and recovery |
| --- | --- |
| Outgoing mail, automatic forwards and Sent-folder copies | The existing Outbox and individual review controls retain their payloads. Check the provider's Sent folder when delivery is uncertain. Reopen unsent mail as a draft or explicitly retry an eligible item. |
| Mail and folder mutations, draft uploads, contact writes and server-rule queue entries | Their payloads, original states and errors are retained in the private SQLite table `restored_sync_actions`. They are outside the live queue and its retry commands. Refresh the affected account and repeat only a change you still want using the current item or folder. Saving a contact again creates a fresh edit. |
| IMAP snoozes | The copied timer can still wake the conversation locally. Only the original profile can automatically clear its server keyword. Set a new snooze in the copy to take over the timer. |
| Unconfirmed IMAP folder renames from older versions | Sync the account to verify the destination again before deleting the folder. |
| Pending mail moves and reversals | The copied destination and Undo guards are released. Mail displays in its last confirmed local folder until the next sync reconciles it. |
| Pending permanent deletions in Outlook | The next sync reads the affected folders again. Messages still on the server can reappear even when they have not changed since the backup. |
| Recurring sender cleanup | Copied rules keep their settings and run history and stay paused. Under **Settings → Rules → Sender cleanup**, open **Review rule**, check the matching conversations and destination, then choose **Save and resume** to run the rule with the current Inbox. New rules run as usual. |
| Pending or interrupted webhook deliveries | Settings shows them in delivery history as held. Check the receiver for an earlier attempt. Send a new test to check the configuration. Held history follows the 30-day retention for failed deliveries. |
| Unfinished calendar series splits | The journal stays in Calendar's attention list. Check the original series and any continuation on the server. Unlock the series from the notice before making a fresh edit based on what you find. |
| Unsynced remote tasks | The archive records the pending operation and remote identifiers. Pending creates and edited versions are kept in the default local task list. Pending deletes are released and the next pull refreshes the remote mirror. Compare both copies before reapplying a change. |
| Server rules | ManageSieve read-back continues. Automatic server-rule changes stay on hold until you choose **Push now** for ManageSieve or **Sync now**, **Turn on** or **Turn off** for Gmail and Outlook. Review the current rules first. |

Account deletion clears that account's archived queue entries. The source copy
stays intact. A restart of the same live profile can still recover ordinary
interrupted work, and fresh changes made after import use the normal queues.
