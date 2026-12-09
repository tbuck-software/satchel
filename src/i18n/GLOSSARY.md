# German glossary

One German term per concept. The sidebar and the command palette set it
(`nav.*`, `commands.*` in `parts/shell.json`); new strings follow it.

| English | German | Not | Why |
| --- | --- | --- | --- |
| Inbox | Inbox | Posteingang | The sidebar folder is "Inbox"; "Smart Inbox" and "Unified Inbox" are names. Outbox stays "Postausgang". |
| conversation, thread | Unterhaltung | Konversation, Thread | Most common today (`commands.printConversation`); "Thread" is a developer word. |
| pin, unpin | anheften, lösen | anpinnen, angepinnt | `commands.pin`; "Angeheftet" for the state. |
| Set aside | Beiseitelegen, Beiseitegelegt | Aside | The folder is "Beiseitegelegt" in the UI; "Aside" is only the server-side folder name and appears in brackets at most. |
| Snooze | Auf Wiedervorlage | zurückstellen | `nav.omni.groups.reminder`. |
| Done | Erledigt | | `nav.folders.done`. |

`catalogue.test.ts` rejects the words in the "Not" column. Command and shortcut
`keywords` are exempt: they are what someone might type.

Catalogue values that are meant to be identical in both languages (API names,
PEM headers, `{host}:{port}`) are the only strings allowed to match across
`en` and `de`; a placeholder such as "example keyring" is text and gets
translated.
