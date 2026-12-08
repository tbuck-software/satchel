# 0032 Zertifikate lokaler Mailserver pinnen

Status: angenommen 2026-12-08

Erweitert 0014 für Server auf dem eigenen Rechner, einschließlich SMTP. Für
alle anderen Hosts gilt 0014 unverändert.

## Kontext

Proton Mail Bridge stellt IMAP und SMTP auf 127.0.0.1 mit einem selbst
signierten Zertifikat bereit. Satchel lehnt es ab, und 0014 erlaubt nur für
abgelaufene Zertifikate eine Ausnahme. Das Konto ließ sich nicht einrichten.

## Entscheidung

- Nur für Loopback (`localhost`, `127.0.0.0/8`, `::1`) kann der Nutzer ein abgelehntes
  Zertifikat pinnen: Satchel zeigt den SHA-256-Fingerabdruck, erst die
  Bestätigung speichert ihn (`tls_certificate_pins`). Für andere Hosts gibt
  es den Weg nicht; Command und Verifier prüfen beide.
- Ein Pin gilt für Konto, Host und Port. Besteht er, entscheidet er allein:
  genau dieses Zertifikat wird angenommen, jedes andere abgelehnt
  (`pinChanged`), auch ein öffentlich gültiges. Der Nutzer kann dem neuen
  vertrauen oder den Pin entfernen.
- Kein Ablauf. Anders als bei 0014 gibt es keinen Betreiber, der das
  Zertifikat erneuert, und wer den Port auf dem eigenen Rechner belegen kann,
  ist durch eine Frist nicht aufzuhalten.
- SMTP läuft für lokale Hosts über dieselbe rustls-Konfiguration wie IMAP
  (`mail_tls_client_config`, `TlsParameters::from_rustls_config` im
  vendorten lettre). Andere SMTP-Hosts behalten den Weg von lettre.
- Gibt der Nutzer beim Einrichten einen lokalen IMAP-Server ohne
  Verbindungssicherheit an, probiert Satchel STARTTLS und TLS. Bridge spricht
  auf 1143 STARTTLS, „nach Port“ hieße dort TLS ab dem ersten Byte.
- Hat ein bestehendes Konto beide Server lokal und zeigen sie dasselbe
  Zertifikat, pinnt eine Bestätigung beide.
- Beim Einrichten gibt es noch kein Konto. Der Pin liegt bis `add_account` nur
  im Speicher; ein abgebrochenes Einrichten hinterlässt nichts in der
  Datenbank. Eingehender und ausgehender Server werden dort einzeln bestätigt.

## Konsequenzen

Wer Bridge neu installiert, sieht einen Banner mit dem neuen Fingerabdruck
und muss einmal bestätigen. Ein Tunnel auf einen entfernten Server über
`localhost` fällt unter dieselbe Regel; der Nutzer sieht den Fingerabdruck.

Wer Pinning auf andere Hosts ausweiten will, schreibt ein neues ADR.
