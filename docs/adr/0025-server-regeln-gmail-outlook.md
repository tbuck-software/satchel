# 0025 Server-Regeln für Gmail und Outlook über die Provider-API

Status: vorgeschlagen 2026-12-08

## Kontext

Server-seitige Regeln gab es nur über ManageSieve (ADR 0019). Gmail- und
Outlook-Konten haben keinen Sieve-Zugang, ihre Regeln liefen nur, solange
Satchel offen war. Beide Anbieter haben dafür eine API: Gmail-Filter
(`users.settings.filters`), Graph-Posteingangsregeln
(`/me/mailFolders/inbox/messageRules`).

## Entscheidung

- **Gleiche Bedienung wie Sieve.** Je Konto schaltet der Nutzer „Regeln auf dem
  Server“ ein; Satchels lokale Regeln werden dorthin abgebildet, der Regel-
  Editor zeigt Platzierung, Stand und Fehler. Zusätzliche OAuth-Rechte
  (`gmail.settings.basic`, `MailboxSettings.ReadWrite`) werden erst beim ersten
  Einschalten angefordert (`OAuthPurpose::Rules`, derselbe Reauth-Weg wie
  Kalender und Kontakte). `gmail.settings.sharing` wird nicht angefordert: es
  ist ein eingeschränkter Scope. Weiterleiten geht nur an Adressen, die Gmail
  schon als bestätigt führt.
- **Ganz oder gar nicht.** Eine Regel läuft nur dann auf dem Server, wenn jede
  Bedingung und jede Aktion dort ausdrückbar ist. Sonst bleibt sie lokal und
  trägt einen `LocalReason` (Auslöser, Aktion, Bedingung, Ordner), den die UI
  als Schlüssel übersetzt. Outlook kennt weder Stern noch „eine von mehreren
  Bedingungen“ (Bedingungen sind dort UND-verknüpft) noch Weiterleiten ohne
  Kopie; Gmail braucht für Weiterleiten eine bestätigte Adresse.
- **Abgleich über die Warteschlange.** Jede Änderung an Regeln erhöht eine
  Generation und reiht `server_rules_sync` ein (eine Zeile je Generation, damit
  ein laufender Versand nicht schluckt, was danach kam). Der Lauf listet den
  Server, ordnet über die Kanonform zu, löscht Überholtes, ersetzt Geändertes
  (Gmail kennt kein Update: löschen und neu anlegen) und legt Neues an. Ein
  Anlegen, dessen Antwort verloren ging, wird beim nächsten Lauf über die
  Kanonform übernommen statt doppelt angelegt.
- **Fremde Regeln bleiben unberührt.** Was nicht von einem Link in
  `provider_rule_links` stammt, wird nur read-only gelistet, mit Markierung der
  Teile, die Satchel nicht ausdrücken kann. Outlook-Regeln, die Satchel anlegt,
  tragen das Präfix `Satchel: `.
- **Weiterleiten bleibt einmalig (ADR 0019).** `provider_rule_links.forward_*`
  hält ein möglicherweise laufendes Weiterleiten vom ersten Anlegeversuch bis
  zur bestätigten Entfernung. `server_forward_since` liest Sieve und API; die
  lokale Engine leitet nichts weiter, was der Anbieter auch weiterleiten kann.
- **Fehler sind Schlüssel.** `backend.errors.serverRules.{scopeMissing,
  remoteRejected,syncFailed,unsupported}`; ein fehlendes Recht (403) wird zum
  Banner mit „Berechtigung erteilen“.

## Bekannte Abweichungen

- Gmail wendet **alle** passenden Filter an, ohne Reihenfolge und ohne „Stopp“;
  Satchels Prioritäten gelten dort nicht.
- Gmail-Kriterien matchen Wörter, Satchels „enthält“ matcht Teilzeichenketten;
  Bedingungen mit Zeichen, die Gmail trennt, bleiben deshalb lokal.
- Fremde Regeln lassen sich nicht importieren, nur ansehen.

## Folgen

- Migration `0260_provider_server_rules` (Konto-Zustand, Links).
- Neue Kommandos `enable_api_server_rules`, `disable_api_server_rules`,
  `sync_api_server_rules`; ein Hintergrund-Worker gleicht alle sechs Stunden ab.
- Nachfolgearbeit: ManageSieve ist unverändert; Import fremder Regeln.
