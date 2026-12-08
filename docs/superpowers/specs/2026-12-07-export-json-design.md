# Export: JSON beside every export

Step 2 of the export roadmap (see `AGENTS.md`). It goes on branch `export-2`.

## Why

- Scripts and other tools need the data in a form that a program can read. HTML, vCard and iCalendar are made for people and apps.
- The exporters will move into a separate crate later. JSON gives that crate one plain output.
- The later `OUT/index.html` page can read the JSON for its counts.

## Goals

- Every export always writes JSON. There is no flag.
- Each JSON file has the same grain as the file beside it: one per conversation, one per note, one per calendar.
- The JSON holds the same facts as the other file. Nothing is dropped.
- A backup and its extract give byte-identical JSON. The same backup always gives the same bytes.

## Non-goals

- No JSON input. No other formats (such as XML).
- No change to the HTML, CSV, vCard or iCalendar bytes, and no change to the summary lines.
- No new facts that the other files do not have, except where this spec names one.

## Approaches

- Picked: **records first.** Each exporter collects one list of records (`#[derive(Serialize)]` structs). The existing output and the JSON both come from that list, so they always agree.
- Not picked: serialize the HTML template data as it is. It is less work, but the dates are display text, and the JSON would change with each page design.

## Design

Files:

| Data | JSON file | Beside |
|---|---|---|
| contacts | `contacts/contacts.json` | `contacts.vcf` |
| messages | `messages/index.json` | `index.html` |
| messages | `messages/<chat>/conversation.json` | its `index.html` |
| calendar | `calendar/<title>-<id>.json`, `calendar/Orphaned.json` | each `.ics` |
| calls | `calls/calls.json` | `calls.csv` |
| voicemail | `voicemail/voicemail.json` | `voicemail.csv` |
| notes | `notes/index.json` | `index.html` |
| notes | `notes/<folder>/<note>/note.json` | its `index.html` |

Rules for every file:

- One top-level object. Its first key is `"version": 1`.
- Keys are `snake_case`. Pretty-printed with 2-space indent and a final newline, so `diff` and `git` show changes line by line.
- A time is RFC 3339 in the local time zone of the Mac, with its offset, to the second: `2026-12-07T14:03:00-08:00`. `TZ` changes it, as for the HTML and CSV. An all-day date is `YYYY-MM-DD`. A missing or invalid date is `null`.
- Text that is missing is `""`. A yes/no value is `true` or `false`. A count or duration is a number.
- A file path is relative to the JSON file. Attachments are not copied again.
- File mode 0600 and never over an existing file, like every export file (`export::write`).

Schemas:

- `contacts.json`: `{version, contacts: [{display_name, first, last, middle, prefix, suffix, organization, department, title, nickname, note, birthday, phones: [{label, value}], emails: [{label, value}], urls: [{label, value}], addresses: [{label, street, city, state, zip, country}], photo_jpeg_base64}]}`. `photo_jpeg_base64` is the same bytes as the vCard photo, or `null`. Order: as in `contacts.vcf`.
- `messages/index.json`: `{version, conversations: [{title, path, messages, last}]}`. `path` is `<chat>/conversation.json`. `messages` is the count. Order: as in `index.html`.
- `conversation.json`: `{version, title, participants: [..], messages: [{date, from_me, sender, text, unsent, reactions: [{emoji, sender}], attachments: [{path, name, kind, missing}]}]}`. `kind` is `image`, `video`, `audio` or `other`, as in the HTML. Order: as in the page.
- `calendar/<title>-<id>.json`: `{version, calendar, events: [{uid, summary, description, location, url, all_day, start, end, recurrence_id, recurrence}]}`. `location` is the joined place and address, as in the `.ics`. `recurrence` is `null` or `{frequency, interval, count, until}`, with `frequency` one of `daily`, `weekly`, `monthly`, `yearly`, and the same COUNT-over-UNTIL rule as the `.ics`. Order: as in the `.ics`.
- `calls.json`: `{version, calls: [{date, direction, answered, duration_s, type, number, name}]}`. The same values as the CSV, but `answered` is a boolean and `date` is RFC 3339. Order: as in the CSV.
- `voicemail.json`: `{version, voicemails: [{date, number, name, duration_s, trashed, file}]}`. `trashed` is a boolean. `file` is the audio file name, or `null` when it was not copied. Order: as in the CSV.
- `notes/index.json`: `{version, folders: [{name, notes: [{title, path, modified}]}]}`. `path` is `<folder>/<note>/note.json`. Order: as in `index.html`.
- `note.json`: `{version, title, folder, modified, text, html, attachments: [{path, type, missing}]}`. `text` is the plain text of the note, with no attachment marks (U+FFFC removed). `html` is the body that the page shows. `type` is the attachment's UTI. `path` is `attachments/<file>`, or `null` for an attachment that has no file (missing, a table, or an inline item). New fact: the list of attachments, which the HTML shows only inline.

## Left to the builder

- The record struct names and where the shared JSON helper lives (`src/export/mod.rs` is the default).
- Whether `serde` comes in directly with `derive`, or through an existing dependency. `serde_json` is a new dependency.
- Docs: `docs/reference.md` lists each JSON file and its fields. `README.md` and the uses table in `docs/reference.md` mention JSON.
