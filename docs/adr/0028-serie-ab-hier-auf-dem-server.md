# 0028 „Dieser und die folgenden“ auch auf dem Server

Status: angenommen 2026-12-08. Ersetzt 0027.

## Kontext

0027 hat „dieser und die folgenden“ auf lokale Kalender beschränkt, weil die
Teilung einer Serie auf einem Server aus zwei Schreibvorgängen ohne Transaktion
besteht, und als Bedingung für die Rückkehr eine persistierte, abgleichbare
Zwei-Phasen-Operation je Anbieter genannt. Diese gibt es jetzt.

## Entscheidung

CalDAV, Google und Microsoft Graph teilen eine Serie in zwei Phasen:

1. Die neue Serie ab dem gewählten Termin anlegen, mit der Änderung, den
   Ausnahmen ab dem Schnitt, Erinnerungen und Gästen.
2. Die alte Serie davor beenden; ihre Ausnahmen ab dem Schnitt entfallen.

Löschen ist Phase 2 allein. Lokale Kalender schreiben weiter beide Hälften in
einer SQLite-Transaktion. Ein Schnitt am ersten Termin ist „alle Termine“.

### Journal

Vor dem ersten Schreiben steht eine Zeile in `calendar_series_splits`: Absicht,
Zielkennungen, Version der alten Serie, Zustand
(`planned` → `created` → `truncated`, sonst `reverting` → `reverted`). Jeder
Zustand wird vor dem Schreiben gespeichert, das auf ihn folgt, jede Phase ist
wiederholbar. Beim Start und jede Minute nimmt ein Worker offene Zeilen wieder
auf, mit wachsendem Abstand. Wer vorher dieselbe Serie anfasst, bringt die
Teilung zuerst zu Ende.

Was passiert ist, entscheidet der Server, nicht die Antwort auf das Schreiben.
Ist sein Zustand nicht bewiesen, wird weder „erledigt“ noch „zurückgenommen“
gemeldet, nichts gelöscht und nichts blind wiederholt:

- Die alte Serie wird **nur beendet, solange die neue so dort steht, wie sie
  geschrieben wurde**.
- Die neue Serie wird **nur entfernt, solange die alte den Rest noch abdeckt**
  (Beginn und Regel unverändert) **und die neue unverändert die eigene ist**,
  mit `If-Match`, wo es das gibt.
- „Erledigt“ und „zurückgenommen“ gelten erst, nachdem beide Hälften
  nachgelesen sind.

Lehnt der Server Phase 2 ab (jemand hat die Serie geändert, fehlendes Recht),
wird die neue Serie unter diesen Bedingungen wieder entfernt. Geschah das im
Hintergrund, meldet der Kalender den zurückgenommenen Titel einmal. Ist der
Ausgang offen, sagt die Oberfläche das und nicht „fehlgeschlagen“.

### Operationskennung

Das Beenden schreibt die Kennung der Operation mit auf die alte Serie: CalDAV
als `X-SATCHEL-SPLIT`, Google als private `extendedProperties.satchelSplit`,
Graph als `singleValueExtendedProperties`. Eine gekürzte Serie ohne die eigene
Kennung hat jemand anders gekürzt, etwa ein zweites Gerät. Dann gibt es
womöglich zwei Fortsetzungen, und Satchel entfernt keine davon.

### Braucht Aufmerksamkeit

Eine Zeile hält an (`halted = 'attention'`), wenn

- Lesen, Aufräumen oder Zurücknehmen abgelehnt wird (403 und Ähnliches),
- die alte Serie von jemand anderem gekürzt oder trotz neuer Serie gelöscht ist,
- die neue Serie geändert wurde und deshalb weder als Nachweis taugt noch
  entfernt werden darf,
- vom Kürzen zurückgesetzte Ausnahmen sich nicht wiederherstellen lassen.

Schritt und Wiederherstellungsdaten bleiben erhalten, der Worker lässt die Zeile
liegen, die Serie bleibt gesperrt. Die Sperre gilt je Kalender für die alte und
die neue Serie (bei Graph über `seriesMasterId`). Ein Schreiben, das an ihr
scheitert, wird nicht gespeichert: die Meldung sagt das und der Entwurf bleibt
offen.

### Nicht weiter versuchen

Der Kalender zeigt jede unfertige Änderung mit dem zuletzt gesehenen Stand
beider Hälften (alte Serie gekürzt? neue vorhanden? unbekannt). „Nicht weiter
versuchen“ bzw. „Serie entsperren“ beendet die Wiederholungen und gibt die
Serie frei, schreibt nichts auf den Server und behält die Journalzeile
(`stopped`); „Ausblenden“ nimmt sie danach aus der Ansicht (`dismissed`).

### Je Anbieter

| | Identität der neuen Serie | Schutz der alten | Ende der alten |
|---|---|---|---|
| CalDAV | selbst gewählte UID, `If-None-Match: *` | `If-Match` | `RRULE` mit `UNTIL` |
| Google | selbst gewählte Event-ID | `If-Match` mit dem etag | `RRULE` mit `UNTIL` |
| Graph | `transactionId` und eine erweiterte Eigenschaft als Nachweis | `changeKey` direkt vor dem Schreiben | `recurrence.range.endDate` |

Als „unverändert“ gilt die neue Serie mit der nach dem Schreiben gemerkten
Version (CalDAV ETag, Google etag samt Ausnahmen, Graph `changeKey` samt
Ausnahmen). Blieb die Antwort aus, wird eine vorgefundene Serie nur übernommen,
wenn sie die selbst gewählte Kennung trägt und dasselbe sagt wie das Gesendete.
Ausnahmen werden bei Google nur mit `If-Match` geändert und entfernt; eine
inzwischen geänderte wird neu übertragen, bevor die alte verschwindet. Der
gewählte Termin bekommt genau die eingegebenen Zeiten, auch wenn er vorher
einzeln verschoben war.

`COUNT` bzw. `numberOfOccurrences` zählt die schon gelaufenen Termine ab,
ausgefallene eingeschlossen. `UNTIL` liegt eine Sekunde vor dem Schnitt, in UTC,
bei schwebendem `DTSTART` schwebend, bei ganztägigen Serien am Vortag. Der
Schnitttag einer Graph-Serie folgt ihrer `recurrenceTimeZone`. Verschobene
Zeiten folgen der Wanduhr der Serienzeitzone, damit die Sommerzeit nichts
verrückt.

## Folgen und Grenzen

- Gäste bekommen bei Graph für die neue Serie eine neue Einladung, ihre
  Antworten beginnen von vorn; Google übernimmt die Antworten.
- Graph kennt kein `If-Match`: zwischen `changeKey`-Prüfung und Schreiben bzw.
  Löschen bleibt eine kurze Lücke. Exchange kann beim Kürzen Ausnahmen davor
  zurücksetzen; sie werden vorher notiert und wiederhergestellt.
- Auch eine harmlose Änderung an der neuen Serie (eine Zusage eines Gasts)
  verhindert das automatische Zurücknehmen und führt zu „Aufmerksamkeit“.
- Eine angehaltene Änderung lässt sich nicht neu anstoßen; man prüft den
  Kalender, entsperrt und ändert erneut.
- Zwei Geräte können gleichzeitig je eine neue Serie anlegen. Es kürzt nur eins,
  das andere hält an; die überzählige Serie entfernt der Nutzer.
- Ein neues Datum wird abgelehnt, wenn die Regel es nicht ausdrücken kann
  („jeden zweiten Dienstag“, mehrere Wochentage bei mehrwöchigem Abstand).
- Eine CalDAV-Serie, deren `VTIMEZONE` einen IANA-Namen anders definiert, wird
  nicht geteilt. Zeiten einer Serie mit fremder `VTIMEZONE` oder schwebender
  Zeit lassen sich nicht verschieben.
- Ein `COUNT`, dessen Schnitt jenseits von 200 000 Tagen liegt, wird abgelehnt.
- Eine Ausnahme, die ihre eigene Zeit hat, behält sie (außer dem gewählten
  Termin, wenn seine Zeit geändert wurde).
- Der Sync legt ganztägige Graph-Termine in Zonen jenseits von UTC+12 einen Tag
  früher ab. Der Schnitt ist davon nicht betroffen.
- Nur wer die Serie organisiert, kann sie teilen.
