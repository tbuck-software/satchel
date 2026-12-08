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

Was passiert ist, entscheidet der Server, nicht die Antwort auf das Schreiben:

- Die alte Serie wird **nur beendet, solange die neue dort sichtbar ist**.
- Die neue Serie wird **nur entfernt, solange die alte dort ungekürzt ist**.
  Ist die alte gelöscht, bleibt die neue als möglicherweise einzige Kopie.

Eine verlorene Antwort kann deshalb höchstens eine Wiederholung kosten. Lehnt
der Server Phase 2 ab (jemand hat die Serie geändert, fehlendes Recht), wird die
neue Serie wieder entfernt. Geschah das im Hintergrund, meldet der Kalender den
zurückgenommenen Titel einmal. Ist der Ausgang offen, sagt die Oberfläche das
und nicht „fehlgeschlagen“.

### Je Anbieter

| | Identität der neuen Serie | Schutz der alten | Ende der alten |
|---|---|---|---|
| CalDAV | selbst gewählte UID, `If-None-Match: *` | `If-Match` | `RRULE` mit `UNTIL` |
| Google | selbst gewählte Event-ID | `If-Match` mit dem etag | `RRULE` mit `UNTIL` |
| Graph | `transactionId` und eine erweiterte Eigenschaft als Nachweis | `changeKey` direkt vor dem Schreiben | `recurrence.range.endDate` |

Eine vorgefundene Serie wird nur übernommen, wenn sie die selbst gewählte
Kennung trägt. `COUNT` bzw. `numberOfOccurrences` zählt die schon gelaufenen
Termine ab, ausgefallene eingeschlossen. `UNTIL` liegt eine Sekunde vor dem
Schnitt in UTC, bei ganztägigen Serien am Vortag. Verschobene Zeiten folgen der
Wanduhr der Serienzeitzone, damit die Sommerzeit nichts verrückt.

## Folgen und Grenzen

- Gäste bekommen bei Graph für die neue Serie eine neue Einladung, ihre
  Antworten beginnen von vorn; Google übernimmt die Antworten.
- Graph kennt kein `If-Match`: zwischen `changeKey`-Prüfung und Schreiben bleibt
  eine kurze Lücke. Exchange kann beim Kürzen Ausnahmen davor zurücksetzen; sie
  werden vorher notiert und wiederhergestellt.
- Ein neues Datum wird abgelehnt, wenn die Regel es nicht ausdrücken kann
  („jeden zweiten Dienstag“, mehrere Wochentage bei mehrwöchigem Abstand).
- Zeiten einer CalDAV-Serie mit fremder `VTIMEZONE` oder schwebender Zeit lassen
  sich nicht verschieben.
- Eine Ausnahme, die ihre eigene Zeit hat, behält sie.
- Nur wer die Serie organisiert, kann sie teilen.
