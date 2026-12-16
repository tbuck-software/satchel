# ADR 0034: Eigene Intl-i18n-Engine und Backend-Fehler-Chunk für den Start

- **Status:** angenommen (ersetzt teilweise ADR 0004, ergänzt ADR 0017)
- **Datum:** 2026-12-16

## Kontext

ADR 0004 wählte `vue-i18n` mit `@intlify/unplugin-vue-i18n` als Laufzeitbibliothek, ADR 0017 teilte den Hauptkatalog in `startup.<locale>.json` und nachgeladene Feature-Chunks auf.

In der Praxis bezahlten alle drei Einstiegspunkte (`index.html`, `tray.html`, `viewer.html`) rund 14–19 KiB gzip für das gesamte `vue-i18n`-Laufzeitsystem samt Compiler/Message-AST-Runtime — obwohl Satchel ausschließlich flache Schlüsselauflösung, benannte `{param}`-Platzhalter, 2-/3-teilige `|`-Plurale, `<i18n-t>`-Slot-Interpolation und `Intl.DateTimeFormat`/`Intl.NumberFormat` nutzt. Gleichzeitig landeten fast alle `backend.errors.*`-Meldungen im Startkatalog oder mussten von Hand in einer 95-Zeilen-Ausnahmeliste (`LAZY_COMMAND_KEYS`) gepflegt werden.

## Entscheidung

1. **Eigene Vue-3-i18n-Engine (`src/i18n/engine.ts`)**: `vite.config.ts` und `tsconfig.app.json` binden `vue-i18n` auf `src/i18n/engine.ts`. Die Engine stellt die von Satchel genutzte Oberfläche bereit (`createI18n`, `useI18n`, `$t`, `$te`, `$d`, `$n`, `<i18n-t>`, `mergeLocaleMessage`, reaktive `locale`, `missing`-Handler vor Fallback) und nutzt ausschließlich native `Intl`-APIs.
2. **Backend-Fehler-Chunk (`src/utils/backendErrorMessages.ts`)**: Nicht für den ersten Frame benötigte `backend.errors.*`-Schlüssel werden im gemeinsamen Lazy-Chunk `backendErrorMessages` gebündelt und bei Backend-Fehlern nachgeladen (`ensureBackendErrorMessages()`). Explizit in Lazy-Komponenten referenzierte Validierungsschlüssel (z. B. `BackupExport.vue`, `TaskEditorDialog.vue`) bleiben zusätzlich im jeweiligen Komponenten-Chunk, sodass Client-Validierungen auch ohne vorherigen IPC-Fehler übersetzt bleiben.
3. **`vue-router` bleibt unverändert**: Eine eigene Router-Implementierung wurde geprüft (~6,4 KiB gzip Ersparnis), aber bewusst verworfen — die Wartungskosten für History-API-, `popstate`-, Guard- und Redirect-Randfälle stehen in keinem Verhältnis zur Ersparnis.

## Konsequenzen

- **Positiv:** Initial-JS sinkt über alle drei Fenster deutlich (`index.html`, `tray.html`, `viewer.html`), der Startkatalog schrumpft von 854 auf ~369 Schlüssel, die manuelle `LAZY_COMMAND_KEYS`-Tabelle entfällt und der Vite-Build beschleunigt sich deutlich.
- **Einschränkungen / Grenzen:** Die Engine unterstützt bewusst keine verlinkten `@:key`-Syntaxen, keine Custom-Pluralregeln jenseits von 2-/3-Form-`|` und kein Escaping von `{'|'}`. `src/i18n/engine.test.ts` und `pnpm run test:i18n` sichern das Verhalten für beide Sprachen (`en`/`de`) ab.
- **Verbindlich:** Wer ein `vue-i18n`-Feature jenseits dieser Oberfläche benötigt, erweitert entweder `src/i18n/engine.ts` inklusive Unit-Tests oder begründet eine Rückkehr über ein neues ADR.
