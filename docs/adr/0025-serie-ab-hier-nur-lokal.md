# 0025 „Dieser und die folgenden“ nur in lokalen Kalendern

Status: angenommen 2026-12-08

## Kontext

Beim Bearbeiten oder Löschen eines Serientermins bietet der Kalender
„Dieser Termin“, „Dieser und die folgenden“ und „Alle Termine“. Bei einem
entfernten Kalender (CalDAV, Google, Graph) heißt „dieser und die folgenden“:
die alte Serie endet vor dem Termin, eine neue Serie führt ab dort weiter. Das
sind zwei Schreibvorgänge auf einem Server, der keine Transaktion kennt.

Die Prüfung dieser Funktion fand an derselben Stelle immer neue Fehler: eine
verlorene Antwort räumte die Fortsetzung samt zukünftiger Termine wieder ab,
ein Absturz zwischen den beiden Schreibvorgängen ließ zwei lebende Serien
zurück, Gäste, Antworten, Erinnerungen und Ausnahmen gingen bei Google und
Graph verloren, nummerierte Serien liefen bei Google über 2500 Instanzen
hinaus, und Zeitzonen und Sommerzeit verschoben die Grenze.

## Entscheidung

Entfernte Kalender bieten nur „Dieser Termin“ und „Alle Termine“. „Dieser und
die folgenden“ bleibt in lokalen Kalendern, wo beide Hälften in einer
SQLite-Transaktion landen.

- Die Oberfläche zeigt die Option für entfernte Termine nicht.
- Das Backend lehnt `following` für entfernte Termine mit dem Schlüssel
  `backend.errors.calendarFollowingRemoteUnsupported` ab, nie stillschweigend,
  und bevor irgendein Server angesprochen wird.
- Der Code für die entfernte Teilung (stabile Fortsetzungs-Identität, Google-
  Instanzzähler, Graph-`transactionId` je Teilung) entfällt.

## Folgen und Wiedervorlage

Wer „ab hier“ für entfernte Kalender will, braucht eine **persistierte,
abgleichbare Zwei-Phasen-Operation je Anbieter**: eine Zeile für die Teilung
(Absicht, Grenze, Zielkennungen) wird vor dem ersten Schreiben gespeichert, jede
Phase ist wiederholbar, ein Neustart nimmt die Operation wieder auf, und ein
Abgleich gegen den Server entscheidet, ob Phase eins oder zwei schon galt, statt
etwas zu löschen. Erst dann sind Wiederholung, Absturz und verlorene Antwort
beherrschbar. Das ist ein eigenes Vorhaben, kein Nebenbei im Kalenderpaket.
