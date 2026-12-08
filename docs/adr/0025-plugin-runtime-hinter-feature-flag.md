# 0025 Plugin-Runtime hinter Feature-Flag

Status: angenommen 2026-12-07 — setzt die letzte Zeile von 0011 um

## Kontext

0011 sah vor, die bestehende Runtime „hinter einem Feature-Flag aus dem
Default-Build" zu halten. Eingelöst war das nie: wasmtime lag in jedem
Desktop-Build, kostet Bauzeit und Binärgröße und verlangt unter macOS das
Entitlement `allow-unsigned-executable-memory` (ausführbarer, nicht signierter
Speicher) für die ganze App. Ausgeliefert wurde dafür ein einziges Plugin,
`pgp-support`. Es hat nur ein Kommando (`transform-message`) mit Vorverarbeitung;
Erkennung, Entschlüsselung und Signaturprüfung laufen im Prozess (0007, `commands/messages.rs`,
`commands/pgp.rs`). Plugins v2 bleibt geplant (Backlog P2-026).

## Entscheidung

- `src-tauri` bekommt das Cargo-Feature `plugins`, das `wasmtime` und
  `wasmtime-wasi` (beide optional, nur Desktop) einbindet. Default: aus.
- Ohne das Feature ist `plugins::runtime` der leere Stub, den Mobile schon
  nutzt. Die Kommandos bleiben in `generate_handler!`, `build.rs` und
  `backend.ts` registriert, damit ACL und IPC-Abdeckung in beiden
  Konfigurationen gleich sind. Jedes Plugin-Kommando (`list_plugins`,
  `execute_plugin_command`, die Schreib- und Leseeinstellungen,
  `open_plugins_folder`) antwortet mit dem Fehlerschlüssel
  `backend.errors.pluginsUnavailable`, bevor es die Datenbank berührt. Start,
  Event-Dispatch und Seitenleisten-Slots überspringen die Plugin-Arbeit
  (Webhooks laufen weiter); das Frontend fragt `runtime_capabilities.plugins`,
  statt `list_plugins` auf Verdacht zu rufen.
- `runtime_capabilities.plugins` meldet das Feature (nicht mehr die
  Plattform). Das Frontend zeigt die Plugin-Verwaltung nur dann.
- Die OpenPGP-Schlüsselverwaltung hängt an keinem Plugin: Settings →
  Verschlüsselung rendert `PgpKeysSettings` und braucht weder Plugin noch
  Runtime.
- Releases bündeln keine Plugins, signieren und prüfen keine Pakete und
  tragen kein JIT-Entitlement. `Entitlements.plist` ist leer;
  `Entitlements.plugins.plist` gilt nur für Builds mit dem Feature.
- CI baut und testet weiter mit `--features plugins` (clippy, Lib-Tests mit
  echten Komponenten, Lauf unter Hardened Runtime auf macOS), und
  `scripts/check-release-features.mjs` schlägt an, sobald wasmtime im
  Default-Graphen auftaucht.

## Konsequenzen

- Der Default-Build ist kleiner und baut schneller; die App braucht keine
  Ausnahme von der Hardened Runtime mehr.
- Wer Plugins ausliefern will, setzt `SATCHEL_RELEASE_PLUGINS=1`, baut mit
  `--features plugins` und signiert mit dem Plugin-Entitlement
  (`docs/RELEASE.md`).
- Ein Plugin, das heute installiert ist, tut in Releases nichts mehr. Das
  betrifft nur Nutzer von Eigenbau-Plugins; das mitgelieferte PGP-Plugin war
  funktional redundant.
- Eine neue Plugin-Schnittstelle (0011, P2-026) darf das Feature entfernen,
  wenn sie eine Runtime ohne JIT-Ausnahme nutzt.
