# 0023 Antworten und Erledigen sind getrennte Aktionen

Status: angenommen 2026-12-04; ersetzt den automatischen Zustandswechsel beim Antworten aus ADR 0022.

## Entscheidung

- **Senden ändert den Arbeitszustand einer bestehenden Unterhaltung nicht.**
  Eine Antwort kann den Vorgang voranbringen, ohne dass er abgeschlossen ist.
  Das gilt auch für Antworten, die der Postausgang später zustellt.
- **Erledigt** bleibt die bewusste Hauptaktion im Reader und in der Liste.
  **Später** bleibt die Nebenaktion; ausdrücklich gewähltes **Nachfassen**
  legt die Unterhaltung weiterhin mit Erinnerung in „Später“ ab.
- Der Composer behält einen Senden-Knopf, ohne neue Modi oder Einstellungen.
- Neue, rein ausgehende Unterhaltungen kommen weiterhin nicht in den
  Posteingang. Bestehende Zustände werden nicht rückwirkend geändert.
- Die Leseposition bleibt wie zuvor erhalten, wenn eine Änderung von einem
  anderen Gerät kommt. Eine neue Antwort kann eine erledigte Unterhaltung
  weiterhin in die Inbox zurückholen.
