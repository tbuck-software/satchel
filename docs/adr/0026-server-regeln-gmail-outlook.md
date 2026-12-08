# 0026 Server-Regeln für Gmail und Outlook über die Provider-API

Status: vorgeschlagen 2026-12-08

## Kontext

Server-seitige Regeln gab es nur über ManageSieve (ADR 0019). Gmail- und
Outlook-Konten haben keinen Sieve-Zugang, ihre Regeln liefen nur, solange
Satchel offen war. Beide Anbieter haben dafür eine API: Gmail-Filter
(`users.settings.filters`), Graph-Posteingangsregeln
(`/me/mailFolders/inbox/messageRules`).

Beide Regelmodelle sind nicht Satchels Modell: Gmail wendet alle passenden
Filter ohne Reihenfolge an, matcht Wörter statt Teilzeichenketten, `to`
schließt Bcc ein und eine Suchanfrage durchsucht die ganze Nachricht. Outlook
kennt weder Stern noch „eine von mehreren Bedingungen“. Die erste Fassung
bildete deshalb zu viel ab; diese Fassung bildet nur ab, was auf beiden Seiten
dasselbe heißt, und lässt den Nutzer jede Regel einzeln freigeben.

## Entscheidung

- **Pro Regel, nicht pro Konto.** Je Konto schaltet der Nutzer „Regeln auf dem
  Server“ ein, aber das lädt nichts hoch. Erst eine Regel mit
  `rules.run_on_server = 1` (Migration `0261`, Standard aus) wird abgeglichen.
  Der Schalter im Regel-Editor ist nur aktiv, wenn die Regel abbildbar ist;
  sonst steht dort der Grund. Zusätzliche OAuth-Rechte (`gmail.settings.basic`,
  `MailboxSettings.ReadWrite`) werden erst beim ersten Einschalten angefordert
  (`OAuthPurpose::Rules`, derselbe Reauth-Weg wie Kalender und Kontakte);
  `gmail.settings.sharing` nicht, es ist ein eingeschränkter Scope.
- **Weiterleiten läuft nie auf dem Server.** Eine Regel mit Weiterleiten-Aktion
  bleibt lokal, mit eigenem Grund (`action: forward` bzw. `forward_no_copy`).
  Damit entfallen die bestätigten Gmail-Adressen, `forward_since` und die
  Doppelzustellung, die ADR 0019 verhindert.
- **Nur ausdrückbare Bedingungen, Gmail mit Bestätigung.** Ganz oder gar nicht:
  Gmail führt nur Absender als volle Adresse aus (kein Betreff, kein `to`, kein
  Text); Outlook Absender und Empfänger mit `@`, Betreff als Teilzeichenkette,
  keinen Text, keine Oder-Verknüpfung. Zeichen ohne treue Form (`"`, `\`,
  Steuerzeichen) halten die Regel lokal; ebenso ein Absender, der wie ein
  Anzeigename aussieht. Jeder Grund ist ein `LocalReason`, den die UI als
  Schlüssel übersetzt. Gmails `from` ist auch für eine volle Adresse nie
  gleichwertig zu Satchels Teilzeichenkette (Name oder Adresse, eigene
  Wortsuche, Plus-Adressen, Schreibweise). Das lässt sich nicht weiter
  eingrenzen; deshalb bleibt die Ausführung bei Gmail möglich, aber nur mit
  Bestätigung (`useConfirm`, übersetzte Erklärung) und mit der Kennzeichnung
  „Läuft mit Gmails Abgleich“ an Regelzeile und Editor
  (`api_inexact`, `matches_on_provider_terms`). Outlook bleibt, wie es ist.
- **Reihenfolge der Verschiebungen.** Lokal gewinnt die erste Verschiebung nach
  Priorität. Planer (`remote::plan`): Eine tiefere verschiebende Regel, die mit
  einer höheren überlappen kann, bleibt lokal (`condition: overlap`), außer bei
  Outlook, wenn sie nur verschiebt: Dann bekommt die höhere
  `stopProcessingRules`, und die Reihenfolge der Regeln (`sequence`) folgt der
  lokalen Priorität und wird bei einer Prioritätsänderung neu gesetzt. Gmail
  kennt keine Reihenfolge; `negatedQuery` hilft bei exakten Absendern nicht (die
  Überlappung ist per Adresse entschieden) und wird nicht benutzt.
- **Eigentum.** Eine Regel gehört Satchel nur mit positivem Beweis: Satchel hat
  sie angelegt und die Id vom Anbieter bestätigt bekommen. Ein Anlegen, dessen
  Antwort verloren ging, wird **nie** über den Inhalt übernommen. Unmittelbar
  vor **jedem** Anlegen wird die Liste frisch und vollständig gelesen und als
  `attempt_before` gespeichert. Erscheint danach irgendeine neue Regel, wird der
  Versuch `unresolved` und bleibt es, bis der Nutzer entscheidet: „Neu anlegen“
  (`retry`, vergisst den Versuch, legt neu an, die gefundene Regel bleibt
  unberührt) oder „Nicht mehr verwalten“ (`release`). Erscheint nichts Neues,
  wird der Versuch verworfen und erneut gesendet. Eine fremde oder ungeklärte
  Regel wird nie gelöscht; die Bereinigung gilt dann nie als abgeschlossen.
- **Schreiben nur mit aktuellem Stand.** Jede Link-Zeile hat eine `revision`;
  ein Lauf schreibt oder löscht sie nur, wenn die gelesene Revision noch gilt.
  Hat der Nutzer inzwischen entschieden (z. B. `release`), bricht der Lauf ab
  und beginnt neu, die neuere Entscheidung gewinnt.
- **Abweichung.** Verglichen wird jedes verhaltensändernde Feld (`isEnabled`,
  Ausnahmen, nicht abbildbare Aktionen, `hasError`) und bei Outlook die
  bestätigte Reihenfolge (`confirmed_order`: Satchels Kopien und Regeln mit
  `stopProcessingRules` davor). Eine veränderte Kopie wird `drifted`, nie als
  aktiv gemeldet, und bleibt es bis zur Entscheidung: „Satchels Version
  wiederherstellen“ (`restore`) oder „Nicht mehr verwalten“ (`release`) über
  `resolve_api_server_rule`. Unmittelbar vor **jedem** Löschen wird die Regel
  einzeln per Id gelesen und ihr Fingerabdruck mit dem bestätigten verglichen
  (bei Graph geht zusätzlich `If-Match` mit dem Etag mit, wenn der Anbieter
  einen liefert); weicht er ab, bleibt die Regel und der Konflikt wird gemeldet.
  Bei Outlook gilt auch eine **neue** stoppende Fremdregel vor einer Kopie als
  Abweichung; die bestätigte Reihenfolge rückt dann nicht vor. Satchels eigenes
  Neu-Sequenzieren (Prioritätswechsel) schreibt sie fort.
- **Loslassen ist dauerhaft.** `release` setzt je Regel und Konto den Zustand
  `released`; dort wird nichts mehr hochgeladen. Die Marke endet nur, wenn der
  Nutzer die Regel ausdrücklich neu wählt (Schalter aus, dann an) oder die Regel
  gelöscht wird, nie durch eine Änderung des Geltungsbereichs. `run_on_server` bleibt
  dabei unberührt: es gilt je Regel für alle Konten, die Marke je Konto, und
  ein Loslassen bei Gmail soll Outlook nicht abschalten.
- **Abgleich über die Warteschlange.** Jede Änderung erhöht eine Generation und
  reiht `server_rules_sync` ein (eine Zeile je Generation). Regel-Upsert und
  Sync-Anforderung laufen in **einer** Transaktion (`upsert_rule_queued`). Der
  Lauf listet den Server, folgt Graph-Seiten bis zum Ende (oder scheitert, bevor
  Links sich ändern) und prüft jede `@odata.nextLink` gegen den Graph-Ursprung,
  bevor der Bearer-Token gesendet wird. Nach dem Lauf meldet Rust
  `server-rules:changed`; die offene Seite lädt nach, ohne Polling.
- **Status ist Wahrheit.** „Wird entfernt“ (`cleanup_pending`), bis der Anbieter
  jede Entfernung bestätigt hat; Auth- und Lösch-Fehler stehen am Konto; ein
  erneuertes Login setzt die Bereinigung fort, auch wenn der Zustand „aus“
  gewünscht ist.
- **Ingest.** Neue Mail (nach dem Cutoff), die in einem Ordner landet, in den
  die vom Anbieter **bestätigte** Kopie einer Server-Regel dieses Kontos
  (`destinations` der Link-Zeile, nicht der heutige Regeltext) ablegt, gilt für
  lokale Regeln als eingehend. Bei Gmail entscheiden **alle** Labels der Mail
  beim ersten Eintreffen, und der Auftrag wird einmal je Gmail-Nachricht
  (Konto und Gmail-Id, nicht der Message-ID-Header) festgehalten.
- **Gmail-Zustimmung.** `gmail_matching_ack_at` je Konto. Ohne sie lädt der
  Abgleich nichts zu Gmail hoch, reiht die Warteschlange für das Konto nichts
  ein und `enable_api_server_rules` lehnt ein Einschalten mit gewählten Regeln
  ab. Die Oberfläche fragt vor dem ersten Hochladen und beim Einschalten.
- **Import.** Ein importiertes Backup setzt `run_on_server` immer zurück.
- **Fremde Regeln bleiben unberührt.** Was nicht von einem Link stammt, wird nur
  gelistet. Outlook-Regeln von Satchel tragen das Präfix `Satchel: `.
- **Mock-Parität.** `crates/satchel-core/tests/fixtures/server_rule_cases.json`
  läuft gegen Rust und gegen den Mock; der Mock beendet einen Abgleich nicht
  inline, sondern meldet `syncing`, bis die Antwort kommt.

## Bekannte Abweichungen

- Gmail führt nur Absender mit voller Adresse aus; Satchels „enthält“ ist eine
  Teilzeichenkette, Gmails Filter matcht Name oder Adresse nach eigenen Regeln.
  Der Nutzer bestätigt das und sieht die Kennzeichnung an der Regel.
- Eine Verschiebung nach „Archiv“ entfernt bei Gmail nur INBOX (kein Label).
- Fremde Regeln lassen sich nicht importieren, nur ansehen.
- Im Mock kennt die offene Seite das Ende eines Abgleichs erst beim nächsten
  Laden (kein Tauri-Event).

## Folgen

- Migrationen `0260_provider_server_rules` (Konto-Zustand, Links, Versuche; noch
  nicht ausgeliefert, deshalb an Ort und Stelle geändert) und
  `0261_rule_run_on_server`.
- Kommandos `enable_api_server_rules`, `disable_api_server_rules`,
  `sync_api_server_rules`, `resolve_api_server_rule`; ein Hintergrund-Worker
  gleicht alle sechs Stunden ab.
- Nachfolgearbeit: ManageSieve ist unverändert; Import fremder Regeln.
