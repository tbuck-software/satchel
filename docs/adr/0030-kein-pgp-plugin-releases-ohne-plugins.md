# 0030 Kein PGP-Plugin, Releases ohne Plugins

Status: angenommen 2026-12-08 — ersetzt aus 0025 den Weg, Plugins doch auszuliefern

## Kontext

0025 hat die Plugin-Runtime hinter das Feature `plugins` gelegt, aber einen
Auslieferungsweg offengelassen: `SATCHEL_RELEASE_PLUGINS=1` paketierte und
signierte `pgp-support`. Dieses Plugin braucht niemand, OpenPGP läuft
vollständig im Prozess (0007). Die übrigen Crates unter `plugins/` sind kurze
Beispiele ohne Funktion.

Die Transform-Schnittstelle (`transform-message`) gab es nur für `pgp-support`:
Der Host rief ausschließlich dessen ID auf, und nur für OpenPGP-Armor.

## Entscheidung

- `plugins/pgp-support` ist gelöscht, mit ihm die Transform-Schnittstelle, ihr
  nativer Ersatzpfad, die Abschaltung nach wiederholten Transform-Timeouts und
  das Event `plugin:auto-disabled`.
- Releases liefern keine Plugins aus. `SATCHEL_RELEASE_PLUGINS`, das
  Paketierungsskript, `--verify-plugin-packages` und das Laden aus den
  Bundle-Ressourcen entfallen. Plugins kommen nur noch aus dem Profilordner.
- `auto-unsubscribe`, `calendar-sync` und `github-integration` bleiben als
  Beispiele für Plugins v2 (0011). CI baut, lintet und lädt sie weiter.
- Signaturprüfung, Berechtigungen und Audit-Log der Runtime bleiben.

## Konsequenzen

- Ein in `app_settings` gespeicherter Abschaltgrund `timeouts` wird als `user`
  gelesen; das Plugin bleibt aus.
- Das Zeitlimit pro Aufruf bleibt. Bekommt ein neues Interface wieder Hooks im
  Lesepfad, braucht es eine eigene automatische Abschaltung.
- Wer Plugins ausliefern will, entwirft das mit 0011 neu.
- Die Runtime kostete im Linux-Release-Binary 30,4 MiB, nach `strip` 21,0 MiB
  (80,1 gegen 101,1 MiB; Messung in `docs/RELEASE.md`).
