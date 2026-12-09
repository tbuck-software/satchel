# 0031 Provider-Regeln: Weiterleiten, Beweis nach verlorener Antwort, kein Import

Status: vorgeschlagen 2026-12-08

Ersetzt aus ADR 0026 die Punkte „Weiterleiten läuft nie auf dem Server“ und,
nur für Outlook, den Satz, ein Anlegen mit verlorener Antwort werde nie
übernommen. „Fremde Regeln bleiben unberührt“ gilt unverändert weiter. Alles
andere auch.

## Kontext

Weiterleiten blieb lokal, lief also nur, solange Satchel offen war. Und jedes
Anlegen mit verlorener Antwort endete beim Nutzer, obwohl Outlook-Regeln einen
Namen tragen, an dem sich der eigene Versuch erkennen lässt.

## Entscheidung

### Weiterleiten

- **Zustimmung je Adresse.** Beim Anbieter gilt weder Satchels Stundenlimit noch
  sein Schleifenschutz. Eine Weiterleitung läuft dort erst, wenn der Nutzer
  genau diese Aktion bestätigt hat (`rules.server_forward_ack`,
  `confirm_server_forward`; verglichen werden Art und Zieladresse als `rules::destination_key`:
  getrimmt und mit Unicode-Kleinschreibung, Plus-Zusätze zählen; derselbe
  Schlüssel gilt für die Bestätigung, die Suche nach offenen Einträgen und die
  Unterdrückung lokaler Weiterleitungen). Eine andere Adresse braucht eine neue
  Bestätigung; Ausschalten und ein wiederhergestelltes Backup vergessen sie. Regel,
  Auswahl und Bestätigung werden beim Anlegen in einer Transaktion erneut
  gelesen.
- **Nur Regeln eines Kontos.** Eine Regel für alle Konten leitet nur lokal
  weiter: Die Bestätigung nennt kein Konto, und ein später hinzugefügtes Konto
  soll nicht von selbst weiterleiten.
- **Nur mit Kopie.** Weiterleiten ohne Kopie bleibt bei beiden Anbietern lokal:
  Gmail kann es nicht, und Outlooks `redirectTo` behält die Nachricht
  ebenfalls im Postfach.
- **Outlook:** `forwardTo`. Als Schleifenschutz gehen Ausnahmen mit:
  automatische Antworten und Weiterleitungen, Unzustellbarkeitsberichte,
  Listen- und Bulk-Header und die Zieladresse als Absender. Die Ausnahmen
  gelten für die ganze Regel.
- **Gmail:** `forward`, nur an eine bestätigte Adresse
  (`forwardingAddresses.list`, mit `gmail.settings.basic`). Eine Weiterleitung
  an die Adresse, auf die die Regel zutrifft, bleibt lokal. Lehnt Gmail den
  Filter ab, geht er erst wieder hinaus, wenn sich die Regel ändert oder der
  Nutzer es verlangt.
- **Keine Bestätigung aus Satchel heraus.** `forwardingAddresses.create` steht
  nur Dienstkonten mit domainweiter Delegation offen. Satchel fordert deshalb
  `gmail.settings.sharing` nicht an, sondern erklärt, warum die Regel lokal
  bleibt, öffnet Gmails Weiterleitungseinstellungen und prüft auf Wunsch neu.
- **Nie doppelt.** `provider_rule_forwards` hält fest, wann eine Weiterleitung
  beim Anbieter laufen konnte; passende Mail aus dieser Zeit leitet Satchel
  nicht selbst weiter (wie ADR 0019: im Zweifel hat der Server gesendet) und
  legt beim Anbieter keine zweite Regel an dieselbe Adresse an. Der Eintrag
  entsteht **vor** dem Anlegen und entfällt, wenn die Anfrage nachweislich
  nichts angelegt hat (nicht gesendet oder mit 4xx abgelehnt). Er endet erst,
  wenn der Anbieter die Regel mit dieser Id nicht mehr führt; ausgeschaltet
  oder dort geändert zählt sie weiter, weil sie wieder greifen kann.
- **Ein Eintrag gehört zu einem Versuch.** Jedes Anlegen trägt eine eigene
  `attempt_id` (am Link und am Eintrag). Beweist ein späterer Abgleich, dass
  das Anlegen gelandet ist, bekommt nur der Eintrag dieses Versuchs die Id, in
  derselben Transaktion wie die Bestätigung des Links. Ein Anlegen ohne
  Weiterleitung beansprucht nie den Eintrag eines früheren.
- **Eintrag ohne bestätigte Kopie.** Ist die Kopie, auf die sich ein Eintrag
  bezieht, nicht mehr als bestätigt gebunden (freigegeben, dort geändert, Id
  unbekannt), kann ihre Bedingung beliebig geworden sein. Dann hält der Eintrag
  **jede** lokale Weiterleitung dieser Regel an diese Adresse zurück, auch wenn
  die lokalen Bedingungen inzwischen anders lauten.
- **Zurückgehalten, dann abgelehnt.** Eine Nachricht, die ein offener Eintrag
  vorläufig zurückhält (`skipped_server_live`), merkt sich diesen Eintrag
  (`rule_forwards.provider_forward_id`). Lehnt der Anbieter das Anlegen
  eindeutig ab, entfällt der Eintrag und seine Nachrichten gehen in derselben
  Transaktion lokal in die Warteschlange.
- **Ungeklärtes Anlegen.** Kennt Satchel die Id nicht, endet der Eintrag nie.
  „Neu anlegen“ gibt es dann nicht. „Nicht mehr verwalten“ löscht beim Anbieter
  nichts und lässt die lokale Weiterleitung dieser Regel auf diesem Konto aus;
  die Regeleinstellungen sagen das. Wer dort neu beginnen will, löscht die
  Regel beim Anbieter und legt sie in Satchel neu an.
- Konten mit offenen Einträgen und bekannter Id werden alle zehn statt alle
  360 Minuten abgeglichen.

### Kein Import

Fremde Regeln bleiben schreibgeschützt in der Liste (ohne die Marke eines
eigenen Versuchs) und werden nie in eine Satchel-Regel übernommen. Für keine
Form gibt es eine genaue Entsprechung:

- Outlooks `senderContains` und `recipientContains` treffen auch Anzeigenamen,
  Satchels „Von“ und „An“ die Adresse.
- „Als gelesen“ und „verschieben“ wirken in Outlook je Nachricht, in Satchel je
  Konversation.
- Satchel leitet als `.eml`-Anhang mit eigenen Grenzen weiter, Outlooks
  `forwardTo` leitet inline weiter.
- Gmails `from` trifft auch Anzeigenamen und ganze Wörter statt
  Teilzeichenketten; Sternen gilt dort je Nachricht.
- `redirectTo`, `stopProcessingRules` und Ausnahmen haben keine Entsprechung.

Ein Import würde also eine Regel versprechen, die lokal nicht dasselbe tut.
Entfernt sind `import_api_server_rule`, der Dialog, der Fingerabdruck der
fremden Regel, `provider_rule_links.accepted_form` und `foreign_rules.importable`.

### Verlorene Antwort

Outlook-Regeln gehen mit einem je Versuch eindeutigen Namen hinaus
(`Satchel: Name [8 Hex-Zeichen]`, `attempt_marker`). Übernommen wird nur, wenn
**genau eine** neue, niemandem gehörende Regel diesen Namen trägt und in allen
Bedingungen und Aktionen dem Gesendeten entspricht. Gmail-Filter haben kein
Feld für eine Marke; dort bleibt es bei ADR 0026 (`unresolved`, „Neu anlegen“
oder „Nicht mehr verwalten“).

## Bekannte Grenzen

- Ein Exchange-Mandant kann externe Weiterleitungen sperren; die Regel besteht
  dann, die Mail kommt als Unzustellbarkeitsbericht zurück.
- Wird die Weiterleitung beim Anbieter entfernt, merkt Satchel das erst beim
  nächsten Abgleich; Mail aus der Zwischenzeit leitet niemand weiter.
- Eine beim Anbieter ausgeschaltete weiterleitende Regel hält auch die lokale
  Weiterleitung an: Dann leitet niemand weiter, bis die Regel dort gelöscht
  oder wiederhergestellt ist.
- Ob Gmail einen weiterleitenden Filter allein mit `gmail.settings.basic`
  annimmt, ist nicht an einem echten Konto geprüft. Bei 403 meldet die Regel
  `forwardRefused` und leitet weiter lokal weiter.
- Wer einen Anbieter-Filter nach Satchel holen will, legt die Regel in Satchel
  neu an und löscht den Filter beim Anbieter selbst.

## Folgen

- Migrationen `0279_provider_rule_forwarding`, `0280_provider_rule_attempt`,
  `0281_provider_rule_attempt_marker`.
- Kommando `confirm_server_forward`.
