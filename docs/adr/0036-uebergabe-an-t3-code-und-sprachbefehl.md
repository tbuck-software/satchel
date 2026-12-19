# 0036 Übergabe an T3 Code und Sprachbefehl mit gehaltener Leertaste

Status: vorgeschlagen 2026-12-19

## Kontext

Ein Teil der Mail ist Arbeit an einem Software-Projekt: Ein Kunde meldet einen
Fehler, fragt nach einer Änderung oder schickt Material zu einem laufenden
Thema. Heute kopiert man den Text von Hand in einen Coding-Agenten und sucht
dort das Projekt heraus.

T3 Code nimmt Aufträge von außen auf drei Wegen an (Doku des Projekts,
`docs/user/`):

- **Prompt-Links** (`prompt-links.md`). `t3code://new?prompt=…&repo=owner/name`
  öffnet einen Entwurf im zuletzt benutzten Projekt zu diesem Repository. Der
  Text darf höchstens 8.000 Zeichen lang sein. Ein Link sendet nie selbst und
  ändert weder Rechte-Modus, Branch noch Worktree. Dasselbe gibt es als
  `https://app.t3.codes/new?…`, das über die Webseite von T3 geht.
- **MCP** (`outside-agents.md`) mit OAuth-Anmeldung, Projekten und Threads zum
  Lesen und `t3_thread_launch` zum Starten.
- **CLI** `t3 thread start <pfad> "<prompt>"` auf dem Rechner, auf dem der
  T3-Server läuft. Der Thread startet sofort.

T3 Code führt den Agenten mit den Anmeldungen aus, die der Nutzer dort selbst
eingerichtet hat, etwa Claude Code oder Codex mit eigenem Abo. Satchel bietet
damit keinen fremden Login an, was 0016 ausschließt. Der Nutzer reicht Text an
sein eigenes Werkzeug weiter.

Die Leertaste öffnet heute bei kurzem Druck die Vorschau eines Anhangs
(`previewAttachment` in `src/config/keybindingMap.ts`).

## Entscheidung

### Übergabe per Prompt-Link

- Satchel übergibt einen Thread an T3 Code **nur über
  `t3code://new?prompt=…&repo=…`**. T3 Code öffnet einen Entwurf, der Nutzer
  liest ihn und sendet ihn selbst. Damit gilt auch hier die Regel aus 0016,
  dass eine Antwort des Modells nie selbst etwas auslöst. Bei der Übergabe ist
  nicht einmal ein Modell beteiligt.
- Der Link geht ans Betriebssystem, nicht an eine Webseite. Bis der Nutzer in
  T3 Code auf Senden drückt, verlässt nichts das Gerät. Danach geht der Text an
  den Agenten-Anbieter, den der Nutzer in T3 Code gewählt hat.
- **Inhalt des Entwurfs**, zusammen höchstens 8.000 Zeichen:
  1. die Anweisung des Nutzers, getippt oder gesprochen,
  2. Betreff, Beteiligte und Datum,
  3. die Nachrichten als reiner Text, neueste zuerst, ohne Zitate und
     Signaturen. Sie stehen in einem Block, den der Prompt ausdrücklich als
     fremden, nicht vertrauenswürdigen Inhalt kennzeichnet. Passt nicht alles
     hinein, fallen die ältesten Nachrichten weg, und der Entwurf sagt das.
  4. die Namen der Anhänge, nicht ihr Inhalt,
  5. die Thread-ID und der Hinweis, dass der ganze Thread über die
     `v_*`-Views lesbar ist (`docs/DB_READ_ACCESS.md`). Das gilt nur, wenn der
     Agent auf demselben Rechner läuft.
- Der Nutzer sieht vor dem Öffnen eine Vorschau mit Projekt und Anweisung und
  bestätigt mit Enter.
- **Andere Ziele** mit derselben Form, also ein lokales Schema, das nur einen
  Entwurf öffnet, können als Voreinstellung dazukommen, ohne neues ADR. Kandidaten
  sind die Codex-App und Claude Code. T3 Code ist das erste Ziel.

### Projekte und ihre Zuordnung

- Satchel führt eine eigene Liste von **Übergabe-Projekten**, je Gerät: Name,
  Repository (`owner/name` oder URL) und eine kurze Beschreibung. Ein Projekt
  ohne Repository bekommt einen Entwurf ohne `repo`, und der Nutzer wählt das
  Projekt dann in T3 Code.
- Ein Projekt kann mit **Themen** (Topics), **Kontakten** und **Domains**
  verknüpft sein. Satchel bestimmt das Projekt in dieser Reihenfolge:
  1. ein ausgesprochener oder getippter Projektname, lokal gegen die Liste
     geprüft,
  2. ein Thema des Threads, das mit einem Projekt verknüpft ist,
  3. eine Adresse oder Domain der Beteiligten, die mit einem Projekt verknüpft
     ist,
  4. ein Vorschlag des Modells. Dafür gehen Betreff, Domains der Beteiligten
     und die Projektliste mit Beschreibungen an den Anbieter aus 0016, kein
     Mail-Text. Das ist eine Funktion auf Abruf, mit eigener Zustimmung beim
     ersten Mal.
- Jede bestätigte Übergabe bietet an, die Domain oder den Kontakt mit dem
  Projekt zu verknüpfen. So wird Stufe 3 mit der Zeit besser, und das Modell
  wird seltener gebraucht. Gelernt wird nur, was der Nutzer bestätigt.
- Satchel liest keine internen Dateien von T3 Code. Wenn die Projektliste
  später aus T3 Code kommen soll, dann nur lesend über dessen MCP-Schnittstelle,
  und das braucht ein eigenes ADR.

### Sprachbefehl mit gehaltener Leertaste

- In Liste, Reader und der Ansicht „Entscheidungen“ (0035) **startet ein
  langes Halten der Leertaste die Aufnahme**, Loslassen beendet sie. Ein kurzer
  Druck öffnet weiter die Anhangsvorschau. Die Schwelle liegt bei etwa 300 ms
  und ist eine Konstante. In Textfeldern und im Composer bleibt die Leertaste
  ein Leerzeichen.
- **Die Sprache wird nur auf dem Gerät erkannt**: Apple Speech auf macOS und
  iOS, die Spracherkennung auf dem Gerät bei Android. Ein Cloud-Dienst für
  Spracherkennung gehört nicht dazu. Audio wird nicht gespeichert. Ist auf dem
  Gerät keine Erkennung verfügbar, bleibt die Taste stumm, und ein Hinweis nennt
  den Grund.
- Aus dem Text wird ein **Befehl aus einer festen Liste**: übergeben (Projekt,
  Anweisung), Antwortentwurf (Anweisung), Erledigt, Später (Zeitpunkt),
  Nachfassen (Zeitpunkt), Thema zuordnen. Die Auslegung macht das Modell aus
  0016 als JSON nach Schema. Es bekommt dafür den gesprochenen Text, Betreff,
  Beteiligte und die Namen von Projekten und Themen, keinen Mail-Text. Zeigt
  das Modell auf ein Thema oder Projekt, das es nicht gibt, wird die Antwort
  verworfen.
- **Jeder Befehl wird erst gezeigt und dann ausgeführt.** Eine Zeile wie „An
  Satchel übergeben: ‚Fehler beim Anhang-Download nachstellen‘“ wartet auf
  Enter, Esc verwirft sie. Ausgeführt wird über dieselben Wege wie per Taste,
  Thread-Aktionen also über `useThreadActions()` mit Undo.
- Ohne eingerichteten Anbieter wird der Text zur Anweisung im
  Übergabe-Dialog, und das Projekt wählt der Nutzer selbst.

### Einführung

- Zwei Labs-Flags (0020): `t3_handoff` für Übergabe und Projektliste,
  `voice_commands` für die Leertaste. Die Übergabe funktioniert auch ohne
  Sprache, über die Befehlspalette und eine eigene Taste.
- Die Übergabe braucht die Anbieter-Schicht aus 0016 nicht; nur Stufe 4 der
  Zuordnung und die Auslegung von Sprachbefehlen nutzen sie. Die Übergabe kann
  deshalb als Erstes gebaut werden.

## Konsequenzen

- Das ist der saubere Weg, ein bestehendes Claude- oder Codex-Abo für Mail-Arbeit
  zu nutzen. Der Agent läuft in T3 Code unter dem Login des Nutzers, und Satchel
  hält kein Token und startet keinen Agenten.
- Mail-Inhalt landet bei einem Agenten, der Dateien ändern und Befehle
  ausführen kann. Eine Mail kann darin Anweisungen verstecken. Dagegen helfen
  die Kennzeichnung als fremder Inhalt, die Durchsicht des Entwurfs vor dem
  Senden und der Rechte-Modus in T3 Code, den der Link nicht ändert. Wer
  Übergaben ohne Durchsicht will, etwa per `t3_thread_launch`, schreibt ein
  neues ADR.
- Lange Threads passen nicht in 8.000 Zeichen. Ein Agent auf einem anderen
  Rechner sieht dann nur den gekürzten Text, weil er die `v_*`-Views nicht
  erreicht.
- Die Anhangsvorschau öffnet sich künftig beim Loslassen der Leertaste, nicht
  schon beim Drücken, sonst ließe sich kurz und lang nicht unterscheiden. Ist
  `previewAttachment` auf eine andere Taste umgelegt, bleibt diese unberührt.
- Die Projektliste und die Verknüpfungen gelten je Gerät, wie Zustimmungen und
  Korrekturen (0016, 0035).

## Verworfen

- **`https://app.t3.codes/new?prompt=…`.** Mail-Inhalt stünde in einer URL,
  die zuerst eine fremde Webseite lädt.
- **`t3_thread_launch` über MCP.** Der Agent liefe mit nicht vertrauenswürdigem
  Mail-Inhalt an, bevor jemand den Auftrag gelesen hat, und Satchel bräuchte
  eine OAuth-Anmeldung bei T3 Code. Später möglich, mit eigenem ADR.
- **`t3 thread start` als Unterprozess.** Startet sofort, nur auf dem Desktop,
  und widerspricht der Linie aus 0016, keine Agenten-Werkzeuge als Unterprozess
  zu starten.
- **Spracherkennung in der Cloud.** Gesprochene Anweisungen nennen Kunden und
  Projekte. Geräte, die das nicht lokal können, verzichten auf den Sprachbefehl.
- **Freie Befehle statt einer festen Liste.** Ein Modell, das beliebige Aktionen
  aus gesprochenem Text ableitet, lässt sich nicht gegen ein Schema prüfen.
