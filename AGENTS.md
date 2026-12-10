# Satchel — Arbeitsregeln

Tastaturgesteuerter, local-first Mail-Client. Vue 3 + TypeScript im Frontend,
Rust + Tauri 2 im Backend, SQLite mit FTS5 als Speicher.

## Vor jedem Commit

```bash
make check     # vitest + cargo test + playwright smoke + test:i18n
make ci-local  # check plus alles, was ci.yml erzwingt (fmt, clippy, Budgets, Migrationen)
```

CI (`.github/workflows/ci.yml`) erzwingt zusätzlich:

```bash
npx vue-tsc -b
pnpm run test:i18n     # Raw-Key-Crawl über den Mock-Produktionsbuild (ADR 0017)
cargo fmt --all --check
cargo clippy -p satchel -p satchel-core -p satchel-ipc-manifest --all-targets -- -D warnings
```

`clippy` läuft über die **drei** Host-Crates (`--workspace` geht nicht: die
Plugin-Crates sind `wasm32-wasip2`-Komponenten und linken für den Host nicht);
sie werden getrennt mit `--target wasm32-wasip2` gelintet.
Zwei Lints sind bewusst crate-weit erlaubt (`type_complexity`,
`too_many_arguments`, begründet in `src-tauri/src/lib.rs` und
`crates/satchel-core/src/lib.rs`) — alles andere ist ein Fehler, kein Hinweis.

Die Toolchain ist in `rust-toolchain.toml` gepinnt und gilt für CI wie für
lokale Rechner. Vorher löste CI `stable` zur Laufzeit auf: `clippy -D warnings`
war lokal grün und in CI rot, wegen Lints, die es in der älteren Version noch
nicht gab. Eine Anhebung ist ein eigener Commit — Kanal hochsetzen, `make check`,
und aufräumen, was das neuere `clippy` gelernt hat.

Die Workspace-Profile in `Cargo.toml` geben `sqlx-macros` Line-Tables: Ohne
sie erzeugt rustc 1.97.1 auf macOS 27 ein von dyld abgelehntes Dylib.
Lokale Checks und CI verwenden dieselben Profile, ohne zusätzliche Cargo-Config.

## Commits

- **Niemals** KI-Assistenten erwähnen: kein `Co-Authored-By`, keine Signatur,
  keine Referenz im Text.
- Conventional Commits (`feat(mail):`, `fix(auth):`, …).

## Sprache

- **UI-Strings nur über `t()`; Klartext im Template ist ein Bug**
  (`pnpm i18n:check`). Das gilt auch für Platzhalter, `title`, `aria-label`,
  Fehler- und Toast-Meldungen.
- **Englisch ist Default, Deutsch zweite Sprache; beide Dateien werden im
  selben Commit gepflegt.**
- Code, Kommentare und Doc-Comments auf Englisch.
- Kataloge werden generiert: bearbeitet wird `src/i18n/parts/*.json`
  (`{ "en": …, "de": … }`), `pnpm i18n:build` schreibt daraus `en.json`,
  `de.json` und die Subsets für Viewer und Tray. `en.json`/`de.json` nie von
  Hand anfassen.
- Rust liefert **Message-Keys plus Parameter**, nie fertige Sätze. Was das
  Betriebssystem zeichnet (Tray, Dock, Notification-Aktionen, OAuth-Rückseite),
  bekommt seine Strings über `set_ui_strings` vom Frontend.
- Der Viewer und der Tray haben eigene, generierte Kataloge. Wer dort einen
  **dynamischen** Key baut (`t(\`x.${id}\`)`), fällt aus der Analyse und
  bekommt zur Laufzeit den Key zu sehen — statische Literale verwenden oder in
  `SUBSETS` in `scripts/i18n-merge.mjs` eintragen.
- Das Hauptfenster lädt vor dem ersten Frame nur `startup.<locale>.json`
  (generiert); alle anderen Schlüssel kommen als Chunk mit dem lazy Code, der
  sie braucht (ADR 0017, `scripts/i18n-split.mjs`). Die Zuordnung folgt aus
  dem Modul, das den Schlüssel **als Literal** hält — auch in Tabellen oder
  als fester Kopf (`` t(`thread.state.${s}`) ``). Ein Schlüssel ohne festen
  Kopf (`` t(`${x}.label`) ``, `t(p + '.label')`) lässt `pnpm i18n:check`
  scheitern. Wer Code in
  den Startgraphen zieht oder einen Schlüssel aus Daten rendert, die kein
  Modul als Literal hält, läuft `pnpm i18n:build` bzw. trägt den Präfix in
  `STARTUP.prefixes` ein. **Nach jedem Rebase `pnpm i18n:build`**: zwei für
  sich grüne PRs können `startup.*.json` gemeinsam veralten lassen. Eine lazy
  Komponente, die bei jedem Start montiert wird, gehört in `FIRST_PAINT`
  (`pnpm run test:i18n` meldet sie).

## Frontend

- Neue UI **immer** aus `src/components/ui/` zusammensetzen (`AppButton`,
  `IconButton`, `NavItem`, `PaneHeader`, `SegmentedControl`, `EmptyState`,
  `ToastStack`, …). Keine handgerollten Buttons oder Zeilen.
- Farben, Radien und Abstände nur über die Tokens aus `src/styles/tokens.css`
  (siehe `STYLEGUIDE.md`). **Keine Hex-Werte in Komponenten** — sie brechen im
  Light-Theme.
- Backend-Zugriff ausschließlich über `src/services/backend.ts`. Kein `invoke`
  in Komponenten.
- **Kein Zweig, der im Mock etwas anderes tut als im Betrieb.** Mock-Daten
  kommen ausschließlich aus `src/services/backend/mock.ts`, das
  `vite.config.ts` bei `VITE_SATCHEL_MOCK=1` anstelle von
  `src/services/backend/transport.ts` einhängt. Stores fragen
  `backendCommandsAvailable()` („kann ich Commands schicken?"), nicht
  `backendSupportsNativeCommands()` („laufe ich in einer Tauri-Webview?") —
  letzteres bleibt Fenstern, Events, Tray und Dateisystem vorbehalten.
  `src/architecture/mockBoundary.test.ts` erzwingt beides.
- Thread-Aktionen (Archivieren, Löschen, Sternen, Zustandswechsel) laufen über
  `useThreadActions()` — dort hängen optimistisches Update und Undo-Toast.
  Nicht am Store vorbei direkt das Backend rufen.

Die drei Regeln oben prüft `src/architecture/designSystem.test.ts` maschinell.
Der heutige Bestand steht dort namentlich in den `KNOWN_*`-Listen, mit Zahl je
Datei und einem Budget. Ein neuer Verstoß kostet **zwei** bewusste Handgriffe:
Eintrag anlegen und Budget hochsetzen. Eine Zahl, die zu hoch geworden ist, ist
ebenfalls rot — die Liste soll schrumpfen. Abstände sind bewusst **nicht**
geprüft; was der Check abdeckt, steht in `STYLEGUIDE.md` unter „What is
enforced".

### Virtualisierte Thread-Liste

`ThreadGroupList.vue` misst Zeilenhöhen über **Konstanten**
(`THREAD_HEIGHT`, `DATE_HEADER_HEIGHT`, `BUCKET_HEIGHT`, …). Die Konstanten
liegen als Custom Properties (`rowHeights`) am Scroller, die Wrapper benutzen
`h-[var(--thread-row-h)]` — eine Zeilenhöhe wird also nur an der Konstante
geändert. Eine Pixelhöhe im Template bringt die zweite Kopie zurück und lässt
das Scrolling driften; `ThreadGroupList.heights.test.ts` lehnt sie ab.
Container-Queries dürfen nur das Innere der Zeile ändern, nie die Wrapper-Höhe.
Den Einzug der Thread-Zeile entscheidet die Liste per ResizeObserver
(`--thread-row-inset`, Listenbreite inklusive Scrollbar), nicht eine
Container-Query in der Zeile: WKWebView ließ Zeilen auf einem veralteten
Ergebnis stehen, bis sie gehovert wurden, und der Wechsel zwischen Overlay- und
klassischer Scrollbar hat den Kompakt-Breakpoint gekippt.

Kein `deep: true` auf `props.items` — der Store erzeugt bei jeder Änderung ein
neues Array.

### Drag & Drop

Alle Fenster laufen ohne Tauris Drag-Drop-Handler
(`.disable_drag_drop_handler()` in `utils::navigation::guard`). Mit Handler
beantwortet wry auf macOS jeden Drag selbst und reicht ihn nie an WKWebView
weiter: Die Seite sieht kein `dragover`/`drop`, weder für Dateien aus dem
Finder noch für Mails auf dem Composer. Im Dev-Server und in Playwright bleibt
dabei alles grün. Was Satchel selbst zieht (Threads, einzelne Nachrichten,
Empfänger), läuft über `src/utils/appDrag.ts`.

### Labs (Experimente)

Ein Experiment hängt an einem Flag in `src/labs/flags.ts` **und**
`db::labs::LABS_FLAGS` (ADR 0020). Der Start kennt davon nur
`src/labs/state.ts` und den Import von `src/labs/runtime.ts`: Store, Route,
Seitenleisten-Zeile und Tastenfolge bringt die Aktivierung des Flags mit
(`src/labs/activation.ts`). Wer `@/stores/labs` oder Code des Experiments in
den Startgraphen zieht, bezahlt ihn für alle, eingeschaltet oder nicht —
`pnpm bundle:check` meldet es.

### Kommandos und ACL

Jedes `#[tauri::command]` gehört an **zwei** Stellen: in `generate_handler!`
(`src-tauri/src/lib.rs`) und in `COMMANDS` (`src-tauri/build.rs`). Aus der
zweiten Liste erzeugt Tauri das App-ACL-Manifest und je eine
`allow-<kommando>`-Berechtigung; fehlt der Eintrag, gibt es keine Berechtigung
zu erteilen und das Kommando ist aus **keinem** Fenster aufrufbar.
`tests/app_acl.rs` vergleicht die beiden Listen.

Fenster, die das ganze Client-Bundle laden (`main`, `compose-*`, mobil),
bekommen das generierte Set `allow-app-commands`. Die schmalen Fenster
(`message-file-*`, `tray-popover`) zählen ihre Kommandos einzeln auf — das ist
dort die Sicherheitsgrenze, nicht bloß eine Beschreibung.

Ein Kommando, das einen Pfad vom Frontend schreibt, verlangt eine Freigabe aus
`write_grants`; eines, das ihn liest (Import, Restore, Prune), eine aus
`read_grants`. Freigaben entstehen nur in Dialogen, die das Backend selbst
öffnet (`choose_save_path`, `choose_directory`, `choose_open_file`), oder wenn
das Betriebssystem den Pfad übergibt („Öffnen mit“).

### Nachrichten-Viewer (`.eml` / `.msg`)

Doppelklick auf eine Mail-Datei öffnet ein eigenes Fenster, nicht den Client.
Drei Teile hängen zusammen und brechen einzeln lautlos:

- `viewer.html` ist ein **zweiter Vite-Entry** (`build.rollupOptions.input`).
  Fällt er aus der Liste, baut der Build ihn nicht mehr und das Fenster zeigt
  404 — erst im gebauten `.app`, nie im Dev-Server.
- Die Fenster heißen `message-file-<hash>`. Die Capability
  `capabilities/message-viewer.json` greift über genau dieses Präfix; ein
  anderer Name lässt das Fenster ohne Rechte laufen (kein Speichern-Dialog).
  Sie listet die sieben App-Kommandos auf, die der Viewer braucht — alles
  andere ist aus diesem Fenster nicht erreichbar. `import_mbox` nimmt dort nur
  die Datei an, für die das Fenster geöffnet wurde (`ViewerFiles`, beim Bau
  des Fensters gesetzt). Viewer und Tray-Popover haben **kein**
  `core:event:allow-listen`: Tauri liefert ein Event an jeden Listener mit
  Ziel „Any“, egal was `emit_to` nennt — wer hören darf, hört Mail-Events mit.
- Der Dateipfad reist base64url-kodiert als `?p=` — Mail-Dateien heißen mit
  Leerzeichen, Umlauten und `#`.

Der Viewer lädt bewusst keine Stores, keinen Router, keinen Sync. Maßgeblich ist
nicht sein eigenes Entry-Chunk (7 KiB gzip), sondern was das Fenster vor der
ersten Zeile Mail parsen muss: 118 KiB gzip gegenüber 238 KiB der
Hauptanwendung. `scripts/check-entry-bundles.mjs` erzwingt beide Grenzen — wer
Store-Zugriffe oder einen Barrel-Import (`@/services/backend` statt des
Submoduls) einbaut, zieht den Bootstrap wieder hinein und die Prüfung wird rot.

`open_message_file` schreibt **nie** in die Datenbank — das ist der Unterschied
zu `import_mbox`, das ein Konto braucht.

## Plugin-Runtime (Feature `plugins`)

wasmtime steckt hinter dem Cargo-Feature `plugins` von `src-tauri` und ist im
Default-Build **aus** (ADR 0025). Ohne das Feature ist `plugins::runtime` der
leere Stub (`runtime_mobile.rs`): dieselben Kommandos, keine Plugins,
`execute_plugin_command` liefert `backend.errors.pluginsUnavailable`, und
`runtime_capabilities.plugins` ist `false` — das Frontend blendet die
Plugin-Verwaltung daraus aus. PGP ist vollständig im Prozess (ADR 0007) und
hängt an keinem Plugin. Plugin-Tests laufen mit
`cargo test -p satchel --features plugins --lib` (CI-Schritt, Komponenten
vorher mit `pnpm run plugins:build`); Releases bündeln keine Plugins und
tragen nicht das JIT-Entitlement (`Entitlements.plugins.plist` nur für
Feature-Builds). Die Crates unter `plugins/` sind Beispiele für Plugins v2
(ADR 0030), kein Produkt.

## Backend

Zwei Crates: `crates/satchel-core` (`satchel_core`) hält Domäne, DB, Sync,
Provider, MIME und Krypto — **ohne** Tauri; `src-tauri` hält Commands, Fenster,
Plattform-Plugins und die AppHandle-gebundenen Sync-Pfade (`mailbox_sync`, `idle`,
`maintenance`, `outbox`). Core kennt die App nicht: was Core braucht, wandert
nach Core, statt zurückzugreifen. `lib.rs` re-exportiert Core, damit
`crate::db::…` weiter aufgeht. Migrationen und `sqlx::migrate!` liegen in Core;
im App-Crate lautet der Pfad `"../crates/satchel-core/src/db/migrations"`.

- Migrationen sind **additiv**. Nummern werden nie neu vergeben; entfernte
  Migrationen werden über `set_ignore_missing(true)` abgefangen
  (`crates/satchel-core/src/db/mod.rs`), verlorene Indizes über eine Nachzügler-Migration
  wiederhergestellt (Beispiel: `0030`).
- Remote-Mutationen **vor** lokalen Moves einreihen. IMAP-UIDs gelten pro
  Ordner; wer erst lokal verschiebt, löst die falschen Nachrichten auf.
- Kein SQL in `src-tauri/src/commands/` (ADR 0003): Abfragen gehören in ein
  Repository unter `crates/satchel-core/src/db/`. Es gibt keine Restbestände und
  keine Ausnahmeliste mehr: Jedes `sqlx::query*` in einem Command ist rot
  (`src-tauri/tests/sql_in_commands.rs`).
  Der Scan überspringt nur `cfg(test)`-Items (Code hinter einem Testmodul zählt)
  und erkennt auch importierte Formen (`use sqlx::{query_scalar}`, Makros,
  umbenannte `sqlx`/`QueryBuilder`); Text in Stringliteralen zählt nicht. Eine
  Datei `tests.rs`/`*_tests.rs` wird nur übersprungen, wenn ihr Elternmodul sie
  unter `cfg(test)` deklariert.
- `accounts.config` wird nur über den Accessor gelesen und geschrieben
  (`src-tauri/tests/credential_choke_point.rs`, je Funktion und je SQL-Statement
  geprüft, `const`-SQL-Strings eingeschlossen). Repositories
  schreiben die Spalte nur mit einem `SealedConfig` (nur `SealedConfig::seal`
  und `seal_with` erzeugen eines, beide verschlüsseln); Funktionen, die sie noch versiegelt zurückgeben, stehen
  einzeln in `SEALED_READERS`, die Zahl darf nur fallen.
- Jeder neue `#[tauri::command]` braucht einen Aufrufer in
  `src/services/backend.ts` — `backend.ipc-coverage.test.ts` schlägt sonst fehl.
  Bewusste Ausnahmen kommen mit Begründung in dessen `KNOWN_UNWIRED`.
- Eine Migration **ändert Schema** oder **setzt eine Markierung** — sie schreibt
  keine Daten über ganze Tabellen um. sqlx fährt jede Migration in einer
  Transaktion vor dem ersten Frame; ein Rewrite blockiert dort den Start und
  beginnt nach einem Abbruch von vorn. Stattdessen:
  `INSERT OR IGNORE INTO app_settings (key, value, updated_at) VALUES
  ('data_repair.<name>', '', …)` in der Migration, und ein `DataRepair` mit
  demselben Namen in `crates/satchel-core/src/db/data_repairs.rs`, der in Blöcken
  arbeitet und seinen Cursor mit jedem Block speichert. Die sechs bereits
  ausgelieferten Daten-Migrationen bleiben, wie sie sind.

### Erledigt und Wiedervorlage auf dem Server

Done und Snooze reisen als IMAP-Keyword bzw. Gmail-Label mit (ADR 0009,
`workflow::remote_marker`). Was einzeln lautlos bricht:

- IMAP hat ein **festes Vokabular aus drei Keywords** (`$Satchel-Done`,
  `$Satchel-Snoozed`, `$Satchel-Snooze2`). Nie einen Zeitpunkt in einen
  Keyword-Namen schreiben: Cyrus vergibt höchstens 128 User-Flags pro
  Postfach und gibt sie nie frei, Dovecot-Maildir kodiert nur 26 im
  Dateinamen. Die Weckzeit reist nur über Gmail-Labels (löschbar).
- Die `workflow_marker`-Mutation wird **vor** dem Archiv-Move eingereiht:
  MOVE nimmt Keywords mit, die Quell-UID existiert danach nicht mehr.
- Marker sind best effort: `NO`/`BAD` auf STORE ist ein Ergebnis, kein
  Fehler, sonst blockiert die Zeile die Queue des Kontos. async-imaps
  `uid_store`-Stream verwirft den Status der getaggten Antwort — für STORE
  `run_command_and_check_ok` nehmen. Nur ein **eindeutiges** `NO`/`BAD` auf
  den INBOX-STORE macht das Konto `local_only` (`store_refused`), und auch
  das nur für einige Stunden und bis zum Neustart; `[UNAVAILABLE]`/`[INUSE]`,
  ein abgelehntes SELECT oder eine neue UIDVALIDITY überspringen nur die
  Zeile. Über `\*` entscheidet allein der INBOX-Snapshot.
- Gmail-Labels `Satchel/Done`, `Satchel/Snoozed`, `Satchel/Wake/<Zeit>` sind
  Markierungen, keine Ordner (nur exakt diese Namen; `Satchel/Invoices` gehört
  dem Nutzer). Der Provider nimmt sie aus `mailbox_ids` heraus; landen sie
  dort, legt die Sync für jede Label-ID einen Ordner an.
- Pull wendet nur **Flanken** an: `threads.remote_workflow_marker` hält, was
  der Server zuletzt angenommen oder gezeigt hat (`NULL` = kein Marker, ein
  Postfach ohne Marker wird nie beschrieben). Eine noch nicht gesendete lokale
  Änderung gewinnt. Konten mit `local_only` (`account_workflow_sync`) werden
  weder beschrieben noch gelesen. Bis zum ersten vollständigen
  INBOX-Snapshot eines Geräts **nach abgeschlossenem Backfill**
  (`baseline_at`) werden fremde IMAP-Snoozes nur notiert, nicht übernommen.
- Markierungen werden pro Thread eingereiht, Lookups macht SQLite über die
  Payload (`instr` + `json_each`): Kein Pfad darf je Thread alle wartenden
  Zeilen parsen. Viele Threads in einer Transaktion gehen über
  `enqueue_workflow_markers_in_transaction`.

### Mobile (Android/iOS)

Ein Bundle, drei Plattformen. Was der Shell kann, wird **erfragt**, nicht geraten:
`runtime_capabilities` liefert es, `BackendRuntimeCapabilities` ist die Form.

Plattformweise getrennt sind: TLS-Vertrauensanker (Desktop `webpki-roots`,
Mobile die OS-Trust-Stores über `rustls-platform-verifier`), der Keyring
(Desktop `keyring`, Mobile `keyring-core` plus Android-Keystore bzw.
iOS-Keychain) und die Plugins (Tray, Autostart und Single-Instance bleiben
`#[cfg(desktop)]`).

`utils::crypto::load_or_create_master_key` fällt auf Mobile **nicht** auf eine
Schlüsseldatei zurück. Auf dem Desktop ist ein unerreichbarer Schlüsselbund
ärgerlich, auf dem Telefon wäre app-privater Speicher der falsche Ort für den
Schlüssel, der alle Mail-Passwörter schützt.

Der TLS-Aufbau für IMAP **und** POP3 steht einmal in
`providers::imap::mail_tls_client_config`. Der Crypto-Provider wird dort
ausdrücklich benannt (`rustls::crypto::ring`), nicht dem prozessweiten Default
überlassen — sonst entscheidet die Abhängigkeit, die sich zuerst registriert,
über unsere Cipher-Suites, und der Handshake bricht, sobald eine unbeteiligte
Crate dazukommt.

OAuth-PKCE-Verifier liegen verschlüsselt in `oauth_flow_sessions` und werden mit
`DELETE … RETURNING` verbraucht. Auf Mobile passiert die Autorisierung in einer
fremden App und der Prozess kann dazwischen sterben; ein Verifier nur im
Speicher nähme den Flow mit.

Der Ausgang des Flows liegt daneben in `oauth_flow_outcomes`, geschrieben in
derselben Transaktion wie das `DELETE … RETURNING`. Ohne diese Zeile hinterlässt
ein Absturz mitten im Code-Tausch keine Spur, und `poll_oauth_flow` — das nach
einem Kaltstart nur noch die Datenbank hat — könnte einen abgeschlossenen Flow
nicht von einem unbekannten unterscheiden.

### Mail-Benachrichtigungen

`tauri-plugin-notification` verwirft auf dem Desktop die `NotificationResponse` —
über das Plugin ist ein Klick **grundsätzlich** nicht beobachtbar. Mail-Meldungen
laufen deshalb auf macOS über `UNUserNotificationCenter`
(`src-tauri/src/utils/mac_notify.rs`): die Thread-ID reist im `userInfo` mit, der
Delegate bekommt sie beim Klick zurück und emittiert `mail:focus-thread`.

Das Framework verlangt ein echtes `.app`-Bundle. `cargo tauri dev` startet die
nackte Binary, dort greift der Fallback aufs Plugin — **Klick und Schnellaktionen
sind im Dev-Server also wirkungslos und nur in der gebauten App prüfbar.**
`is_bundled()` prüft den Bundle-*Pfad*, nicht den Identifier: `mac-notification-sys`
swizzelt `-[NSBundle bundleIdentifier]` und fälscht ihn für unbundled Binaries.

Die Schnellaktionen (Erledigt/Gelesen/Löschen) hängen an der Kategorie
`satchel.mail`, nicht an der einzelnen Meldung. Zwei davon rufen die Kommandos
`set_threads_read` bzw. `trash_threads` direkt; Erledigt ruft
`archive_threads_inner`, das **kein** IPC-Kommando ist — das Frontend archiviert
über `transition_threads`. Danach emittieren sie
`thread:updated` — ohne das Event mutiert die Aktion den Zustand hinter dem
Rücken der Stores.

## Sicherheit

- **Die CSP im Mail-Renderer ist die tragende Schicht** gegen Tracking-Pixel,
  nicht der Regex in `useImagePolicy`. Sie lebt in `src/utils/emailCsp.ts` und
  wird von `IsolatedEmailDocument.vue` als erstes `<meta>` in den `srcdoc`-Head
  geschrieben. `src/utils/emailCsp.test.ts` erzwingt das — sie ist schon einmal
  bei einem Renderer-Umbau lautlos verschwunden.
- Der Mail-iframe bleibt `sandbox` **ohne** `allow-scripts`. Der Preis dafür:
  **WebKit führt in einem so gesandboxten Frame keine Event-Listener aus** —
  Observer feuern, Events nicht. Klick und Hover auf Mail-Links laufen deshalb
  über transparente Hotspots im Hauptdokument (`IsolatedEmailDocument.vue`),
  nicht über Listener im Mail-Dokument. Wer die Hotspots als Umweg wegräumt,
  macht Links in der gebauten App wieder tot — in Chromium bleibt alles grün,
  weil dort die Listener feuern. Genau so lag der Fehler vom 17.07. bis 30.07.
  unentdeckt.
- Die Rendering-Tests laufen deshalb in **beiden** Engines
  (`tests/playwright.smoke.config.ts`, Projekte `chromium` und `webkit-mail`).
  Tauri liefert auf macOS WKWebView aus; ein grüner Chromium-Lauf beweist für
  den Mail-Renderer nichts.
- `tauri.conf.json` hat eine gesetzte `csp`/`devCsp`. Nicht auf `null` zurück.
  `pnpm run test:csp` prüft die Policy gegen den echten Build — sie hat schon
  einmal die Google-Fonts blockiert, ohne dass es jemandem auffiel.
- **Keine externen Ressourcen im Frontend.** Schriften liegen lokal unter
  `public/fonts` (`pnpm run fonts:vendor`). Ein Mail-Client, der beim Start
  Google kontaktiert, widerspricht dem Local-first-Versprechen und bricht
  offline.
- Mail-HTML wird serverseitig mit `ammonia` sanitisiert
  (`crates/satchel-core/src/email/sanitizer.rs`), bevor es gespeichert wird.

## Layout-Zustand

Sidebar- und Listenbreite liegen in `localStorage` (Sidebar 220–420 px,
Thread-Liste 320–760 px). Grenzen im UI-Store, nicht in Komponenten ändern.

## Datenbank-Betrieb

- WAL wird stündlich per `wal_checkpoint(TRUNCATE)` im Maintenance-Worker
  gekürzt. Ohne das wächst es unbegrenzt, weil die langlebigen Leser im Pool
  den Auto-Checkpoint blockieren — in der Praxis auf 2 GB neben einer 2-GB-DB.
  `VACUUM` kürzt das WAL **nicht**.
- Backups nie als rohe Kopie von `db`+`wal`+`shm`. `VACUUM INTO` bzw.
  `sqlite3 .backup` liefert eine konsistente Einzeldatei — und der Master-Key
  aus dem profilspezifischen OS-Schlüsselbund **muss** mit, sonst sind
  verschlüsselte Zugangsdaten verloren. Das gilt auch ohne Klartextdatei.
  `db::MASTER_KEY_FILES` benennt Backup-Dateien und alte Fallback-Pfade;
  portable Exporte schreiben `pgp-master-key-v1`. Der Schlüssel geht mit einer
  Nutzer-Passphrase umschlossen mit (Argon2id, `wrapped:v1:`); wer ihn blank
  exportieren will, muss pro Sicherung ausdrücklich zustimmen.
- Ausnahme sind die Sicherungen der Installer (`scripts/pre-install-backup.mjs`):
  Sie tragen bewusst **keinen** Schlüssel, weil sie nur in dasselbe Profil
  zurückgehen, dessen Schlüsselbund-Eintrag ein Update nicht anfasst. Skripte
  lesen, schreiben und löschen keinen Schlüsselbund-Eintrag.
- Sicherung und Wiederherstellung sind App-Einstellungen (Backup & Export →
  `commands/backup.rs`: `create_backup`, `list_backups`, `restore_backup`,
  `credentials_status`). Restore ersetzt die laufende DB **nicht** sofort:
  die Datei landet als `satchel.db.restore-pending-<id>` neben der DB und wird beim
  nächsten Start vor dem Öffnen des Pools eingesetzt
  (`db::apply_pending_restore`); die verdrängte DB bleibt als
  `satchel.db.replaced-<UTC-Zeitstempel>-<Suffix>` liegen. Beim Start räumt
  `backup::prune_replaced_profiles` Kopien auf, die älter als 30 Tage sind
  (die neueste bleibt).
- Restore versiegelt die Zugangsdaten der Sicherung mit dem Schlüssel des
  Profils. Nur wenn dieser **verloren** ist, übernimmt das Profil nach
  Rückfrage den Schlüssel der Sicherung, und nur einen, der allein alle ihre
  Geheimnisse öffnet. Er wartet im Schlüsselbund (nie in einer Datei) und wird
  erst installiert, wenn Kopie der alten DB und Wiederherstellungs-Manifest
  geschrieben sind; scheitert der Tausch, gehen Schlüssel und DB gemeinsam
  zurück, ohne die DB erneut zu kopieren. Die gestagte Kopie wird erst gelöscht,
  wenn ein **späterer** Prozess den Profil-Eintrag die DB öffnen sieht (Android
  meldet auch nicht gespeicherte Schreibvorgänge als Erfolg). Restore verwirft keine verschlüsselte Zeile (nur abgelaufene
  OAuth-Sitzungen): Lässt sie sich nicht umschlüsseln, wird nichts gestagt. Kein
  Pfad überschreibt einen Schlüsselbund-Eintrag, ohne den alten als
  `…:previous-<Fingerprint>` aufzuheben (`crypto::replace_profile_key`).

- Jeder Schlüsselbund-Zugriff (Lesen, Schreiben, Löschen) läuft durch
  `utils::keychain_gate`: einer nach dem anderen, still, bis die App die Rückfrage
  von macOS erklärt hat; die Zustimmung gilt einmal für die Anfrage, die zuletzt
  fragen wollte (Eintrag und Lesen/Schreiben/Löschen), nach „Ablehnen" erst
  wieder auf Wunsch. Manueller Abnahmetest:
  `docs/RELEASE.md`.
  Den gemeinsamen Alt-Eintrag liest der Loader nur, wenn die DB etwas
  Versiegeltes enthält, das der eigene Schlüssel nicht öffnet — er kann einer
  anderen Installation gehören.

## Architekturentscheidungen

`docs/adr/` hält die getroffenen Entscheidungen (Zielbild, Crate-Split,
i18n, Hub-Modell, Plugin-Modell, …). Wer eine davon kippen will, schreibt
ein neues ADR, statt das alte zu ändern.

## Backlog

Der lebende Backlog liegt **lokal** unter `.private/todo/` (P0…P3) und ist
bewusst nicht eingecheckt — nicht im Repo suchen.
`docs/archive/` enthält historische Pläne — **nicht** als Statusquelle
verwenden.
