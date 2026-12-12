# E2E-Runbook

Die Abdeckung des Sendewegs liegt auf zwei Ebenen, weil keine einzelne die
ganze Strecke sieht.

## 1. Browser-Suite (`pnpm run test:smoke`)

```bash
pnpm run test:smoke
```

Deckt Inbox, Thread öffnen, Antwort verfassen, **Senden**, Archivieren mit
**Undo**, **Outbox-Eintrag abbrechen**, Suche, Drucken und den Mail-Renderer ab —
letzteren in beiden Engines (`chromium`, `webkit-mail`).

`dev:mock` (`VITE_SATCHEL_MOCK=1`) tauscht **nur den Command-Transport**:
`vite.config.ts` hängt `src/services/backend/mock.ts` anstelle von
`src/services/backend/transport.ts` ein. Alles darüber — Services, Stores,
Composables, Komponenten — ist derselbe Code wie in der App. Es gibt keinen
`mockDataEnabled()`-Zweig mehr, der den Backend-Aufruf überspringt;
`src/architecture/mockBoundary.test.ts` hält das fest.

Was das kauft: `backendSendMessage` so zu ändern, dass es wirft, macht
„sends a reply and shows it in the conversation" rot. Vorher blieb die Suite
grün, weil kein Test gesendet hat und der Mock-Zweig den Aufruf ohnehin umging.

Der Fehlerpfad wird ausdrücklich mitgeprüft: `?backendFailure=<command>` lässt
den Mock-Transport genau diese Commands ablehnen. `core-flows.pw.ts` nutzt das
für den Sendefehler — ein Test, der nur den Erfolgsfall behauptet, kann einen
ausgeführten Aufruf nicht von einem übersprungenen unterscheiden.

Ein Command ohne Handler wirft und schreibt `unimplemented command` auf die
Konsole; ein eigener Smoke-Test lässt den Lauf daran scheitern.

Für eine manuelle Browser-Prüfung:

```bash
pnpm run dev:mock
```

`pnpm run dev` startet ohne Mock-Backend: dort ist gar kein Backend erreichbar,
die Listen bleiben leer. Der Tauri-Entwicklungsbuild zeigt niemals
Frontend-Mocks; ein optionaler Datenbank-Demo-Seed muss separat mit
`SATCHEL_SEED_DEMO_DATA=1` aktiviert werden.

**Was die Browser-Suite nicht kann:** die IPC-Grenze überqueren. Im Browser gibt
es kein Tauri, `backendSupportsNativeCommands()` ist dort immer `false`. Was
Tauri-Events auslösen — der Undo-Fenster-Toast beim Senden (`outbox:undo-window`,
`src/bootstrap.ts`), Tray, Fenster, Benachrichtigungen — ist deshalb nur in der
gebauten App prüfbar. Die Suite deckt den Command ab, den das Undo aufruft
(`cancel_outbox_action`), nicht das Event, das das Fenster öffnet.

## 2. Rust-Integrationstest am Netzwerkrand

```bash
cargo test -p satchel-core --test smtp_submission
```

`crates/satchel-core/tests/smtp_submission.rs` fährt den echten Sendeweg gegen
eine echte SQLite-Datenbank und ersetzt **nur den Netzwerkpartner**: eine
Account-Zeile mit echter Config wird eingefügt, `provider_for_account` wählt den
Provider wie im Betrieb, lettre schreibt auf einen Socket, den der Test
zurückliest. Geprüft werden der zugestellte `From`-Header, der SMTP-Envelope und
dass eine abgelehnte Adresse als Fehler ankommt statt als stille Zustellung.

Das ist die Fehlerklasse aus `21092a3`: `sender_mailbox` auf den alten Stand
zurückdrehen macht `delivers_display_names_lettre_cannot_parse` rot.

## Warum kein `tauri-driver`

Bewusste Entscheidung, nicht Vergesslichkeit:

- `tauri-driver` unterstützt **macOS nicht** (nur Linux/WebKitWebDriver und
  Windows/Edge Driver). Die Hauptentwicklungsplattform und die ausgelieferte
  Engine (WKWebView) fielen also gerade heraus.
- Ein Lauf bräuchte einen vollständigen Linux-Build der App im CI, inklusive
  GTK/WebKit-Abhängigkeiten — teuer, und er prüfte eine Engine, die niemand
  ausliefert.
- Der Rest der Strecke ist anders abgedeckt: `backend.ipc-coverage.test.ts`
  hält Command-Namen auf beiden Seiten zusammen, die Browser-Suite fährt alles
  bis `invoke` inklusive Payload-Aufbau, der Rust-Test alles ab dem Command bis
  auf den Socket. Der Mock prüft außerdem Command-Argumente und verschachtelte
  Feldnamen gegen das aus Rust generierte Manifest. Ein automatisches
  Browser-Fixture lässt jeden Vertragsverstoß fehlschlagen. Die generierten
  DTO- und Input-Typen werden in CI und `pnpm run check` auf Aktualität geprüft
  (siehe [IPC contracts](IPC.md)). Offen bleiben Laufzeitwerte und eigene
  Deserializer an der Serde-Grenze.

Für die verbleibende Laufzeitprüfung ist der nächste Schritt nicht
`tauri-driver`, sondern ein Test über `tauri::test::mock_builder`, der die
`#[tauri::command]`-Funktionen mit echten Payloads aufruft. Das braucht
`tauri = { features = ["test"] }` in den `[dev-dependencies]` von `src-tauri`.

## Provider-Tests

Provider-End-to-End-Tests werden bewusst nicht automatisiert gegen echte Konten
ausgeführt. Die Live-Checkliste steht unter `.private/todo/P0-001-gmail-oauth-e2e.md`.

## Release acceptance: can Satchel be the only mail client?

Treat a build, a browser smoke run and a device acceptance run as separate
results. A green mock-backed browser run does not certify Tauri window
handoffs, platform notifications, an OS keychain or a provider's behavior.

Use disposable accounts and a separate application profile, never a personal
mailbox. For each tested row, record the version, OS, provider, feature,
expected result and observed result. Mark untested combinations as unverified.

| Area | Exercise | Pass condition |
| --- | --- | --- |
| First run | Add an account, interrupt authorisation, reconnect and start the first import. Check both populated and empty mailboxes. | The UI distinguishes loading, offline, failed and genuinely empty states. Cached mail is still readable. Retrying does not create a duplicate account or skip messages. |
| Background | During initial and incremental sync, cut the network, suspend/resume and end the app process. Repeat with the screen locked on mobile. Compare against the server after reconnect. | Import progresses again without a reset or stuck spinner; stable message identities, read state and local search agree with the confirmed server state. Mobile behavior is recorded separately for backgrounded, force-stopped and post-reboot states. |
| Outbox | Queue mail offline, reconnect, then exercise a server rejection and a disconnect after transmission starts. Check both the recipient and Sent independently. | A known rejection can be corrected; an ambiguous result is clearly marked and never silently sent again. A retry or restart must not duplicate delivery. |
| Drafts | Close while a save is in flight, restart after receiving a notification reply, and restore an editor after a failed or interrupted local write. Include body text and attachments. | The most recent saved content reopens; the app retains a recovery copy or makes unsaved state explicit. Restoring one draft must not overwrite edits from another window. |
| Backup/restore | Export a protected portable copy, restore it into a disposable profile, compare messages, drafts, attachments and search, then try a corrupt copy or a wrong passphrase. | A valid restore preserves the data and recoverable credentials. Failed restore leaves the original profile readable. Restoring must not release queued mail or re-trigger external actions. |
| Copied background work | Prepare a snapshot with pending and interrupted mail mutations, webhook deliveries, a calendar split and unsynced tasks. Restore it and import it into a disposable Daily profile. Sync, restart and try the bulk retry command. Then enqueue fresh work. | The original jobs stay held and available for review. Both profiles can pull current server data and process fresh requests. |
| Everyday use | Connect two accounts, toggle account scope, search offline, use keyboard-only triage on desktop, and repeat close/back flows on a phone. | No action quietly targets a different account. Focus stays usable, success and failure are distinct, and the next step is visible. |

Begin with one provisioned Gmail account, one Microsoft 365 account for Graph
MIME submission (including replies, Bcc, an attachment and Sent verification),
and one IMAP/SMTP account. Exercise POP3 with a TLS-enabled test mailbox before
treating it as a supported primary workflow; POP3 does not have IMAP's
two-way folder or flag semantics. Repeat platform-specific background and
notification checks on a real Android and iOS device. The mock-backed browser
suite is not a substitute for any of these live checks.

Scheduled send currently depends on the running app's outbox worker. Quitting
the process is not the same as closing a window while Satchel stays running.
The Android notification worker does not submit general outbox mail. Verify
that a scheduled message remains queued while the app is fully stopped and
moves through the ordinary send path after reopening; on-time delivery from
a stopped app is not a supported behavior.
