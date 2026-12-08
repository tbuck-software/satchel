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
- **Nur gleiche Semantik.** Ganz oder gar nicht, und nur wo beide Seiten
  dasselbe matchen: Gmail führt nur Absender als volle Adresse aus (kein
  Betreff, kein `to`, kein Text); Outlook Absender und Empfänger mit `@`,
  Betreff als Teilzeichenkette, keinen Text, keine Oder-Verknüpfung. Zeichen
  ohne treue Form (`"`, `\`, Steuerzeichen) halten die Regel lokal. Jeder
  Grund ist ein `LocalReason`, den die UI als Schlüssel übersetzt.
- **Reihenfolge der Verschiebungen.** Lokal gewinnt die erste Verschiebung nach
  Priorität. Planer (`remote::plan`): Eine tiefere verschiebende Regel, die mit
  einer höheren überlappen kann, bleibt lokal (`condition: overlap`), außer bei
  Outlook, wenn sie nur verschiebt: Dann bekommt die höhere
  `stopProcessingRules`, und die Reihenfolge der Regeln (`sequence`) folgt der
  lokalen Priorität und wird bei einer Prioritätsänderung neu gesetzt. Gmail
  kennt keine Reihenfolge; `negatedQuery` hilft bei exakten Absendern nicht (die
  Überlappung ist per Adresse entschieden) und wird nicht benutzt.
- **Eigentum.** Eine Regel gehört Satchel nur, wenn Satchel sie angelegt hat
  oder genau eine **neue** Id nach einem verlorenen Anlegen passt: vor jedem
  Versuch steht die Liste der entfernten Ids (`attempt_before`) neben der
  gesendeten Kanonform (`attempt_canonical`). Vorher Vorhandenes und mehrdeutige
  Treffer bleiben fremd und read-only; eine fremde Regel wird nie gelöscht. Ein
  Ausschalten nach verlorenem Anlegen löst zuerst den Versuch auf, sonst steht
  `unresolved` mit Aktion „Nicht mehr verwalten“ da – der Link verschwindet nie
  stillschweigend.
- **Abweichung.** Verglichen wird jedes verhaltensändernde Feld (`isEnabled`,
  Ausnahmen, nicht abbildbare Aktionen, `hasError`). Eine veränderte Kopie wird
  `drifted`, nie als aktiv gemeldet, und bietet „Satchels Version
  wiederherstellen“ (`restore`) oder „Nicht mehr verwalten“ (`release`) über
  `resolve_api_server_rule`.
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
- **Ingest.** Neue Mail (nach dem Cutoff), die in einem Ordner landet, den eine
  aktive, freigegebene Server-Regel dieses Kontos anlegt, gilt für lokale Regeln
  als eingehend: Sie schuldet den Regeln, die nur lokal laufen, ihren ersten
  Blick.
- **Fremde Regeln bleiben unberührt.** Was nicht von einem Link stammt, wird nur
  gelistet. Outlook-Regeln von Satchel tragen das Präfix `Satchel: `.
- **Mock-Parität.** `crates/satchel-core/tests/fixtures/server_rule_cases.json`
  läuft gegen Rust und gegen den Mock; der Mock beendet einen Abgleich nicht
  inline, sondern meldet `syncing`, bis die Antwort kommt.

## Bekannte Abweichungen

- Gmail führt nur Absender mit voller Adresse aus; Satchels „enthält“ ist eine
  Teilzeichenkette, Gmails Filter matcht die Adresse exakt.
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
