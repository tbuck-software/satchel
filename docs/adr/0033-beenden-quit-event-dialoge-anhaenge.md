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
feststeht. Eine Antwort bekommt nur, wer auf eine wartet; `errn` steht darin nur
bei einer Ablehnung (`userCanceledErr`).

- **Ohne Grund** (Dock, App-Umschalter, AppleScript): derselbe Weg wie Cmd+Q.
- **Mit Systemgrund:** erst alle Dialoge schließen, dann die bekannte
  Vorbereitung im normalen Run-Loop, dann Antwort und `terminate:`. Das geht
  auch, während ein interaktives Beenden noch auf eine Antwort wartet. Die
  Fristen zählen ab Eingang des Events.

`NSTerminateLater` entfällt.

**Beenden geht auch bei offenem Dialog.** Der Menüpunkt antwortet auf
`worksWhenModal`, sonst bleibt er unter einem app-modalen Panel (Dateiauswahl
der Webview) wirkungslos. Cmd+Q, Menü, Tray und Quit-Event brechen die Dialoge
ab und durchlaufen dann die normale Entwurfsprüfung; steht schon der
Warndialog, bleibt er stehen. Ein Sheet, das `cancel:` ignoriert, wird mit
`NSModalResponseCancel` beendet, nie mit `Abort` oder `Stop`: bei beiden druckt
das Druck-Sheet.

**Anhänge, die der Entwurf noch nicht hat, liegen in den App-Daten**
(`composer-recovery/<Kopie>/`), sobald der Composer sie annimmt. Die Kopie in
`localStorage` nennt den ganzen Satz und die Revision, auf der er aufbaut.
Wiederherstellen hängt die Dateien wieder an; fehlt eine, wird sie genannt und
die Kopie bleibt. Gibt es den Entwurf noch, wird nur dann in ihn geschrieben,
wenn die Kopie nachweislich auf seinem Stand aufbaut. Ist er weiter, war die
Kopie in einem Konflikt oder ist ihr Stand unbekannt (erste Speicherung,
ältere Kopien), entsteht ein neuer Entwurf.

Ein Konflikt hält das Beenden deshalb nicht mehr auf, sobald die Kopie
vollständig auf der Platte liegt. Abgelehnt wird nur, wenn das Stagen
scheitert.

Die Dateien verschwinden mit ihrer Kopie. Reste räumt der App-Start ab; er
lässt Kopien lebender Composer stehen und löscht nichts, wenn sich der Speicher
nicht auflisten lässt.

## Folgen

Die Dateien liegen unverschlüsselt (Rechte 0600), wie die Entwürfe in der
Datenbank. Sie gehören nicht zu Sicherung und Export. Die lokale Kopie verfällt
nach 14 Tagen. „Sofort beenden“ und `SIGKILL` bleiben ohne Vorbereitung; was bis
dahin gestaged war, bleibt erhalten.
