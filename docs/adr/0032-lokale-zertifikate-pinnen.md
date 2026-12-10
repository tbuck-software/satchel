# 0032 Zertifikate lokaler Mailserver pinnen

Status: angenommen 2026-12-09

Erweitert 0014 für Server auf dem eigenen Rechner, einschließlich SMTP. Für
alle anderen Hosts gilt 0014 unverändert.

## Kontext

Proton Mail Bridge stellt IMAP und SMTP auf 127.0.0.1 mit einem selbst
signierten Zertifikat bereit. Satchel lehnt es ab, und 0014 erlaubt nur für
abgelaufene Zertifikate eine Ausnahme. Das Konto ließ sich nicht einrichten.

## Entscheidung

**Was als lokal gilt.** Der Servername muss `localhost` oder eine
Loopback-Adresse sein **und** die Gegenstelle des verbundenen Sockets eine
Loopback-Adresse (`127.0.0.0/8`, `::1`, auch IPv4-mapped). Löst `localhost`
woandershin auf, wird weder ein Pin angeboten noch einer angewendet. Das gilt
für IMAP, POP3, SMTP und STARTTLS; ManageSieve pinnt nicht.

**Woran ein Pin hängt.** Konto (oder laufende Einrichtung), Protokoll, Host,
Port, Fingerabdruck. Zwei Konten mit demselben Bridge-Login sehen die Pins des
anderen nicht.

**Wie er entsteht.** Satchel zeigt den SHA-256-Fingerabdruck eines gerade
abgelehnten Handshakes; erst die Bestätigung speichert ihn
(`tls_certificate_pins`). Jede Ablehnung trägt eine einmalige Kennung; die
Bestätigung nennt sie und verbraucht sie. Satchel verbindet sich dafür nicht
neu: Ohne passende Ablehnung (Neustart, zurückgenommener Pin, ein neuer
Fingerabdruck) scheitert die Bestätigung mit `tlsExceptionNoRejection`,
und die Oberfläche verbindet erneut und zeigt, was der Server jetzt vorlegt.
Eine Bestätigung gilt für genau diesen Server und ist danach verbraucht und
lässt sich nach „Rückgängig“ nicht wiederholen. IMAP und SMTP werden einzeln bestätigt, auch bei gleichem
Zertifikat: Keine Bestätigung prüft oder pinnt einen zweiten Port mit.

**Was ein Pin bewirkt.** Besteht er, entscheidet er allein. Genau dieses
Zertifikat wird angenommen, **ohne Prüfung von Kette, Hostname und Gültigkeit**;
die Signatur des Handshakes wird weiter geprüft. Jedes andere Zertifikat wird
abgelehnt (`pinChanged`), auch ein öffentlich gültiges.

**Kein Ablauf.** Pins laufen nie ab; der Nutzer entfernt sie in den
Kontoeinstellungen. Anders als bei 0014 gibt es keinen Betreiber, der das
Zertifikat erneuert, und wer den Port auf dem eigenen Rechner belegen kann, ist
durch eine Frist nicht aufzuhalten.

**Nicht geladen ist nicht leer.** Lassen sich die Pins beim Start nicht lesen,
scheitern Verbindungen zu lokalen Servern, bis das Laden (mit Wiederholung)
gelingt. Das gilt auch für eine Zeile, die sich nicht entschlüsseln lässt
(unbekanntes Protokoll): Das Laden scheitert als Ganzes, die Pins im Speicher
werden verworfen. Ein unlesbares Datum macht einen Pin dagegen nicht
unwirksam; es dient nur der Anzeige.

**Einrichtung.** Noch gibt es kein Konto. Der Pin liegt bis `add_account` nur im
Speicher, gebunden an diese eine Einrichtung; Abbrechen verwirft ihn samt den
offenen Ablehnungen. Konto und Pins werden in **einer** Datenbanktransaktion übernommen
(`create_email_adopting_pins`), auch beim Wiedereinrichten eines Kontos nach
zurückgesetzten Zugangsdaten. Scheitert das Schreiben der Pins, bleibt das Konto
mit seinen Nachrichten unverändert; gelöscht wird nie. Im Speicher ersetzt die
Übernahme den Pin desselben Endpunkts, ein älteres Zertifikat gilt sofort nicht
mehr.

**Damit Bridge funktioniert:**

- SMTP läuft für lokale Hosts über dieselbe rustls-Konfiguration wie IMAP
  (`mail_tls_client_config` im vendorten lettre, mit der Adresse der
  Gegenstelle). Andere SMTP-Hosts behalten den Weg von lettre.
- Steht bei einem lokalen Server keine Verbindungssicherheit fest („Automatisch“),
  probiert Satchel nacheinander STARTTLS, dann TLS ab dem ersten Byte, außer auf
  465, 993 und 995. Erkennung, Test-Knopf und Kontoeinstellungen tun dasselbe;
  ein Zertifikat, das bestätigt werden muss, beendet die Probe und wird nicht
  von einem schnelleren Zweitversuch überholt.
- Ein gespeichertes `tls: false` meldet sich nirgends an, auch nicht lokal. Der
  Wert bleibt stehen, bis der Nutzer eine Verbindungssicherheit wählt.
- Für ein Konto mit lokalem Mailserver rät Satchel keine CalDAV- und
  CardDAV-Hosts: Das Bridge-Passwort ginge sonst an fremde Server. Entfernte
  Adressen trägt der Nutzer selbst ein. Dasselbe gilt für SMTP: Ist der
  eingehende Server lokal, probiert Satchel nur ausdrücklich eingetragene oder
  lokale Ausgangsserver, nie aus der E-Mail-Domain geratene. Die
  Serverdaten lassen sich im Assistenten eingeben, bevor ein Passwort an
  irgendeinen Server geht.
- Pooled-Sitzungen und der Anhang-Cache sind pro Pin-Eigentümer getrennt.

## Konsequenzen

Wer Bridge neu installiert, sieht für jeden Server den neuen Fingerabdruck und
bestätigt ihn einmal: beim Abrufen im Banner, beim Senden im Postausgang, der
die Nachricht danach erneut sendet. Ein Tunnel auf einen entfernten Server über
`localhost` fällt unter dieselbe Regel; der Nutzer sieht den Fingerabdruck.

Wer Pinning auf andere Hosts ausweiten will, schreibt ein neues ADR.

## Beenden der App

Cmd+Q und „Beenden“ im Tray laufen über `ExitRequested`: Entwürfe werden
gespeichert, die IDLE-Verbindungen melden sich begrenzt ab (höchstens eine
Sekunde), danach fragt Satchel die Entwürfe noch einmal ab, weil die Fenster
während der Wartezeit offen waren, und beendet sich erst dann.

Auf macOS endet alles andere in AppKits `terminate:`, ohne `ExitRequested`.
Taos App-Delegate beantwortet `applicationShouldTerminate:` nicht; Satchel
ergänzt die Methode (`utils::mac_terminate`) und unterscheidet am Grund im
Quit-Event (`kAEQuitReason`):

- **Ohne Grund** (Dock „Beenden“, App-Umschalter, AppleScript `quit`):
  `terminate:` wird abgebrochen und derselbe Weg wie bei Cmd+Q gestartet, samt
  Nachfrage und Update beim Beenden. AppleScript meldet dabei „abgebrochen“,
  obwohl sich Satchel beendet.
- **Abmelden, Neustart, Ausschalten** (nur die dokumentierten Gründe):
  Satchel antwortet `NSTerminateLater` und hat insgesamt vier Sekunden:
  Entwürfe speichern, IDLE abmelden, noch einmal speichern lassen. Es gibt
  keinen Dialog. Ein Timer im Run-Loop antwortet nach fünf Sekunden, falls die
  Vorbereitung selbst hängt.

**Das System wird nie aufgehalten.** Nach dem begrenzten Speicherversuch
antwortet Satchel immer mit Ja, auch wenn ein Fenster seinen Entwurf nicht
speichern kann. Der Fehlschlag wird protokolliert; erhalten bleiben der zuletzt
gespeicherte Stand in der Datenbank und die lokale Kopie des Textes (bei sehr
großem HTML ohne Formatierung). Anhänge, die noch nicht gespeichert waren,
gehen dabei verloren, auch bei einem Konflikt mit einem anderen Fenster: Der
Text wird lokal gesichert, die Anhang-Bytes nicht.

Ablehnen kann nur das interaktive Beenden (Cmd+Q, Dock, AppleScript). Lehnt es
ab, nachdem IDLE schon abgemeldet war, startet Satchel die Konto-Supervisoren
neu.

**Der Warndialog hält das Abmelden nicht auf.** Er ist ein eigenes
`NSAlert`-Sheet mit `preventsApplicationTerminationWhenModal = NO`. Beendet
AppKit das Sheet, drückt es den ersten Knopf; der bleibt deshalb „Weiter
warten“. Haben inzwischen alle Fenster gespeichert, nimmt Satchel das Sheet
selbst weg und fragt die Entwürfe ein letztes Mal ab.

**Ein Update startet die App nicht neu,** wenn inzwischen abgemeldet wird. Eine
laufende Installation wird innerhalb der Frist abgewartet, eine neue beginnt
nicht, auch wenn der Download schon auf die Entwürfe wartet.

„Sofort beenden“ und Signale wie `SIGKILL` bleiben ohne Vorbereitung.
