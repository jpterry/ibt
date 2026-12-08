# Export: WhatsApp

Step 3 of the export roadmap (see `AGENTS.md`). Branch `export-2`.

## Why

WhatsApp keeps chats only on the phone and in its own cloud backup. The user wants the chats as readable pages and JSON, like `messages`.

## Goals

- New data type `whatsapp`: `whatsapp/index.html`, one folder per chat with `index.html`, `conversation.json` and an `attachments/` folder, plus `whatsapp/index.json`. The file layout and the JSON schema are the same as `messages` (see `2026-12-07-export-json-design.md`).
- The pages look like a WhatsApp-style chat, not like the `messages` pages. The user asked for different colors, "more whatsapp-y".
- `--all` includes it. The size estimate counts it.

## Non-goals

- WhatsApp calls (`CallHistory.sqlite`), reactions, edit history, polls, status updates. Later work.
- No WhatsApp logo, icon or other brand artwork. The page uses its own CSS only.

## Approaches

- Picked: **one shared chat writer.** Move the chat records (`Conversation`, `Msg`, `Reaction`, `File`, index rows) and the page and JSON writing out of `messages.rs` into `src/export/chat.rs`. `messages` and `whatsapp` fill the records from their own databases and call the writer with their own pair of templates.
- Not picked: copy `messages.rs`. Two copies of the writer would drift.

## Design

Source, in domain `AppDomainGroup-group.net.whatsapp.WhatsApp.shared`:

- Database `ChatStorage.sqlite` (with `-wal`/`-shm`).
- Media: `Message/<ZWAMEDIAITEM.ZMEDIALOCALPATH>` (strip a leading `/`).
- `reads()`: the database and the `Message/` folder of that domain.

Tables and columns (Core Data, times are Cocoa seconds, use `cocoa`):

- `ZWACHATSESSION`: `Z_PK`, `ZPARTNERNAME`, `ZCONTACTJID`, `ZSESSIONTYPE`, `ZREMOVED`, `ZHIDDEN`. One conversation per row. Skip rows with `ZREMOVED = 1`. Skip status and broadcast rows: `ZCONTACTJID` ends in `@status`, `@lid.status` or `@broadcast`, even with messages. A chat with no messages writes nothing.
- `ZWAMESSAGE`: `Z_PK`, `ZCHATSESSION`, `ZISFROMME`, `ZMESSAGEDATE`, `ZTEXT`, `ZMESSAGETYPE`, `ZFROMJID`, `ZGROUPMEMBER`, `ZPUSHNAME`, `ZMEDIAITEM`. Order by `ZMESSAGEDATE`, then `Z_PK`.
- `ZWAGROUPMEMBER`: `Z_PK`, `ZMEMBERJID`, `ZCONTACTNAME`, `ZFIRSTNAME`.
- `ZWAPROFILEPUSHNAME`: `ZJID`, `ZPUSHNAME`.
- `ZWAMEDIAITEM`: `Z_PK`, `ZMEDIALOCALPATH`, `ZTITLE`, `ZLATITUDE`, `ZLONGITUDE`, `ZVCARDNAME`.

Names:

- A JID is `<number>@s.whatsapp.net`, `<id>@g.us` (group) or `<id>@lid`. The number is the part before `@`.
- A person's name: the contact name from `Names` for `+<number>`, else the group member's `ZCONTACTNAME` or `ZFIRSTNAME`, else the push name (`ZWAPROFILEPUSHNAME`, else `ZWAMESSAGE.ZPUSHNAME`), else `+<number>`.
- Sender: `Me` for `ZISFROMME = 1`. In a group, the person of `ZGROUPMEMBER`. With no member row: the person of `ZFROMJID` if it is not the group JID, else `ZWAMESSAGE.ZPUSHNAME`, else `Unknown`. A non-system message never has an empty sender. In a 1:1 chat, the chat partner. An `@lid` sender with no name is the raw JID.
- Title: for a 1:1 chat, the partner's name as above (contacts first, then `ZPARTNERNAME`). For a group, `ZPARTNERNAME` (the group subject). Else the JID.
- Participants: for a group, the names of its `ZWAGROUPMEMBER` rows, sorted, each once. For a 1:1 chat, the partner.
- Folder: `<safe title>-<Z_PK>`.

Message content by `ZMESSAGETYPE`:

- Text is `ZTEXT`. For types 1, 2, 11 and 15 with an empty `ZTEXT`, the text is `ZTITLE` (the caption).
- Many text messages (type 0, link previews) and system rows also have a `ZMEDIAITEM` row with no file. So: a message gets an attachment when its media item has a `ZMEDIALOCALPATH`. A message of a media type (1 image, 2 video, 3 audio, 8 document, 11 GIF, 15 sticker) whose media item has no `ZMEDIALOCALPATH` gets a missing attachment. Other messages get no attachment.
- An attachment's file name is `<ZWAMEDIAITEM.Z_PK>-<file name of ZMEDIALOCALPATH>`. `kind` comes from the extension of `ZMEDIALOCALPATH`: `jpg jpeg png gif heic webp` image, `mp4 mov m4v 3gp` video, `opus ogg m4a aac mp3 caf amr wav` audio, else other. With no path, `kind` comes from the type: 1 and 15 image, 2 and 11 video, 3 audio, else other. For types 1, 2, 11 and 15, `name` is the file name, else `"attachment"`. For other types (8 document), `name` is `ZTITLE` when set, else the file name, else `"attachment"`. No local path: `missing: true`, `path: null`.
- Type 5 (location): text `Location: <lat>, <lon>` (6 decimals). With `ZTITLE` (the place name): `Location: <title> (<lat>, <lon>)`. Photos also carry coordinates. Only type 5 shows them.
- Type 4 (contact card): text `Contact: <ZVCARDNAME>`. Other types also fill `ZVCARDNAME` with an internal value. Only type 4 shows it.
- Type 14 (deleted): `unsent: true`.
- Type 6 and 10 (group and system events): `system: true`, sender `""`, text `ZTEXT` if set, else `group event` (6) or `system message` (10).
- Any other message with no text and no media item is skipped. The summary counts it as skipped.

Records: `Msg` gains `system: bool` (JSON key `system`). `messages` always sets `false`. Its HTML bytes do not change.

Pages:

- New templates `whatsapp-conversation.html` and `whatsapp-index.html`, same data as the messages templates.
- Look: a green header bar (`#008069`, white text), a warm light chat background (`#efeae2`), incoming bubbles white, outgoing bubbles light green (`#d9fdd3`), small grey time at the bottom right inside each bubble, sender name in color above each incoming bubble whose sender is not the chat title, system lines centered in a small pale pill. Dark mode: background `#0b141a`, incoming `#202c33`, outgoing `#005c4b`, header `#202c33`.
- Missing media shows `[missing: <name>]` as in messages.

Summary line: `<n> chats, <m> messages, <a> attachments (<x> missing, <y> failed), <s> skipped`.

## Left to the builder

- Test fixture: a small fake `ChatStorage.sqlite` built in `tests/e2e.rs` (one 1:1 chat with text, an image, a missing media item, a location and a deleted message; one group with two members, a push-name-only member and a group event), plus media files in the fixture backup.
- Docs: `docs/reference.md` section `### whatsapp`, the Output table row, the uses table row, README list.
