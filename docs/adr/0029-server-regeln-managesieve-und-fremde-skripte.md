# 0029 Server-Regeln für IMAP über ManageSieve, fremde Skripte sichtbar

Status: vorgeschlagen 2026-12-08

## Kontext

IMAP-Konten, deren Server ManageSieve anbietet (RFC 5804; Dovecot/Pigeonhole,
Fastmail, mailbox.org, Posteo), führen Regeln und Abwesenheitsnotiz als
Sieve-Skript auf dem Server aus. ADR 0019 beschreibt nur Verschieben und
Weiterleiten, ADR 0026 nur Gmail und Outlook und lässt ManageSieve „unverändert“.
Was für ManageSieve insgesamt gilt, stand nirgends, und die eigenen Skripte des
Nutzers waren in Satchel nicht zu sehen.

## Entscheidung

- **Finden.** „Server prüfen“ probiert den eingetragenen Server; ohne Eintrag,
  was Autoconfig für genau den IMAP-Host nennt, dann diesen Host auf 4190.
  Ungefragt bekommt nur der IMAP-Host selbst das Passwort. Jeder andere Name,
  auch ein Nachbar derselben Domain, wird mit seinem Namen zur Zustimmung
  gezeigt: Unter gemeinsamen Suffixen kann er jemand anderem gehören. Das gilt
  auch für früher erkannte Server und nach einem Wechsel des IMAP-Hosts; den
  Server zu bestätigen, auf dem das Skript liegt, geht bei laufenden Regeln.
  Anmeldung mit den IMAP-Zugangsdaten (SASL PLAIN, sonst LOGIN), nur über TLS.
  Die Sieve-Erweiterungen werden je Konto gespeichert. Host, Port und TLS
  lassen sich im Abschnitt „Server-Regeln“ des Kontos überschreiben.
- **Ein Skript.** Satchel gehört `satchel` (und der Wrapper `satchel-main`),
  erkennbar an der ersten Zeile. Läuft ein anderes Skript, wird ohne
  ausdrückliche Wahl nichts geschrieben: mit `include` beide hintereinander,
  sonst oder auf Wunsch Satchels statt des anderen. Das andere bleibt dabei
  unverändert auf dem Server (eine zusätzliche Kopie braucht es nicht) und wird
  beim Ausschalten wieder aktiv.
- **Direkt vor jedem Umschalten** liest Satchel das aktive Skript erneut. Hat
  inzwischen jemand ein anderes aktiviert (Webmail), bleibt es, und Satchel
  fragt neu. ManageSieve kennt kein bedingtes SETACTIVE: Ein Wechsel genau
  zwischen Lesen und Umschalten geht trotzdem verloren.
- **Direkt vor jedem Überschreiben und Löschen** liest Satchel das Ziel
  erneut. Wurde es inzwischen geändert, angelegt oder (vor dem Schreiben)
  gelöscht, bricht der Lauf ab. Auch PUTSCRIPT und DELETESCRIPT sind nicht
  bedingt: Eine Änderung genau zwischen Lesen und Befehl geht verloren.
- **Der Wrapper gehört Satchel nur unverändert**: erste Zeile und genau die
  beiden `include`, Kommentare und Zeilenenden ausgenommen. Ein bearbeiteter
  Wrapper wird weder überschrieben noch gelöscht; ist er aktiv und bindet
  `satchel` ein, bleibt auch dieses, und Senden wie Ausschalten melden den
  belegten Namen. Beim Ausschalten wird aktiv, was der aktive Wrapper **jetzt**
  einbindet (ein anderes Gerät kann es gewechselt haben); der gemerkte
  Vorgänger gilt nur, wenn `satchel` selbst aktiv ist.
- **Nur der Nutzer schaltet ein.** Hintergrund-Läufe (Regeln geändert, neuer
  Versuch, veraltetes Skript) prüfen erst unter der Sperre, ob das Konto sie
  noch will, und setzen „ein“ nie selbst.
- **Nur Ausdrückbares.** Bedingungen Absender, Empfänger, Betreff; Aktionen
  gelesen, Stern, Verschieben, Weiterleiten. Eine Regel geht ganz oder gar nicht
  auf den Server, der Grund steht wie bei Gmail und Outlook an der Regel.
  Satchels Regeln kennen weder Größe noch Löschen noch „hier aufhören“, deshalb
  erzeugt der Compiler weder `size` noch `discard` noch `stop`.
  Eine Bedingung mit NUL oder Zeilenumbruch bleibt lokal: Umschreiben träfe
  mehr Mail als die Regel.
- **Eigener Zustand statt der API-Tabellen.** ManageSieve nutzt nicht die
  Link-Zeilen mit Revision aus ADR 0026 (`provider_rule_links`): Es gibt keine
  Regel je Server-Kopie, sondern ein Skript, das als Ganzes geschrieben und
  zurückgelesen wird (`managesieve_accounts`, Hash des bestätigten Skripts).
  Eine Sperre serialisiert Prüfen, Senden und Ausschalten; eine Entscheidung
  des Nutzers kann also keinen laufenden Abgleich überholen. Gemeinsam sind
  Übersicht, Regel-Kennzeichnung und die Gründe fürs Lokalbleiben.
- **Ohne Schalter je Regel.** Anders als bei Gmail und Outlook
  (`run_on_server`) gilt „Server-Regeln“ je Konto für alle ausdrückbaren
  Regeln: Sieve bildet Satchels Reihenfolge und Teilzeichenketten treu ab.
- **Fremde Skripte werden gezeigt, nie geändert.** Jede Sitzung, die ohnehin
  offen ist (Prüfen, Senden, Rücklesen, Ausschalten), listet danach die Skripte,
  die nicht Satchels sind (`foreign_scripts`, Migration `0282`): alle Namen,
  den Inhalt von höchstens 20, je 16 KiB, in fünf Sekunden. „Läuft nach
  Satchels“ steht nur da, wenn Satchels Wrapper aktiv war und das Skript
  einbindet; sonst heißt es „Nicht aktiv“, denn ein aktives Skript kann ein
  anderes einbinden. Das ist nur Anzeige und
  ändert nie das Ergebnis der Sitzung. Scheitert schon das Auflisten, bleibt die
  gespeicherte Liste; ein nicht gelesenes Skript steht nur mit Namen da,
  auch unter Satchels Namen.

## Folgen

- Der Skripttext fremder Filter liegt in der lokalen Datenbank.
- Die Liste ist so alt wie die letzte Sitzung.
- Import fremder Skripte in Satchel-Regeln gibt es nicht.
