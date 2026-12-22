# Architecture Decision Records

Eine Datei pro Entscheidung, nummeriert, nie umgeschrieben. Wird eine
Entscheidung gekippt, bekommt sie ein neues ADR, das das alte als
„ersetzt" markiert. Der historische Plan liegt in `docs/archive/PLAN.md` und ist
keine Statusquelle.

| Nr. | Titel | Status |
|---|---|---|
| 0001 | Zielbild: persönlicher Client, Open Source, kein Multi-Tenant | angenommen |
| 0002 | Zuverlässigkeit vor Umbau: Mail-Korpus und Diagnose-Seite | angenommen |
| 0003 | Crate-Split: `satchel-core` ohne Tauri | angenommen |
| 0004 | Internationalisierung mit `vue-i18n`, Englisch als Default | teilweise ersetzt durch 0034 |
| 0005 | Lokale HTTP-API, CLI und Relay werden entfernt | angenommen |
| 0006 | Mobile ist voll funktionstüchtig, nur mobil getrimmt | angenommen |
| 0007 | Kryptografie im Prozess statt über Binaries | angenommen |
| 0008 | Hub-Modell für Multi-Client | angenommen |
| 0009 | Speicherorte: Mail-Server, Hub, Gerät | angenommen |
| 0010 | Pairing eigener Geräte | angenommen |
| 0011 | Plugins nach Contribution-Modell | angenommen |
| 0012 | Frontend-Schichtung für Mail-Zustand | angenommen |
| 0013 | Doppelt geführte Spalten im Mail-Modell | angenommen |
| 0014 | Ausnahmen für abgelaufene Server-Zertifikate | angenommen |
| 0015 | Sync-Transport für den Hub: iroh, verschlüsseltes Ereignis-Log, vertrauter und blinder Hub | angenommen |
| 0016 | KI-Anbieter und KI-Funktionen | teilweise ersetzt durch 0024, 0035 |
| 0017 | Der Katalog des Hauptfensters wird nach Ladezeitpunkt geteilt | angenommen |
| 0018 | Bereinigtes HTML an Übersetzungs-Engines ohne Sprachmodell | ersetzt durch 0024 |
| 0019 | Regeln verschieben und leiten weiter, lokal und auf dem Server | vorgeschlagen |
| 0020 | Labs: Experimente hinter einem Schalter pro Gerät | vorgeschlagen |
| 0021 | Icons aus Lucide statt selbst gezeichnet | angenommen |
| 0022 | Eine Antwort legt den Thread ab, Warten ist eine Bitte | teilweise ersetzt durch 0023 |
| 0023 | Antworten und Erledigen sind getrennte Aktionen | angenommen |
| 0024 | Übersetzung, Serienmail und Tags entfernen | angenommen |
| 0025 | Plugin-Runtime hinter Feature-Flag | teilweise ersetzt durch 0030 |
| 0026 | Server-Regeln für Gmail und Outlook über die Provider-API | vorgeschlagen |
| 0027 | „Dieser und die folgenden“ nur in lokalen Kalendern | ersetzt durch 0028 |
| 0028 | „Dieser und die folgenden“ auch auf dem Server | angenommen |
| 0029 | Server-Regeln für IMAP über ManageSieve, fremde Skripte sichtbar | vorgeschlagen |
| 0030 | Kein PGP-Plugin, Releases ohne Plugins | angenommen |
| 0031 | Provider-Regeln: Weiterleiten, Beweis nach verlorener Antwort, kein Import | vorgeschlagen |
| 0032 | Zertifikate lokaler Mailserver pinnen | angenommen |
| 0033 | Beenden: eigenes Quit-Event, offene Dialoge, Anhänge in der lokalen Kopie | angenommen |
| 0034 | Eigene Intl-i18n-Engine und Backend-Fehler-Chunk für den Start | angenommen |
| 0035 | Entscheidungen: eine gerankte Ansicht über den Posteingang | vorgeschlagen |
| 0036 | Übergabe an T3 Code und Sprachbefehl mit gehaltener Leertaste | vorgeschlagen |
