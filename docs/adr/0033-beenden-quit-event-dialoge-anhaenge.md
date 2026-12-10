# 0033 Beenden: eigenes Quit-Event, offene Dialoge, Anhänge in der lokalen Kopie

Status: angenommen 2026-12-10

Ersetzt aus dem Abschnitt „Beenden der App“ in 0032 den Weg über
`applicationShouldTerminate:` und den Verlust ungespeicherter Anhänge. Fristen,
„das System wird nie aufgehalten“, Warndialog und Update-Regeln gelten weiter.

## Kontext

Drei Dinge blieben offen (auf macOS 27 an einer Test-App nachgestellt):

- AppleScript `quit` meldete „abgebrochen“, obwohl sich Satchel beendete.
- Während `NSTerminateLater` offen ist, lehnt AppKit jedes weitere Quit-Event
  mit `-128` ab, ohne den Delegate zu fragen, auch ein Abmelden.
- Ein Speichern-Panel oder ein `NSAlert` verhindert `terminate:`, ebenfalls
  ohne den Delegate zu fragen. Das Abmelden wird dann abgebrochen.

## Entscheidung

**Satchel behandelt das Quit-Apple-Event selbst** (`utils::mac_terminate`), hält
es an (`suspendCurrentAppleEvent`) und beantwortet es, wenn das Ergebnis
feststeht:

- **Ohne Grund** (Dock, App-Umschalter, AppleScript): derselbe Weg wie Cmd+Q.
  Beim Beenden kommt Erfolg zurück, bei einer Ablehnung `userCanceledErr`.
- **Mit Systemgrund:** erst alle Dialoge schließen (Panels `cancel:`, Alerts
  abbrechen, app-modale Sitzung beenden), dann die bekannte Vorbereitung im
  normalen Run-Loop, dann Antwort und `terminate:`. Das geht auch, während ein
  interaktives Beenden noch auf eine Antwort wartet.

`NSTerminateLater` entfällt.

**Anhänge, die der Entwurf noch nicht hat, liegen in den App-Daten**
(`composer-recovery/<Kopie>/`), sobald sie vom gespeicherten Stand abweichen,
also schon vor jedem Beenden. Die Kopie in `localStorage` nennt nur die
Dateien. Beim Beenden nennt sie den ganzen Satz, damit auch ein Konflikt mit
einem anderen Fenster nichts verliert. Wiederherstellen hängt die Dateien
wieder an; fehlt eine, wird sie genannt und die Kopie bleibt. Die Dateien
verschwinden mit ihrer Kopie, abgelaufene räumt der nächste Composer ab.

Ein Konflikt mit Anhängen hält Cmd+Q weiterhin auf: Die lokale Kopie verfällt
nach 14 Tagen, nur „Als neuen Entwurf speichern“ behält die Dateien.

## Folgen

Die Dateien liegen unverschlüsselt (Rechte 0600), wie die Entwürfe in der
Datenbank. Sie gehören nicht zu Sicherung und Export. „Sofort beenden“ und
`SIGKILL` bleiben ohne Vorbereitung; was bis dahin gestaged war, bleibt
erhalten.
