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
(`tls_certificate_pins`). Eine Bestätigung gilt für genau diesen Server und ist
danach verbraucht. IMAP und SMTP werden einzeln bestätigt, auch bei gleichem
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
gelingt.

**Einrichtung.** Noch gibt es kein Konto. Der Pin liegt bis `add_account` nur im
Speicher, gebunden an diese eine Einrichtung; Abbrechen verwirft ihn samt den
offenen Ablehnungen. Konto und Pins werden zusammen übernommen oder gar nicht.

**Damit Bridge funktioniert:**

- SMTP läuft für lokale Hosts über dieselbe rustls-Konfiguration wie IMAP
  (`mail_tls_client_config` im vendorten lettre, mit der Adresse der
  Gegenstelle). Andere SMTP-Hosts behalten den Weg von lettre.
- Steht bei einem lokalen Server keine Verbindungssicherheit fest („Automatisch“),
  probiert Satchel STARTTLS und TLS ab dem ersten Byte, außer auf 465, 993 und
  995. Erkennung, Test-Knopf und Kontoeinstellungen tun dasselbe.
- Ein gespeichertes `tls: false` meldet sich nirgends an, auch nicht lokal. Der
  Wert bleibt stehen, bis der Nutzer eine Verbindungssicherheit wählt.
- Für ein Konto mit lokalem Mailserver rät Satchel keine CalDAV- und
  CardDAV-Hosts: Das Bridge-Passwort ginge sonst an fremde Server. Entfernte
  Adressen trägt der Nutzer selbst ein.

## Konsequenzen

Wer Bridge neu installiert, sieht für jeden Server den neuen Fingerabdruck und
bestätigt ihn einmal: beim Abrufen im Banner, beim Senden im Postausgang, der
die Nachricht danach erneut sendet. Ein Tunnel auf einen entfernten Server über
`localhost` fällt unter dieselbe Regel; der Nutzer sieht den Fingerabdruck.

Wer Pinning auf andere Hosts ausweiten will, schreibt ein neues ADR.
