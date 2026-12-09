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
- **Auch das Aufräumen nach dem Kürzen** (Ausnahmen der alten Serie entfernen,
  Graph-Ausnahmen wiederherstellen) beginnt erst, wenn die alte Serie erneut
  gelesen wurde und **genau so gekürzt ist, wie geplant**: eigene Kennung und
  der geplante Endpunkt. Eine anders gekürzte, ungekürzte oder fehlende alte
  Serie führt zu „Aufmerksamkeit“.
- Ein Zurücknehmen, bei dem **beide Hälften fehlen**, ist nicht „zurückgenommen“,
  sondern „Aufmerksamkeit“.
- Ohne Version gibt es keinen Beweis: Fehlt dem Server die Version (Google
  `etag`, Graph `changeKey` bzw. `@odata.etag`, CalDAV ETag), wird gar nicht
  erst geteilt; fehlt sie später bei einer Gegenprobe, gilt die Hälfte nicht als
  unverändert. Eine CalDAV-Serie ohne ETag gilt nur dann als noch deckend, wenn
  Beginn und Regel unverändert sind.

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
wenn sie die selbst gewählte Kennung trägt und **alles Bearbeitbare** dem
Gesendeten entspricht: Zeit, Titel, Beschreibung bzw. Text, Ort, Gäste,
Erinnerungen, Regel und die schon vorhandenen Ausnahmen. Jede Abweichung heißt
„Aufmerksamkeit“, nie „übernehmen und später löschen“.
Ausnahmen werden bei Google nur mit `If-Match` geändert und entfernt; eine
inzwischen geänderte wird neu übertragen, bevor die alte verschwindet. Der
gewählte Termin bekommt genau die eingegebenen Zeiten, auch wenn er vorher
einzeln verschoben war.

Google überträgt eine Ausnahme nur als abgestimmten Stand: Soll der Termin der
neuen Serie sagen, was die Ausnahme sagte, werden auch Felder ausdrücklich
gesetzt, die dort sonst nur geerbt wären (Titel, Gäste, Erinnerungen). Als
„übertragen“ gilt sie erst, wenn der Termin der neuen Serie nachgelesen wurde
und das Gewollte sagt; sonst bleibt die alte Ausnahme stehen und die Zeile hält
an.

Graph liest die Ausnahmen mit `$expand=exceptionOccurrences` samt
`originalStart`. Beim Kürzen trägt das PATCH `If-Match` mit dem
`@odata.etag`; ein 412 ist „Aufmerksamkeit“ (neue Serie bleibt stehen). Von
Exchange zurückgesetzte frühere Ausnahmen werden wiederhergestellt und danach
nachgelesen: weicht ein gespeicherter Wert vom Notierten ab, bleibt die
Journalzeile mit den Wiederherstellungsdaten stehen.

`COUNT` bzw. `numberOfOccurrences` zählt die schon gelaufenen Termine ab,
ausgefallene eingeschlossen. `UNTIL` liegt eine Sekunde vor dem Schnitt, in UTC,
bei schwebendem `DTSTART` schwebend, bei ganztägigen Serien am Vortag. Der
Schnitttag einer Graph-Serie folgt ihrer `recurrenceTimeZone`. Verschobene
Zeiten folgen der Wanduhr der Serienzeitzone, damit die Sommerzeit nichts
verrückt.

## Folgen und Grenzen

- Gäste bekommen bei Graph für die neue Serie eine neue Einladung, ihre
  Antworten beginnen von vorn; Google übernimmt die Antworten.
- **Ungeprüft:** Ob Graph `If-Match` auf `PATCH` und `DELETE` eines Termins
  tatsächlich durchsetzt, ließ sich ohne Konto nicht prüfen. Satchel schickt den
  Header mit dem `@odata.etag` und behandelt 412 als „Aufmerksamkeit“, verlässt
  sich aber nicht darauf: davor bleibt die `changeKey`-Prüfung, dazwischen eine
  kurze Lücke. Offener Punkt für den Eigentümer (wie beim Löschen von
  Nachrichten). Exchange kann beim Kürzen Ausnahmen davor zurücksetzen; sie
  werden vorher notiert und wiederhergestellt.
- Auch eine harmlose Änderung an der neuen Serie (eine Zusage eines Gasts)
  verhindert das automatische Zurücknehmen und führt zu „Aufmerksamkeit“.
- Eine angehaltene Änderung lässt sich nicht neu anstoßen; man prüft den
  Kalender, entsperrt und ändert erneut.
- Zwei Geräte können gleichzeitig je eine neue Serie anlegen. Es kürzt nur eins,
  das andere hält an; die überzählige Serie entfernt der Nutzer.
- Ein neues Datum wird abgelehnt, wenn die Regel es nicht ausdrücken kann
  („jeden zweiten Dienstag“, mehrere Wochentage bei mehrwöchigem Abstand).
- Eine CalDAV-Serie, deren `VTIMEZONE` einen IANA-Namen anders definiert, wird
  nicht geteilt. Eine fremde Definition gilt nur, wenn sie über den ganzen
  Zeitraum der Serie (bis fünf Jahre nach dem Schnitt) an jeder verwendeten
  Wanduhrzeit dieselbe Verschiebung liefert wie die Zeitzonendatenbank; was sich
  nicht nachvollziehen lässt oder mehr als 20 000 Tage prüfen müsste, wird
  abgelehnt. Zeiten einer Serie mit fremder `VTIMEZONE` oder schwebender Zeit
  lassen sich nicht verschieben.
- Ein `COUNT`, dessen Schnitt jenseits von 200 000 Tagen liegt, wird abgelehnt,
  bei CalDAV wie bei Graph.
- Die Liste unfertiger Teilungen nennt je Hälfte Kalender, Schnittdatum und die
  Zeit der letzten Prüfung („zuletzt geprüft“). Ausgeblendete Zeilen bleiben
  abrufbar („Ausgeblendete zeigen“).
- Eine Ausnahme, die ihre eigene Zeit hat, behält sie (außer dem gewählten
  Termin, wenn seine Zeit geändert wurde).
- Der Sync legt ganztägige Graph-Termine in Zonen jenseits von UTC+12 einen Tag
  früher ab. Der Schnitt ist davon nicht betroffen.
- Nur wer die Serie organisiert, kann sie teilen.
