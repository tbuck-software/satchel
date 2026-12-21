# Release & Distribution Guide

This document covers everything required to ship Satchel to end users on macOS
(primary target) and what to do on first-launch when you don't have an Apple
Developer account yet.

## TL;DR

```sh
# Dev channel (hot reload, isolated app data)
pnpm run tauri:dev

# Daily-driver channel (release build, isolated from dev and stable)
pnpm run install:daily:mac

# Stable local install
pnpm run install:mac

# Production build with signing + notarization (recommended for distribution)
APPLE_ID="you@example.com" \
APPLE_PASSWORD="app-specific-password" \
APPLE_TEAM_ID="YOURTEAMID" \
APPLE_SIGNING_IDENTITY="Developer ID Application: Your Name (YOURTEAMID)" \
pnpm run release:mac
```

The bundle ends up in `target/release/bundle/macos/Satchel.app` and as
a `.dmg` in `target/release/bundle/dmg/`.

## Channels

Use separate channels so development cannot silently mutate the data used by
your daily mail client.

| Channel | Command | App | Identifier / AppData |
|---|---|---|---|
| Dev | `pnpm run tauri:dev` | `Satchel Dev` | `de.tbuck.satchel.dev` |
| Daily | `pnpm run install:daily:mac` | `/Applications/Satchel Daily.app` | `de.tbuck.satchel.daily` |
| Stable | `pnpm run install:mac` / `pnpm run release:mac` | `/Applications/Satchel.app` | `de.tbuck.satchel` |

The daily channel is the intended dogfood build: it is compiled as a release
binary, installed into `/Applications`, and has its own AppData directory. The
installer copies the local `.env` into that channel's AppData directory, but
release binaries ignore that runtime file. Public OAuth client IDs and redirect
URIs are compiled from the build environment or the build-time `.env`. Google's
Desktop app registration also requires its installed-app `client_secret`, carried
as `SATCHEL_GMAIL_DESKTOP_CLIENT_SECRET`. This is public client metadata, as
[Google documents](https://developers.google.com/identity/protocols/oauth2/#installed).
Confidential Web application client secrets must never be shipped. Generic
`SATCHEL_*_CLIENT_SECRET` inputs remain development-only.

### Installer backups

Before replacing the app, the installers take a `.backup` snapshot with
`sqlite3`, check it as Restore would (`integrity_check` and the search index) and
publish it in one rename as `backups/pre-install-<time>-<suffix>`, keeping the
newest three. They never read, write or delete a keychain entry. A damaged index
stops the install before anything is published or pruned: the installer asks
Satchel to repair it, so open the app for a minute and rerun.

The folder holds no key, only `sealed-with-profile-key`. That is enough for its
one purpose, going back after an update: it is restored on the same Mac into the
same profile, and an update does not touch that profile's keychain entry, so
Restore opens the stored sign-ins with the key the profile already has. A copy of
the key would add nothing there and was a second thing to protect. Restore
checks every sealed row against that key and stages nothing if one does not open
it; the installer cannot check this without reading the key. If the profile's
key is lost, or on another Mac or profile, Restore refuses such a snapshot; the
database file still holds the mail.

Backups made by older installers also keep a key in a keychain entry named in
`master-key.keychain`. The installers leave those folders alone; pruning a backup
folder under Backup & Export removes the entry with it.

For a portable backup, use Settings → Backup & Export: the database and its
master key must travel together, with the key wrapped in a user passphrase.
`VACUUM INTO` or `sqlite3 .backup` can produce a database snapshot, but that
file alone cannot recover encrypted credentials. Never copy the database and its
WAL/SHM files separately.

Stable installs require a clean `main` checkout. Use the daily channel for
feature branches. `node scripts/install-mac.mjs --channel stable
--allow-unstable-stable-install` explicitly overrides that guard and can expose
the stable database to experimental migrations.

A successful clean stable install records a local annotated `v<version>` tag.
Reinstalling that commit is allowed; another commit needs a version bump rather
than moving the tag. Override installs are unversioned. Before a release, keep the versions in `package.json`, `src-tauri/Cargo.toml`,
and `src-tauri/tauri.conf.json` aligned, then regenerate the lockfiles. Push the
release tag explicitly after reviewing the installed build.

`make import-daily-data` snapshots the existing Daily database first, then
replaces it with a snapshot of Stable's. It copies no key: Stable's stored
sign-ins cannot be opened by Daily, which offers to reset them so you can sign in
again. To bring them along, use Settings → Backup & Export in Satchel (with a
passphrase) and Restore in Satchel Daily instead. After a reset in Daily, the
snapshot taken before the import no longer restores its own sign-ins.
Use the import with the current Daily build, which honors the copied
server-rule holds. The Stable copy's outstanding provider requests are held
before Daily starts. Check the disposition of each kind of work in the
[recovery guide](MAIL_ACTIONS_AND_RECOVERY.md#pending-work-in-a-copied-profile).

## Keychain prompts

Satchel keeps one key per profile in the keychain. It encrypts the stored mail
passwords, sign-ins and private keys. macOS lets the app that created an entry
read it without asking, and recognises that app by its code signature.

| Build | Signature | macOS asks |
|---|---|---|
| Public release | Developer ID, notarized | Not on install or update: bundle identifier and Team ID stay the same |
| Local install with a stable identity | Apple Development or Developer ID | Once, for an entry an earlier ad-hoc build created |
| Ad-hoc (local install without an identity, private release build) | Changes with every build | After every install or update |

A new profile creates its own entry and reads no other installation's. The
shared entry `pgp-master-key-v1`, written by old single-profile versions, is
read only when the profile's database holds secrets that its own key does not
open. Moving between builds signed by different identities asks once.

Every keychain call is silent first, and all of them take turns. If macOS would
have to ask, a banner says why; **Continue** lets the request that asked (that
entry, to read, write or delete it) ask once. A refusal leaves the sign-ins
locked and is not repeated until **Try again**. If the system's question cannot
be switched off, the entry is not touched. A staged restore is applied before
any window exists, so it explains in a native dialog; **Cancel** keeps the staged
backup and its key.

### Acceptance test for the keychain questions

Unit tests cannot show what macOS draws. Run this by hand before a release that
changes `utils::keychain_gate` or how the key is loaded. Use an isolated Mac or
VM with a throwaway user account, never a machine that holds real Satchel data.

1. Make a disposable keychain the only one in use:
   `security create-keychain -p fixture fixture.keychain`,
   `security default-keychain -s fixture.keychain`,
   `security list-keychains -d user -s fixture.keychain`.
2. Build two fixtures from the same commit and sign them differently (for
   example two Apple Development identities, or one identity and ad-hoc).
3. **Silent read.** Install fixture A, add a test account, quit, start again. No
   macOS question and no banner.
4. Queue a message with a delayed send, quit, and replace A with fixture B.
   Start B. No macOS question, also with **Start minimized**; the banner explains;
   the message stays queued and is not marked failed.
5. **Continue**, then **Deny**. Exactly one question. The banner reports the
   refusal, and nothing asks again for ten minutes of syncing.
6. **Try again**, then **Allow**. One question; the sign-ins load and the queued
   message goes out once.
7. **Concurrent access.** Start B afresh, click **Continue**, and while the
   question is open start a sync and a backup. No second question appears before
   the first is answered, and none without an explanation.
8. **Staged restore.** In fixture A stage a restore from a backup, quit, and
   start fixture B. A Satchel dialog explains before any macOS question;
   **Cancel** starts with the old data and keeps the restore pending, and the
   next start asks again. With **Start minimized** and a login start, nothing is
   asked until the window is opened.
9. Delete the account's keychain: `security delete-keychain fixture.keychain`.

### Signing local installs

`scripts/install-mac.mjs` (`install:mac`, `install:daily:mac`) signs with the
first valid "Developer ID Application" identity, else the first "Apple
Development" one, with the hardened runtime and `src-tauri/Entitlements.plist`.
Without either it signs ad-hoc and says so. Set `SATCHEL_CODESIGN_IDENTITY` to
a name or hash from `security find-identity -v -p codesigning` to pick another,
or to `-` for ad-hoc.

To get an identity without a paid membership: Xcode → Settings → Accounts → add
your Apple ID → Manage Certificates → **+** → *Apple Development*. The first
signing may ask for access to its private key; choose **Always Allow**. Apple
Development certificates expire after a year, and a new one asks once more.

The active desktop key lives under service `satchel`, account
`pgp-master-key-v1:<sha256 of the profile directory's native path bytes>`.
macOS hashes UTF-8 bytes without normalizing the path. Stable, Daily and Dev
therefore have separate entries. Satchel migrates the legacy plaintext
`pgp-master-key-v1` file and deletes it only after an identical Keychain
read-back. `db::MASTER_KEY_FILES` names portable backup files and legacy fallback
locations.

Dev is intentionally separate. Use it for hot reload and unsafe iteration; do
not rely on it to represent the exact release runtime.

## First-Launch on macOS without Notarization

If you skip Apple Developer signing, macOS Gatekeeper will block the app on
first launch with `"Satchel" cannot be opened because the developer cannot be
verified`.

There are three ways to bypass:

1. Right-click the .app → "Open" → confirm in the dialog (only required once).
2. From terminal: `xattr -dr com.apple.quarantine /Applications/Satchel.app`
3. System Settings → Privacy & Security → "Open anyway" after the first failed
   launch.

For a public release this is unacceptable — get an Apple Developer Program
membership ($99/year), generate a Developer ID Application certificate, and use
the signed-build invocation above.

## Signing & Notarization (one-time setup)

The macOS bundle enables Hardened Runtime and uses `src-tauri/Entitlements.plist`.
The release build has no plugin runtime and needs no exceptions, so the plist
is empty and the workflow checks the signed app carries no JIT entitlement.
Wasmtime 48 maps compiled plugin code with `mprotect`, so a build with
`--features plugins` needs `com.apple.security.cs.allow-unsigned-executable-memory`
(`src-tauri/Entitlements.plugins.plist`; `allow-jit` alone does not cover that
allocation path). CI signs the WASM integration test with that plist and runs
a real plugin under Hardened Runtime.
See the [Wasmtime platform discussion](https://github.com/bytecodealliance/wasmtime/issues/11989).

The macOS build validates the stapled notarization ticket after packaging. If
Tauri reports success without attaching a valid ticket, the workflow repeats
the bundle command up to three times, reusing the compiled binary. Retries use
`tauri bundle`, so they do not rebuild the frontend or recompile Rust.
During packaging, a scoped `xcrun` wrapper retries stapling up to three times
before Tauri creates the containers. All other `xcrun` commands go directly to
the original tool. This compensates for the pinned CLI ignoring stapling failures.
This also recreates the DMG and updater archive from the stapled app. Missing
signing timestamps and `hdiutil` resource-busy errors receive up to three
packaging attempts as well. Compiler errors and other packaging errors stop
immediately. A missing ticket after the third bundle attempt blocks publication.
CI also extracts the updater archive and mounts the DMG read-only to verify
the shipped app copies' signatures and tickets. Each final ticket check permits
three validation attempts to tolerate lost connections to Apple's service;
publication still requires successful validation.

1. Join the Apple Developer Program.
2. In Xcode: Settings → Accounts → add your Apple ID → Manage Certificates →
   create a *Developer ID Application* certificate.
3. Generate an [app-specific password](https://appleid.apple.com/account/manage)
   for `notarytool`.
4. Look up your Team ID in the [Membership portal](https://developer.apple.com/account).
5. Export the four env vars shown in the TL;DR above.
6. Run `pnpm run release:check` before the first build; it fails fast if any
   signing/notarization variable is missing, versions are inconsistent, the
   stable identifier changed, the git worktree is dirty, or any release gate fails. The gate includes i18n,
   types, frontend tests, Rust formatting and strict Clippy, both Rust crates'
   tests with built plugin components, the production build and bundle budgets,
   Chromium/WebKit smoke tests, and production CSP tests. Every Tauri command
   uses the CLI installed from `pnpm-lock.yaml`.
7. Run `pnpm run release:mac`. The Tauri build invocation
   automatically signs and submits to `notarytool`; logs land in
   `target/release/bundle/macos/notarization.log`.

## iOS signing and the Share Extension

iOS has no release workflow; `.github/workflows/ios.yml` only builds for the
simulator, which needs no provisioning. The Xcode project is regenerated, so
after every `pnpm tauri ios init` run `node scripts/apply-ios-integration.mjs`:
it adds the Share Extension target, embeds it in the app and puts both into the
App Group the shared content travels through.

For a device or App Store build, register under one Apple Developer team:

| Kind | Identifier | Capability |
|---|---|---|
| App ID (app) | `de.tbuck.satchel` | App Groups |
| App ID (extension) | `de.tbuck.satchel.share` | App Groups |
| App Group | `group.de.tbuck.satchel` | assigned to both App IDs |

Set `APPLE_DEVELOPMENT_TEAM` (or `bundle.iOS.developmentTeam`) before running the
integration script: Tauri signs only the app target, the script gives the
extension the same team. Automatic signing then creates both provisioning
profiles. With manual signing, each App ID needs its own profile, and the export
options must list both under `provisioningProfiles`. A profile without the App
Group builds but leaves Satchel unable to see anything shared with it.

iOS gives a share extension no supported way to open its app, so Satchel does
not try: the extension confirms that the content is saved and asks the user to
open Satchel, which picks it up on launch, resume or focus.

## Scheduled desktop releases

The `Desktop releases` workflow builds `main` of `tbuck-software/satchel`:

- Nightly at 03:14 UTC every day. An unchanged main is skipped.
- Stable at 06:14 UTC every Monday. An unchanged main is skipped.
- `pnpm run release:nightly` or `pnpm run release:stable` dispatches the same
  workflow manually. It requires a GitHub CLI login with workflow access.

The workflow runs the complete check suite alongside packaging macOS
arm64/x64, Linux x64 AppImage, and Windows x64 NSIS. It uploads a release only
after the check suite and all four desktop targets succeed. A failed check or an
incomplete build publishes no update.

Each channel has its own queue. A nightly started by hand cancels a nightly
that is still building, so the newest main is what ships. The scheduled
nightly queues instead and skips if main is already released. Stable runs are
never cancelled.

Releases carry no plugin runtime (the `plugins` Cargo feature is off, ADR 0025)
and bundle no plugins (ADR 0030). The crates under `plugins/` are examples for
plugins v2; CI builds them and keeps the runtime tested with `--features plugins`.

What the runtime would cost, measured on 2026-12-08 on Linux x86_64 with
rustc 1.97.1 and `tauri build --no-bundle` (the `satchel` binary alone):

| Build | As built | After `strip` |
|---|---|---|
| Default | 106.9 MiB (112,080,912 bytes) | 80.1 MiB (83,960,776 bytes) |
| `--features plugins` | 137.3 MiB (144,007,312 bytes) | 101.1 MiB (105,977,560 bytes) |
| Difference | 30.4 MiB | 21.0 MiB |

The next version is the next patch after the higher of the checked-in base
version and the latest stable release. Nightlies use that version with
`-nightly.<workflow run number>`. Source version files remain the development
base; build jobs update them and the app's Cargo lock entry in their disposable
checkout. Stable tags are immutable. The rolling `nightly` prerelease contains
only a channel manifest pointing to immutable versioned, signed assets.

Preparation reserves the source tag before the long build. Publication checks
that tag against the verified source and uses the existing tag without asking
GitHub to tag an older workflow commit. A failed build can leave a tag without
a release; the next stable build of another commit takes the next free patch
version. Reserved tags are never moved. Only a complete verified release can
change an update feed.

## Install a released build

On macOS:

```sh
pnpm run install:nightly   # Satchel.app, follows the nightly update channel
pnpm run install:stable    # Satchel.app, stable profile
# Also available as make nightly / make stable.
```

No checkout or GitHub login is needed for the public standalone installer,
only Node 22 or later:

```sh
curl -fLsS https://github.com/tbuck-software/satchel/releases/latest/download/install-satchel.mjs | node --input-type=module - --channel stable --open
```

Stable and nightly releases both install `Satchel.app` and use the regular
`de.tbuck.satchel` profile. In Settings → About Satchel, turn on **Nightly
updates** to receive daily builds and stable releases, whichever is newer, in the
same app with the same accounts and data. The app checks both feeds, so a newer
stable release is offered even before the next nightly build. Installing a stable
release keeps the saved nightly preference. About Satchel shows the installed
version separately from the channel it follows.
Turn it off to follow stable releases again; an older stable version is
never installed over a newer nightly. Stable resumes when its version catches up.

For a first nightly installation, download the installer from the latest versioned
nightly prerelease on the [releases page](https://github.com/tbuck-software/satchel/releases)
and run it with `--channel nightly --open`. From a checkout, use
`pnpm run install:nightly`. An explicit installer channel also updates the stored
channel choice in an existing regular profile.

The GitHub CLI command remains available for authenticated downloads:

```sh
gh release download --repo tbuck-software/satchel --pattern install-satchel.mjs --output - | node --input-type=module - --channel stable --open
```

The bootstrapper is bundled from the same source and carries its MIT license and updater public
key. It has no npm dependency or access token of its own.

The installer downloads a prebuilt app, verifies its Tauri/minisign signature
against the public key in the checkout, checks the bundle identifier and code
signature, asks the running app to quit, takes a verified database backup (see
"Installer backups"), and replaces the app atomically. An unsuccessful draft save prevents
quit and stops installation. The app's signing identity is preserved.

While the repository is private, `gh auth login` supplies access to release
downloads. No token is embedded in an app or committed to Git. Once the
repository is public, the same installer and update URLs work anonymously.
Linux and Windows installers are available on the releases page.

## In-app updates

Packaged desktop releases check their selected channel eight seconds after startup
and every six hours. Settings also offers a manual check and shows download
progress. Updates download in the background. Once ready, a persistent toast offers
**Restart now** and can be dismissed to keep working. A downloaded update installs
on the next regular quit even if the toast was dismissed. The update notification
does not consume sidebar layout space.

The backend verifies the updater signature, then asks every composer window to save
before either an update restart or installation on quit. A failed save or an
unresponsive window cancels installation and leaves the app open. Source builds and
mobile apps do not use this updater. Mobile apps are distributed through their app stores.

On macOS, the verified replacement bundle has its quarantine attribute removed
before restart. Quarantine remains enabled for mail attachments. If an older
release already runs in App Translocation, reinstall with the standalone
installer from your Mac's Terminal once. The installer recognizes the
translocated process and closes it before replacing the app and reopening it
from Applications.

Nightly is a release channel of the regular app. Both channels use the same bundle
identity, installation path, profile and credential keychain entries. The selected
channel lives in `app_settings` under `updates.channel`. Only the backend chooses
the fixed feed URLs; nightly checks both feeds and stable checks only the stable
feed. Each candidate must match its source feed's channel and app identity.
The updater uses semantic version ordering, with a stable release newer than a
nightly of the same base version. If one feed is unavailable, a nightly check
can still offer an update from the other. Switching clears any pending package
from the previous channel.

The regular app's nightly feed is `nightly/satchel.json`. The former released
Satchel Daily app's `nightly/latest.json` is left untouched, so those installations
cannot silently receive a bundle with another identity or lose access to their
separate profiles. Local `make daily` builds remain isolated as Satchel Daily;
`make daily` and `make install` do not subscribe to a release feed.

Before public release, in-app checks cannot read the private GitHub feed. Use
one of the authenticated installation commands above. After the repository is
made public, already installed release builds can offer updates without a new
build, account, or token.

## Signing and release secrets

`TAURI_SIGNING_PRIVATE_KEY` is required for every release. Its matching public
key is committed in `tauri.conf.json`. Keep a separate owner-only backup of the
private key outside the repository; changing it breaks updates for installed
clients. An optional key password uses `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.

Private macOS builds may be ad-hoc signed; the authenticated installer verifies
the independent updater signature before removing quarantine. Public macOS
releases fail closed unless Developer ID signing and notarization are configured:

- `APPLE_CERTIFICATE`, a base64 PKCS#12 distribution certificate with private key.
- `APPLE_CERTIFICATE_PASSWORD` and `APPLE_SIGNING_IDENTITY`.
- For notarization, either the App Store Connect API secrets
  `APPLE_API_KEY_P8`, `APPLE_API_KEY_ID`, and `APPLE_API_ISSUER`, or
  `APPLE_ID`, `APPLE_PASSWORD` as an app-specific password, and `APPLE_TEAM_ID`.

App Store Connect API credentials take precedence when configured. The API key
uses the Developer role and is written only to an owner-only file in the Mac
runner's temporary directory. The signing identity and key stay outside the
source checkout. Neither your Apple account password nor an interactive login
is needed by a release runner.

Updater signatures are separate from OS publisher signing. Windows NSIS
installers currently have no Authenticode signature. SmartScreen can warn about
an unknown publisher, and Windows policies can block unsigned apps. See
[Microsoft's signing guidance](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation)
before adding a Windows code-signing service or certificate.

Download the Google OAuth **Desktop app** client JSON and store it in the
repository secret `SATCHEL_GMAIL_DESKTOP_CLIENT_CONFIG`. The workflow validates
the `installed` client type and Google token endpoint before exporting the client
ID and public desktop credential to the Rust build. Web client JSON fails closed.
Desktop Google authorization uses an ephemeral loopback port and PKCE S256.
Initial Gmail sign-in requests only `gmail.modify`, with account identity read
from Gmail's `users.getProfile`. Contacts and Calendar connect separately in
settings. Native Google clients do not support incremental authorization, so
feature connections explicitly repeat mail access and the same client's
previous optional grants. Granted scopes and the durable flow request are
checked before replacing account credentials.
Use repository variables for the public Outlook client ID and optional redirect
URI listed in `.env.example`. Outlook client secrets are never release inputs.
Google app branding and scope verification are separate provider-side steps;
publishing the GitHub repository does not complete them.

The signed Android workflow requires the repository variables
`SATCHEL_ANDROID_GMAIL_CLIENT_ID` and `SATCHEL_ANDROID_OUTLOOK_CLIENT_ID`.
It falls back to `SATCHEL_GMAIL_CLIENT_ID` and `SATCHEL_OUTLOOK_CLIENT_ID`
when the same public registrations cover both builds. The default callback is
`de.tbuck.satchel://oauth/callback`. For a registered fixed-port loopback
callback, use `SATCHEL_ANDROID_GMAIL_REDIRECT_URI` or
`SATCHEL_ANDROID_OUTLOOK_REDIRECT_URI`. A Google Desktop registration can
provide its public installed-app credential in
`SATCHEL_ANDROID_GMAIL_DESKTOP_CLIENT_SECRET`.

### Exact alarms (Android)

The manifest declares `USE_EXACT_ALARM` (Android 13+, granted at install) and
`SCHEDULE_EXACT_ALARM` up to API 32. Google Play restricts `USE_EXACT_ALARM` and
asks for a declaration in the Play Console. Use this text:

> Satchel includes a calendar that shows notifications for upcoming events.
> People set a reminder time on an event (for example 10 minutes before it
> starts), and Satchel must post that notification at exactly the chosen time,
> also while the device is idle. Exact alarms are used only for these calendar
> event reminders. An inexact alarm can arrive several minutes late, after the
> appointment it announces.

A new use of exact alarms for anything else would need this declaration revisited.

Generated dependency notices, font notices, and the project license are
included as app resources. Each release includes its
updater manifest, signatures, standalone installers, and SHA-256 checksums.

## Changelog

The GitHub release notes are generated. `scripts/publish-release.mjs` lists the
Conventional Commits since the previous published release of the same channel,
grouped by type; `chore`, `ci` and `test` commits are left out unless they are
marked as breaking. `node scripts/release-notes.mjs <previous-ref> [<ref>]`
prints the same list locally.

`CHANGELOG.md` is the hand-written, user-facing text: one section per published
stable release, newest first, and an `Unreleased` section on top. Add changes to
`Unreleased` in the pull request that makes them. When a stable release is
published, rename `Unreleased` to `<version> - <date>` (the date of the GitHub
release) in the next commit to `main` and open a fresh empty `Unreleased`.
Nightlies are not listed. The workflow does not edit the file itself: it has no
push access to `main`, by design.

## OAuth provider setup

This is configuration guidance, not task status.

### Google desktop

1. In Google Auth Platform, create an OAuth client of type **Desktop app**.
   A Web application client is unsuitable for the distributed native app.
2. Enable the Gmail, People and Calendar APIs used by Satchel in that project.
3. Download the desktop client JSON and store it in the GitHub repository secret
   `SATCHEL_GMAIL_DESKTOP_CLIENT_CONFIG`. The release workflow rejects web clients.
4. For local builds, set `SATCHEL_GMAIL_CLIENT_ID` and
   `SATCHEL_GMAIL_DESKTOP_CLIENT_SECRET` in an untracked `.env`.
5. Leave the desktop redirect URI unset. Satchel uses an ephemeral loopback
   listener and PKCE S256.
6. Configure consent-screen branding for Satchel and complete Google's required
   scope verification separately. Publishing source or binaries does not remove
   the unverified-app screen. In Testing mode, Google refresh tokens for these
   scopes expire after seven days.

Google's desktop `client_secret` is public installed-app metadata, as described
in [Google's OAuth overview](https://developers.google.com/identity/protocols/oauth2/#installed).
It is still needed by registrations that require it for code exchange and refresh.
PKCE does not make it universally optional. Confidential web-client secrets must
never be embedded in Satchel.

The app bundle identifier `de.tbuck.satchel` is separate from the OAuth client ID.
Replacing an OAuth client requires reconnecting affected accounts in Satchel;
refresh tokens cannot be transferred to a different client ID.

### Microsoft desktop

Register a public native client in Microsoft Entra and configure its loopback
redirect. Set `SATCHEL_OUTLOOK_CLIENT_ID` and, only when required by the
registration, `SATCHEL_OUTLOOK_REDIRECT_URI`. Release builds do not embed Outlook
client secrets.

## Vendored dependencies

`lettre` is a fork under `vendor/lettre`, held in place by `[patch.crates-io]`
in the root `Cargo.toml`. A patched path is invisible to `cargo update`, so
before cutting a release, check that the fork is still current:

```sh
node scripts/advisories.mjs report
```

A row of kind `fork behind upstream` means crates.io has a newer stable release.
The `Security audit` workflow lists the same rows every Monday in the
`dependency-advisories` issue. See `vendor/lettre/SATCHEL_PATCH.md` for
the current patch and the conditions for removing the fork.

## Frontend bundle

`pnpm run tauri:build` runs `pnpm run build` automatically, which writes
`dist/`. There's nothing additional to do for the frontend.

## Known issues on first launch

- **macOS Notification permission**: on first launch, macOS prompts for permission
  to send notifications. If denied, `notification:enabled` setting in Satchel
  will appear to do nothing — re-enable in System Settings → Notifications.
- **Tray icon**: uses the bundled `icons/icon.png`. Replace with a 22×22 @2x
  monochrome icon for a cleaner menubar appearance.
- **Gmail/Outlook freshness**: OAuth accounts use a lightweight 15-second Inbox
  poll. Generic IMAP accounts use IDLE and automatically fall back to a
  30-second Inbox poll when the server rejects IDLE.
- **GroupWise**: works through the generic IMAP provider when IMAP/SMTP is
  enabled on the GroupWise server. Some GroupWise servers expose unusual folder
  flags; Satchel treats unknown folders as `custom`.

## Development environment variables

| Variable | Effect |
|---|---|
| `SATCHEL_SEED_DEMO_DATA=1` | Explicitly seed demo account/threads in the local database (never implicit) |
| `VITE_SATCHEL_MOCK=1` | Enable browser-only frontend mock data; ignored inside Tauri |
| `SATCHEL_PERF_LOG=1` | Print timing for `commands::messages::*` operations |
| `SATCHEL_IMAP_TIMEOUT_SECS=20` | Override per-IMAP-operation timeout (default 20s) |
| `SATCHEL_IMAP_SYNC_ALL_FOLDERS=0` | Restrict sync to inbox/drafts/sent only |
| `SATCHEL_THREADS_PAGE_SIZE=500` | Threads fetched per list call; values above 1000 are clamped |
