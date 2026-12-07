# 0024 Übersetzung, Serienmail und Tags entfernen

Status: angenommen 2026-12-07; löst 0018 ab und nimmt aus 0016 die Übersetzung (Funktion 7) heraus.

## Kontext

Satchel ist ein tastaturgesteuerter, local-first Mail-Client für die tägliche
Triage. Drei Funktionen passen dazu nicht oder nicht mehr:

- **Übersetzung über DeepL** (0016, 0018). Sie braucht einen eigenen
  DeepL-API-Pro-Schlüssel und schickt den Inhalt der Mail an einen Dritten.
  Dafür gibt es Einwilligung, Anfrage-Protokoll, Schutz für URLs und eine
  eigene Einstellungsseite: viel Gerät für eine Funktion, die in der Triage
  selten gebraucht wird und die jeder Browser oder jedes Betriebssystem lokal
  bietet. Der Datenschutz-Preis (Mailtext bei einem Dritten) widerspricht dem
  Versprechen, dass nichts das Gerät verlässt, was der Nutzer nicht gewählt hat.
- **Serienmail.** Ein Client für eigene Postfächer ist kein Versandwerkzeug für
  Listen. Der Versand vieler personalisierter Kopien über ein normales
  Postfach gefährdet die Zustellbarkeit des Kontos und lässt sich missbrauchen.
  Die Funktion brauchte Job-Läufer, Vorschau, Pausieren und eine eigene
  Oberfläche im Postausgang.
- **Tags.** Sie waren in der Oberfläche seit den Themen nicht mehr sichtbar und
  überlappen mit Themen, Kategorien und Smart Folders. Übrig waren die Regel-Aktion
  `add_tag`, der Suchoperator `tag:` und ein Befehl ohne Aufrufer
  (`set_thread_tags`).

## Entscheidung

Alle drei Funktionen werden vollständig aus dem Code entfernt: Backend,
Befehle, Oberfläche, Mock, Tests, Übersetzungs-Schlüssel und Dokumentation.

- Übersetzung: `crates/satchel-core/src/translation/`, die Befehle
  `get_translation_settings` … `translate_message`, `list_outbound_requests`,
  `clear_outbound_requests` und `outbound_request_text`, der Reader-Knopf,
  `L`, die Palette und die Einstellungsseite. Die Sprachraterei (`whatlang`)
  und die URL-Zurückhaltung im Sanitizer, die nur dafür da waren, gehen mit.
- Serienmail: `crates/satchel-core/src/mail_merge/`, der Läufer in
  `src-tauri`, die sechs `*_mail_merge_*`-Befehle, Composer-Modus, Dialoge,
  Postausgang-Panel und der Kontakte-Einstieg.
- Tags: die Regel-Aktion `add_tag`, der Operator `tag:` und
  `set_thread_tags` samt Repository-Methode.

Die Entscheidung löst 0018 ganz ab (es gibt keine Übersetzungs-Engine mehr)
und 0016 für Funktion 7. Die übrigen KI-Entscheidungen aus 0016 bleiben.

## Folgen

- **Daten bleiben.** Keine Tabelle wird gelöscht und keine Spalte entfernt:
  `translation_settings`, `translation_engine_keys` (der verschlüsselte
  API-Schlüssel bleibt in der Datenbank, nichts liest ihn), `translation_consents`,
  `message_translations`, `outbound_request_log`, `mail_merge_jobs`,
  `mail_merge_recipients`, `tags` und `thread_tags`. Eine spätere
  Aufräum-Migration kann sie entfernen, sobald alle Sicherungen, die sie
  enthalten, ausgetauscht sind.
- **Alte Sicherungen importieren weiter.** Backup und Restore kennen die
  Tabellen und verschlüsseln den abgelegten Schlüssel weiter um; die
  Wiederherstellung einer alten Sicherung mit laufender Serienmail hält deren
  Job wie bisher an.
- **Aufräumen bleibt.** Die Wartung kürzt `outbound_request_log` weiter auf 30
  Tage und löscht Übersetzungen ohne Nachrichtentext, damit die Zusage in
  `PRIVACY.md` für schon gespeicherte Daten gilt.
- **Laufende Serienmail-Jobs werden angehalten.** Migration `0235` setzt
  `running`-Jobs auf `paused`. Ihre noch wartenden Kopien bleiben im
  Postausgang liegen, statt ungetaktet an alle Empfänger zu gehen; es gibt
  keinen Weg mehr, sie fortzusetzen, nur Löschen im Postausgang.
- **Alte Regeln mit `add_tag` brechen nicht.** Der gespeicherte Eintrag bleibt,
  wird aber von Ausführung, Sieve-Kompilierung und Prüfung übersprungen;
  der Regel-Editor zeigt ihn nicht und speichert die Regel ohne ihn. Eine Regel,
  die nur aus `add_tag` bestand, bleibt ohne Aktion bestehen: Sie ist
  `Local(Invalid)`, erzeugt kein Sieve und tut nichts, bis der Nutzer eine
  Aktion wählt.
- **`tag:` in der Suche** ist kein Operator mehr, sondern ein gewöhnlicher
  Suchbegriff. Das Feld `tags` im Thread-Datensatz bleibt, schreibgeschützt,
  mit den alten Namen.
- **Gespeicherte Tastenbelegungen** für `translateMessage` werden beim Laden
  ignoriert; `L` ist frei.
