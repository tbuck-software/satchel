# 0036 Übergabe an T3 Code und Sprachbefehl mit gehaltener Leertaste

Status: vorgeschlagen 2026-12-19

## Kontext

Ein Teil der Mail ist Arbeit an einem Software-Projekt: Ein Kunde meldet einen
Fehler, fragt nach einer Änderung oder schickt Screenshots zu einem laufenden
Thema. Heute kopiert man Text und Bilder von Hand in einen Coding-Agenten und
sucht dort das Projekt heraus. Der Agent braucht den genauen Wortlaut und die
Bilder, keine Zusammenfassung.

T3 Code nimmt Aufträge von außen auf drei Wegen an (Doku des Projekts,
`docs/user/`):

- **Prompt-Links** (`prompt-links.md`, `t3code://new?prompt=…&repo=…`). Ein
  Link öffnet nur einen Entwurf, höchstens 8.000 Zeichen, ohne Bilder und ohne
  Projektliste.
- **MCP** (`outside-agents.md`). Ein Programm meldet sich per OAuth beim
  T3-Server an und bekommt Rechte von „Read only“ bis „Full access“.
  `t3_project_list` liefert die Projekte. `t3_thread_launch` startet einen
  Thread in einem Projekt oder ohne Projekt (`scratch`), mit bis zu 120.000
  Zeichen Text und bis zu acht Anhängen (Bilder bis 10 MiB, Dateien bis
  50 MiB, hochgeladen über `t3_attachment_prepare_upload`). Rechte-Modus
  (`runtimeMode`) und Plan-Modus (`interactionMode`) lassen sich je Thread
  setzen.
- **CLI** `t3 thread start` auf dem Rechner, auf dem der T3-Server läuft.

T3 Code führt den Agenten mit den Anmeldungen aus, die der Nutzer dort selbst
eingerichtet hat, etwa Claude Code oder Codex mit eigenem Abo. Satchel bietet
damit keinen fremden Login an, was 0016 ausschließt. Der Nutzer reicht seine
Mail an sein eigenes Werkzeug weiter.

Der T3-Server muss nicht auf demselben Rechner laufen wie Satchel. Die
Projektordner liegen dort, wo der Server läuft.

Die Leertaste öffnet heute bei kurzem Druck die Vorschau eines Anhangs
(`previewAttachment` in `src/config/keybindingMap.ts`).

## Entscheidung

### Verbindung zu T3 Code

- Satchel bekommt eine **Verbindung zu T3 Code** als eigene Einstellung, neben
  den Mail-Konten. Sie besteht aus der MCP-Adresse des T3-Servers
  (`https://<adresse>/mcp` oder `localhost`) und einer OAuth-Anmeldung mit
  PKCE. Das Token liegt wie Konto-Zugangsdaten verschlüsselt mit dem
  Master-Key des Profils, gilt je Gerät und geht nicht ins Hub-Log (0015).
- Satchel verlangt die Stufe „Supervised“. „Full access“ braucht es nicht und
  fragt es nicht an.
- Die Einstellung zeigt, wie die Verbindung läuft: lokal (Loopback oder ein
  bestätigtes privates Netz, wie „lokal“ in 0016), über Tailscale oder über
  T3 Connect. Bei T3 Connect geht der Auftrag über die Server von T3. Die
  Einstellung sagt das, bevor die erste Übergabe darüber läuft.
- Satchel spricht nur die Werkzeuge an, die diese Entscheidung nennt:
  `t3_project_list`, `t3_thread_launch`, `t3_attachment_prepare_upload`.

### Projekte kommen aus T3 Code

- **Satchel führt keine eigene Projektliste.** Es liest die Projekte über
  `t3_project_list`, bei jedem Öffnen des Übergabe-Dialogs neu, mit kurzem
  Cache.
- Satchel speichert nur **Verknüpfungen**: Thema (Topic), Kontakt oder Domain
  zeigen auf die ID eines T3-Projekts. Verschwindet das Projekt in T3 Code,
  gilt die Verknüpfung als offen und wird beim nächsten Treffer neu gefragt.
- Satchel bestimmt das Projekt in dieser Reihenfolge:
  1. ein ausgesprochener oder getippter Projektname, lokal gegen die
     T3-Projekte geprüft,
  2. ein Thema des Threads, das mit einem Projekt verknüpft ist,
  3. eine Adresse oder Domain der Beteiligten, die mit einem Projekt verknüpft
     ist,
  4. ein Vorschlag des Modells aus 0016. Dafür gehen Betreff, Domains der
     Beteiligten, Projektnamen und Ordnernamen an den Anbieter, kein Mail-Text.
     Das ist eine Funktion auf Abruf, mit eigener Zustimmung beim ersten Mal.
- Jede bestätigte Übergabe bietet an, die Domain oder den Kontakt mit dem
  Projekt zu verknüpfen. Gelernt wird nur, was der Nutzer bestätigt.

### Projekt, das T3 Code noch nicht kennt

- Passt kein Projekt, startet Satchel einen **Thread ohne Projekt**
  (`scratch`). Die Nachricht sagt dem Agenten, dass das Projekt noch nicht
  angelegt ist. Sie enthält alles, was beim Finden hilft: einen gesprochenen
  Pfad oder Ordnernamen, Kundenname, Domains und Repository-Adressen aus der
  Mail. Der Agent sucht auf seinem Rechner, fragt nach, bevor er ein Projekt
  anlegt, und arbeitet danach dort weiter.
- **Satchel selbst durchsucht keine Ordner.** Die Projektordner liegen auf dem
  Rechner des T3-Servers, nicht unbedingt auf dem von Satchel. Satchel liest
  außerdem nur Pfade mit Freigabe aus `read_grants` (AGENTS.md). Suchen kann
  nur der Agent dort, wo die Ordner liegen.

### Was übergeben wird

- **Genauer Wortlaut, nichts zusammengefasst.** Jede Nachricht geht mit Kopf
  (Von, An, Cc, Datum, Betreff) und vollständigem Text: der `text/plain`-Teil,
  oder der aus HTML gewonnene Text, wenn es nur HTML gibt. Signaturen bleiben
  stehen. Entfernt werden nur Zitate früherer Nachrichten, die selbst schon im
  Auftrag stehen, mit einer sichtbaren Markierung an der Stelle.
- Davor steht die Anweisung des Nutzers, getippt oder gesprochen. Die Mails
  stehen in einem Block, den der Auftrag ausdrücklich als fremden, nicht
  vertrauenswürdigen Inhalt kennzeichnet.
- **Bilder und Anhänge** gehen als Anhänge des Threads mit. In der Mail
  eingebettete Bilder (`cid:`) und Bild-Anhänge gehen als `image`, alles andere
  als `file`. Höchstens acht, in dieser Reihenfolge: Bilder der neuesten
  Nachricht, dann ältere Bilder, dann Dateien. Was nicht mitgeht, steht mit
  Namen und Größe im Auftrag.
- **Bilder, die von einem Server nachgeladen würden, lädt Satchel nicht.** Das
  wäre ein Tracking-Abruf, den die CSP im Mail-Renderer gerade verhindert.
- Passt der Thread nicht in 120.000 Zeichen, fallen die ältesten Nachrichten
  weg, und der Auftrag sagt das. Läuft der Agent auf demselben Rechner, nennt
  der Auftrag die Thread-ID und die `v_*`-Views (`docs/DB_READ_ACCESS.md`).
- Satchel liest Anhänge aus seinem eigenen Speicher. Ein Pfad vom Frontend ist
  dafür nicht nötig.

### Durchsicht und Start

- Vor dem Start zeigt Satchel den ganzen Auftrag: Projekt (oder „ohne
  Projekt“), Anweisung, den Text, der mitgeht, und die Anhänge. Enter startet,
  Esc verwirft. Ohne diese Bestätigung startet nichts.
- `t3_thread_launch` startet den Agenten sofort, anders als ein Prompt-Link.
  Deshalb startet Satchel ab Werk mit `runtimeMode: approval-required` und
  `interactionMode: plan`. Der Agent liest und plant, ändert aber nichts, bevor
  der Nutzer in T3 Code zustimmt. Die Verbindung kann diese Vorgaben ändern,
  aber nicht über die Stufe hinaus, die die Anmeldung erlaubt.
- Nach dem Start zeigt Satchel einen Link auf den neuen Thread in T3 Code. Im
  Mail-Thread bleibt ein Vermerk, wann er an welches Projekt ging.

### Sprachbefehl mit gehaltener Leertaste

- In Liste, Reader und der Ansicht „Entscheidungen“ (0035) **startet ein
  langes Halten der Leertaste die Aufnahme**, Loslassen beendet sie. Ein kurzer
  Druck öffnet weiter die Anhangsvorschau, künftig beim Loslassen. Die
  Schwelle liegt bei etwa 300 ms und ist eine Konstante. In Textfeldern und im
  Composer bleibt die Leertaste ein Leerzeichen.
- **Erkennung auf dem Desktop mit Parakeet TDT v3** über die Rust-Crate
  `transcribe-rs` (ONNX). Das Modell kann 25 europäische Sprachen, darunter
  Deutsch und Englisch, und erkennt die Sprache selbst. Handy, ebenfalls eine
  Tauri-App, nutzt denselben Weg. Das Modell lädt Satchel beim ersten Einschalten
  herunter, es kommt nicht mit dem Installer. Vorhandene Modelldateien von Handy
  oder T3 Code kann Satchel verwenden statt neu zu laden. ONNX Runtime hängt
  hinter einem Cargo-Feature, wie die Plugin-Runtime (0025), bis die Größe des
  Builds gemessen ist.
- **Auf Mobile** übernimmt die Spracherkennung des Systems auf dem Gerät.
  Parakeet auf dem Telefon ist ein späterer Schritt.
- **Hex und ähnliche Diktier-Apps funktionieren ohne Einbindung.** Sie
  schreiben in jedes fokussierte Textfeld. Die Befehlszeile von Satchel ist ein
  solches Feld. Wer Hex nutzt, öffnet die Befehlszeile und diktiert mit der
  eigenen Hex-Taste. Mit der Leertaste in Satchel lässt sich Hex nicht
  auslösen, und Hex gibt es nur für macOS. Darum ersetzt es die eingebaute
  Erkennung nicht.
- Audio verlässt das Gerät nicht und wird nicht gespeichert. Ein Cloud-Dienst
  für Spracherkennung gehört nicht dazu.
- Aus dem Text wird ein **Befehl aus einer festen Liste**: übergeben (Projekt,
  Anweisung, optional Pfad), Antwortentwurf (Anweisung), Erledigt, Später
  (Zeitpunkt), Nachfassen (Zeitpunkt), Thema zuordnen. Die Auslegung macht das
  Modell aus 0016 als JSON nach Schema. Es bekommt dafür den gesprochenen
  Text, Betreff, Beteiligte und die Namen von Projekten und Themen, keinen
  Mail-Text. Zeigt das Modell auf ein Thema oder Projekt, das es nicht gibt,
  wird die Antwort verworfen.
- Jeder Befehl wird erst gezeigt und dann ausgeführt (Enter oder Esc).
  Thread-Aktionen laufen über `useThreadActions()` mit Undo, die Übergabe über
  die Durchsicht oben.
- Ohne eingerichteten Anbieter wird der gesprochene Text zur Anweisung im
  Übergabe-Dialog, und das Projekt wählt der Nutzer selbst.

### Einführung

- Zwei Labs-Flags (0020): `t3_handoff` für Verbindung und Übergabe,
  `voice_commands` für die Leertaste. Die Übergabe funktioniert ohne Sprache,
  über die Befehlspalette und eine eigene Taste.
- Die Übergabe braucht die Anbieter-Schicht aus 0016 nicht. Nur Stufe 4 der
  Projektwahl und die Auslegung von Sprachbefehlen nutzen sie. Die Übergabe kann
  deshalb als Erstes gebaut werden.
- Das MCP-Protokoll spricht Satchel mit einem Client in `satchel-core` (Rust),
  damit die Übergabe auch auf Mobile läuft (0006).

## Konsequenzen

- Das ist der saubere Weg, ein bestehendes Claude- oder Codex-Abo für Mail-Arbeit
  zu nutzen. Der Agent läuft in T3 Code unter dem Login des Nutzers. Satchel
  hält nur ein Token für T3 Code und startet selbst keinen Agenten.
- Mail-Inhalt landet bei einem Agenten, der Dateien ändern und Befehle
  ausführen kann, und eine Mail kann darin Anweisungen verstecken. Dagegen
  helfen die Kennzeichnung als fremder Inhalt, die Durchsicht vor dem Start und
  der Start im Plan-Modus mit Freigabe je Änderung. Wer ohne Plan-Modus starten
  lässt, nimmt das in Kauf. Die Einstellung sagt das.
- Satchel hängt an der MCP-Schnittstelle von T3 Code. Ändern sich deren
  Werkzeuge, bricht die Übergabe, nicht die Mail. Ein Test gegen einen
  laufenden T3-Server gehört zur Abnahme vor jedem Release mit dem Flag.
- Prompt-Links bleiben als Ausweg, wenn keine Verbindung eingerichtet ist:
  Text bis 8.000 Zeichen, keine Bilder, Projekt nur über `repo`.
- Verknüpfungen und Verbindung gelten je Gerät, wie Zustimmungen und
  Korrekturen (0016, 0035).
- Die Lizenz des Parakeet-Modells (CC-BY-4.0) verlangt eine Namensnennung. Sie
  gehört in die Lizenzseite der App, sobald das Modell geladen werden kann.

## Verworfen

- **Nur Prompt-Links.** Höchstens 8.000 Zeichen, keine Bilder, keine
  Projektliste. Der genaue Wortlaut mit Screenshots passt da nicht hinein.
- **`https://app.t3.codes/new?prompt=…`.** Mail-Inhalt stünde in einer URL,
  die zuerst eine fremde Webseite lädt.
- **Eine eigene Projektliste in Satchel.** Sie müsste neben T3 Code gepflegt
  werden und veraltet.
- **Ordner von Satchel aus durchsuchen.** Die Ordner liegen auf dem Rechner des
  T3-Servers, und Satchel bräuchte Lesefreigaben für beliebige Pfade.
- **`t3 thread start` als Unterprozess.** Nur auf dem Rechner des T3-Servers,
  ohne Anhänge-Upload, und gegen die Linie aus 0016, keine
  Agenten-Werkzeuge als Unterprozess zu starten.
- **Hex als einzige Spracheingabe.** Nur macOS, eigene Taste, und Satchel
  bekäme nicht mit, wann eine Aufnahme anfängt.
- **Spracherkennung in der Cloud.** Gesprochene Anweisungen nennen Kunden und
  Projekte.
- **Freie Befehle statt einer festen Liste.** Ein Modell, das beliebige Aktionen
  aus gesprochenem Text ableitet, lässt sich nicht gegen ein Schema prüfen.
