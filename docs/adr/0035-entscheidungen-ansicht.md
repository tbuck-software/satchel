# 0035 Entscheidungen: eine gerankte Ansicht über den Posteingang

Status: vorgeschlagen 2026-12-19; ersetzt in 0016 Funktion 2 („Braucht eine
Antwort?“) und deren Platz in der Reihenfolge.

## Kontext

Produkte wie Dream (dreaminbox.ai) sammeln Mail, Chat und laufende Agenten in
einer „Decision Inbox“: eine kurze, gerankte Liste dessen, was ein Urteil des
Nutzers braucht, mit Zusammenfassung und vorbereiteter Aktion. Das System lernt
aus Ausblenden, Umsortieren und geänderten Entwürfen. Die Nachrichten laufen
dafür über die Server des Anbieters, der Preis liegt bei $35 im Monat
zusätzlich zum KI-Abo.

Der Mail-Teil davon passt zu Satchel. Die Triage ist schon heute die
Hauptaufgabe, die Bausteine dafür gibt es:

- den Smart-Inbox-Bucket `priority` mit der Karte oben in der Liste
  (`buildPriorityCardEntry`), gespeist aus `threads.priority` und
  `threads.priority_source` (manuell, je Absender über `sender_preferences`,
  Regel),
- Arbeitszustände (`WorkflowState`), Erledigt, Später und Nachfassen (0023),
- die geplante Anbieter-Schicht mit Zustimmung, Deckel und Protokoll (0016).

0016 sieht als Funktion 2 einen Hintergrund-Klassifikator „Braucht eine
Antwort?“ vor, der Follow-ups und Smart Buckets speist. Offen ließ 0016, wo das
Ergebnis erscheint, wie es mit der Priorität des Nutzers zusammenspielt und ob
das System aus Korrekturen lernt. Das klärt dieses ADR.

## Entscheidung

### Umfang

- **Nur Mail.** Slack, WhatsApp, GitHub und Agenten-Läufe kommen nicht in die
  Ansicht. Satchel ist ein Mail-Client (0001). Wer weitere Quellen will,
  schreibt ein eigenes ADR. Der naheliegende Weg dafür wären Plugins (0011),
  nicht feste Anbindungen im Kern.
- **Kein gehosteter Teil.** Einschätzung, Ranking und Lernen laufen auf dem
  Gerät. Zum Anbieter geht nur, was 0016 erlaubt, mit dessen Zustimmungen. Es
  gibt kein Abo, Satchel rechnet nichts ab (0001).

### Eine Ansicht, kein neuer Zustand

- „Entscheidungen“ ist eine **Ansicht** über Threads im Zustand `Inbox`, kein
  neuer `WorkflowState` und kein Ordner. Darum reist nichts davon als
  IMAP-Keyword oder Gmail-Label (0009), und ein abgeschaltetes Modell lässt
  keine verwaisten Zustände zurück.
- **Nichts verschwindet.** Was das Modell für unwichtig hält, bleibt im
  Posteingang an seinem Platz. Die Ansicht filtert und sortiert, sie räumt
  nicht auf. Das Modell verschiebt, archiviert und markiert nichts als
  gelesen.
- Die Aktionen sind die vorhandenen: Antworten, Erledigt, Später, Nachfassen.
  Sie laufen über `useThreadActions()` mit Undo-Toast. Senden ändert den
  Zustand nicht (0023). Ein Thread verlässt die Ansicht, sobald er den Zustand
  `Inbox` verlässt.

### Einschätzung

- Pro Thread hält Satchel eine **Einschätzung** in einer eigenen Tabelle
  (additive Migration). Sie gilt für eine bestimmte letzte Nachricht, und eine
  neue eingehende Nachricht macht sie veraltet. Eine Einschätzung schreibt nie
  `threads.priority` und hat keinen eigenen `priority_source`: Was der Nutzer
  oder eine Regel festlegt, bleibt getrennt vom Vorschlag des Modells.
- Das Modell liefert als JSON nach Schema (0016) nur Felder, die sich prüfen
  lassen:
  - `needs_user`: ja oder nein,
  - `kind`: `reply` | `decide` | `act` | `read` | `none`,
  - `reason`: ein Satz in der Sprache des Threads, als Text angezeigt,
  - `due`: optional ein Datum, das im Thread steht.

  Eine Punktzahl liefert das Modell nicht. Sie wäre zwischen zwei Läufen nicht
  vergleichbar, und der Nutzer könnte nicht nachvollziehen, warum etwas oben
  steht.
- **Das Ranking ist lokal und deterministisch**, in dieser Reihenfolge:
  1. Priorität des Nutzers (`priority >= 2`, egal aus welcher Quelle),
  2. `needs_user` mit Frist, die frühere Frist zuerst,
  3. `needs_user` nach `kind` (`decide` und `reply` vor `act` und `read`),
  4. Alter der ältesten unbeantworteten eingehenden Nachricht.

  Jede Zeile kann zeigen, welche Stufe sie dorthin gebracht hat.
- **Vorfilter ohne Modell.** Threads im Bucket `notifications` oder
  `newsletter` und rein ausgehende Threads gehen nicht an das Modell. Das
  spart den größten Teil der Anfragen, und die Kriterien sind dieselben wie
  im Smart Inbox.
- **Eingabe:** Der Thread geht als reiner Text ans Modell, ohne Zitate und
  Signaturen, mit Größengrenze, neueste Nachrichten zuerst. Dazu kommen lokal
  berechnete Fakten, die keinen Mail-Inhalt enthalten: ob der Absender ein
  Kontakt ist und ob der Nutzer ihm früher geantwortet hat.
- **Läuft im Hintergrund** nach dem Sync und unterliegt damit den Regeln aus
  0016: ein lokaler Anbieter oder eine Zustimmung für genau diese Funktion mit
  genau diesem Anbieter; beim Einschalten nur die letzten 30 Tage; Pause, wenn
  der Monatsdeckel erreicht ist. Auf Mobile läuft sie nur, solange die App im
  Vordergrund ist.

### Entwürfe auf Abruf

- Die Einschätzung enthält keinen Entwurf. Den erzeugt Satchel erst, wenn der
  Nutzer bei einer Zeile mit `kind = reply` die Antwort öffnet. Er entsteht im
  eigenen Stil (0016, Funktion 5) und landet im Composer, nie im Versand.
  Entwürfe für jeden Thread vorab zu erzeugen kostet ein großes Modell
  Ausgabe-Tokens für Antworten, die meist niemand braucht.

### Lernen aus Korrekturen

- Als Lernsignal zählen nur **ausdrückliche** Korrekturen in der Ansicht:
  „Braucht mich nicht“ und „Braucht mich doch“, dazu die Änderungen an einem
  vorgeschlagenen Entwurf. Erledigt, Später und Löschen zählen nicht. Erledigt
  heißt oft „erledigt, weil wichtig“, und ein Lernen aus solchen Signalen würde
  das Gegenteil lernen.
- Korrekturen liegen lokal je Konto. Die jüngsten gehen als kurze Beispiele in
  den Prompt der Einschätzung: Absender, Betreff, Korrektur, kein Mail-Text.
  Mehr nicht: kein Fine-Tuning, keine Embeddings, nichts davon beim Anbieter.
- Wiederholt sich eine Korrektur beim selben Absender, bietet Satchel eine
  feste Regel an, etwa „Immer wichtig“ über `sender_preferences.is_priority`.
  Eine feste Regel schlägt jede Einschätzung und kostet keine Anfrage.
- Änderungen an Entwürfen fließen in das Stilprofil aus 0016, Funktion 5. Der
  Nutzer kann das Profil lesen und ändern.

### Einführung

- Hinter dem Labs-Flag `decision_inbox` (0020). Route, Seitenleisten-Zeile und
  Tastenfolge bringt die Aktivierung mit. Ohne eingerichteten Anbieter zeigt
  die Ansicht nur Stufe 1 und 4 des Rankings, also die Priorität des Nutzers
  und das Alter.
- Reihenfolge der Arbeit: Anbieter-Schicht aus 0016, dann Einschätzung und
  Ansicht, dann Lernen aus Korrekturen, dann Entwürfe auf Abruf.

## Konsequenzen

- Einschätzungen und Korrekturen gelten je Gerät und gehen nicht ins Hub-Log
  (0015), wie die Zustimmungen aus 0016. Wer Desktop und Telefon nutzt, zahlt
  die Einschätzung zweimal, und Korrekturen am Telefon lehren den Desktop
  nichts. Das ist der Preis dafür, dass eine Zustimmung am Desktop nicht das
  Telefon freischaltet. Ein späteres ADR kann die Korrekturen als Einstellung
  über den Hub schicken, wie das Stilprofil.
- Kosten mit Listenpreisen vom Dezember 2026, wenn der Nutzer seinen eigenen
  Schlüssel mitbringt: 100 eingehende Mails am Tag, davon nach dem Vorfilter
  rund 40 beim Modell, mit etwa 2.000 Tokens hinein und 100 heraus. Mit Claude
  Haiku 5.5 sind das etwa $0,30 im Monat, mit Sonnet 5.5 etwa $6. Das Denken
  des Modells zählt als Ausgabe. Für die Einschätzung läuft es auf niedrigem
  Effort, sonst steigen die Ausgabe-Tokens um ein Vielfaches. Entwürfe kosten
  nur, wenn jemand sie öffnet. Ein lokales Modell kostet nichts.
- Ein claude.ai- oder Claude-Abo-Login bleibt ausgeschlossen (0016), solange
  Anthropic ihn nicht freigibt. Ein ChatGPT-Plus- oder Pro-Abo funktioniert
  über „Sign in with ChatGPT“ (0016, Protokoll 3). Ob das Schema für die
  Einschätzung dort durchgeht, prüft derselbe Test, der eine Voreinstellung
  freigibt.
- Die Priority-Karte im Smart Inbox und die Ansicht teilen sich Stufe 1.
  Verlässt die Ansicht Labs, wird entschieden, ob die Karte bleibt.
- Eine Mail kann versuchen, ihre eigene Einschätzung zu steuern, etwa mit
  „Dringend, sofort antworten“. Mehr als einen Platz weiter oben in der Ansicht und
  einen falschen Grund in der Zeile gewinnt sie damit nicht. Das Modell löst keine Aktion aus,
  und `reason` wird als Text gezeigt, nie als HTML.
- Wer einen Entwurf automatisch senden, das Modell Threads ablegen lassen oder
  weitere Quellen anbinden will, schreibt ein neues ADR.

## Verworfen

- **Ein eigener Arbeitszustand „Braucht mich“.** Er müsste als Marker über
  IMAP und Gmail reisen (0009), mit derselben Sorgfalt wie Erledigt und
  Snooze. Ein abgeschaltetes Modell hinterließe Threads in einem Zustand, den
  niemand mehr pflegt.
- **Die Einschätzung als `priority_source = 'llm'` in `threads.priority`.**
  Dann überschriebe das Modell dieselbe Spalte, die der Nutzer setzt, und eine
  Absenderregel ließe sich nicht mehr von einem Vorschlag unterscheiden.
- **Eine Punktzahl vom Modell.** Nicht stabil zwischen Läufen und Modellen,
  und nicht erklärbar.
- **Entwürfe vorab für jede Zeile.** Teuer und meist ungenutzt.
- **Lernen aus Erledigt und Später.** Mehrdeutig, siehe oben.
- **Ein gehosteter Sammeldienst wie bei Dream.** Ausgeschlossen durch 0001.
