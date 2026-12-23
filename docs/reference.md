# ibt reference

Details for each job. For the short version, see the [README](../README.md). For the full clean-and-restore walkthrough, see [clean-restore.md](clean-restore.md). For a list of every command and option, see [commands.md](commands.md).

## Install details

Every push to `main` makes a patch release: v0.1.0, v0.1.1, and so on. The workflow tags the commit and lists the commits since the last release in the notes. `Cargo.toml` holds `MAJOR.MINOR.0-dev`. The workflow drops the suffix and takes the next patch, so a local build prints `0.2.0-dev` and a release prints no suffix. To start a new series, change it there, for example to `0.3.0-dev`. The binary is universal and not signed or notarized, so a browser download needs `xattr -d com.apple.quarantine ibt`. To run from a clone without installing, use `cargo run -r --` in place of `ibt`.

## Setup

### Check your setup

`doctor` finds the problems that make a backup, repack or restore fail or crawl:

```sh
ibt doctor "$HOME/Library/Application Support/MobileSync/Backup"
```

| Check | Result if it fails |
|---|---|
| Find My is on (Activation Lock) | warning: restore refuses, and an erase asks for the Apple ID |
| Backup encryption is off | warning: `backup` sets a password on a terminal, else it stops |
| Wi-Fi backups are off | note: `backup` offers to turn them on |
| The device is on Wi-Fi only, or on USB 2 (480 Mb/s) or slower | warning: everything is slow |
| `ibt` cannot read the folder | error: give Terminal Full Disk Access |
| The folder is not on APFS, or a test clone fails | error: `repack` and backup snapshots need APFS clones |
| Free space is less than the device data + 10% | warning |

### Pick the backup

Commands that read a backup (`info`, `ls`, `du`, `extract`, `export`, `verify`, `check-repack`, `scan`, `audit`, `detect`, `repack`) use the first of these:

1. `-b DIR`. It can go before or after the command name: `ibt -b "$B" verify` and `ibt verify -b "$B"` do the same thing.
2. `IBT_BACKUP`, an environment variable.
3. The current folder.

DIR is the folder named by the device UDID, the one that holds `Manifest.plist`. Finder keeps these folders in `~/Library/Application Support/MobileSync/Backup/`. `ibt` checks for `Manifest.plist` before it asks for the password.

`info`, `ls`, `du`, `scan`, `audit` and `export` also take an extract folder as DIR. They need no password. `ls -l` shows `p-` for the protection class there, because `index.tsv` does not record it.

`ls` and `extract` fail with `no entries match` when the filter selects nothing. `extract` then writes nothing. `scan` fails when `--domain` or `--max-size` leaves no files to search.

`doctor`, `devices`, `backup` and `restore` do not take `-b`. `doctor` and `devices` do not take `--tmp`. They fail if you give them. `IBT_BACKUP` and `IBT_TMPDIR` do not cause this error.

### Backup password

Every command that opens a backup needs its password. `ibt` takes it from the first of these that is set:

1. `IBT_PASSWORD`, an environment variable.
2. `IBT_PASSWORD_FILE`, a file that holds the password.
3. A prompt.

Set it once per shell. `read -s` keeps it out of your shell history:

```sh
read -s IBT_PASSWORD && export IBT_PASSWORD
```

### Temp files

crabapple writes a decrypted copy of `Manifest.db` to a temp file. `Manifest.db` is the index of the backup. It holds file names, paths, sizes and wrapped file keys, but no file contents. On an iPad with 160,000 entries, it is about 250 MB.

Each `ibt` process makes its own temp folder with `mkdtemp`. The folder has a random name, and only you can read it. `ibt` deletes it when the command ends. A process that you kill with Ctrl-C leaves its folder behind.

To keep these files off the system disk, set `IBT_TMPDIR` to a folder on an encrypted volume.

## Clean a backup

Some files and settings survive every restore. The MYbloXX PAC proxy is one example: an old jailbreak ad blocker that hides in `ManagedPreferencesDomain`. "Reset Network Settings" does not clear it. To remove such leftovers, you edit a backup and restore it.

The full steps, from backup to restore, are in [clean-restore.md](clean-restore.md).

```sh
B="$HOME/Library/Application Support/MobileSync/Backup/<UDID>"

ibt -b "$B" verify                               # backup complete, password right, ibt can rewrite it
ibt -b "$B" detect mybloxx                       # report only (alias: myxxdev)
ibt -b "$B" repack "$B.clean" --detect mybloxx   # write a clean copy, then verify it

# Manual changes, instead of or on top of a rule:
ibt -b "$B" repack "$B.clean" --delete DOMAIN/PATH --edit 'DOMAIN/PATH:Key/Path=false'
```

You can work in Finder's backup folder. Terminal needs Full Disk Access to read it. `repack` writes the clean copy next to the original. Then you swap the two folders and restore. If the backup is your only real backup, keep the original until the restored device works.

`--delete` takes three forms:

- `DOMAIN/FILE` deletes one file.
- `DOMAIN/DIR` deletes the folder and everything in it.
- `DOMAIN` deletes the whole domain, for example all data of one app: `--delete AppDomain-com.spotify.client`.

`--edit FILE:KEY` removes a key from a plist. `--edit FILE:KEY=VALUE` sets it. A value of `true` or `false` becomes a boolean, a number becomes an integer, and anything else becomes a string. `KEY` is a path such as `NetworkServices/<id>/Proxies`. `scan` prints these paths for you.

To see what a target covers before you delete it, run `ibt -b "$B" ls TARGET`.

### How repack works

1. `check-repack` decrypts `Manifest.db`, encrypts it again with the same key and compares the result with the original. The two must match byte for byte. A match proves that the password is right and that `ibt` encrypts the same way as iOS. Run it first, or run `verify`, which also runs it.
2. `repack` clones the backup with `clonefile`, an APFS feature. The clone copies no data, so it takes seconds and almost no space. OUT must be on the same volume as the backup.
3. It changes only the targeted files and `Manifest.db`. An edited plist keeps its file key and its encoding, and `repack` updates the size that `Manifest.db` records for it. The edited files stay encrypted on disk.
4. It reopens OUT and checks each change. If any step fails, it deletes OUT, so you cannot restore a half-written backup.

### Detection rules

A detection rule knows where one kind of leftover hides and how to remove it. `detect` prints what a rule finds. `repack --detect` applies the fixes.

| Rule | What it removes |
|---|---|
| `mybloxx` (alias `myxxdev`) | The MYbloXX PAC proxy, the "supervised" flag it sets, and its tweak settings files. It follows [beer-psi's guide](https://gist.github.com/beer-psi/9bc6ea49bb3d7076990e46fe473c8a9a). It deletes the managed proxy file only if the file mentions MYbloXX, because a real device management profile can also write there. |

Each rule is one module in `src/detect/`. To add a rule, add a module and one `Rule` variant.

To find leftovers that no rule knows yet, search the decrypted contents:

```sh
ibt -b "$B" scan mybloxx myxxdev                 # plists print exact key paths for --edit
```

## Extract a backup

Use this to keep your data as files that you can browse and back up: messages, photos, app data and settings. For a step-by-step setup, see [export.md](export.md).

The extract folder is plaintext and holds all of your private data. Put it inside an encrypted disk image (the vault). [export.md](export.md) shows how to create the vault, keep temp files in it, and browse it read-only.

```sh
ibt -b "$B" extract /Volumes/ibt-vault/<UDID>-<date>       # everything
```

### List and pick files

`ls` and `extract` take the same filter. With no filter, they cover every entry.

```sh
ibt -b "$B" ls '*.plist' --domain HomeDomain          # glob over DOMAIN/PATH; * crosses /
ibt -b "$B" ls --domain 'AppDomain-*' --kind file     # domain exact or glob; kind file|dir|link
ibt -b "$B" ls -l 'HomeDomain/Library/SMS/sms.db*'    # -l adds kind, protection class and size
ibt -b "$B" extract OUT 'HomeDomain/Library/SMS/*'    # extract only what matches

# Save a list, edit it, then extract exactly those files:
ibt -b "$B" ls 'HomeDomain/Library/SMS/*' > list.txt
ibt -b "$B" extract OUT --list list.txt               # or pipe: ... ls ... | ibt ... extract OUT --list -
```

- A pattern with `*` or `?` is a glob over the whole `DOMAIN/PATH`. A pattern without them matches any part of the name.
- Several patterns and `--list` combine with "or".
- `--domain` and `--kind` must also match.
- `ls -l` shows the data protection class of each file as `p1` to `p4`. Class 1 files are why a restore needs a device without a passcode. The [command reference](commands.md#protection-class) explains each class.

### What extract writes

`extract` keeps the data apart from the files that describe it:

```
OUT/
  files/<domain>/<path>                      the decrypted files and folders, with their created and modified dates
  index.tsv                                  every entry, with its status
  Manifest.db                                the backup's index, decrypted: metadata and wrapped keys of every entry
  Manifest.plist, Info.plist, Status.plist   copied from the backup: app list, device, backup date
  exports/<data>/                            optional: app data from `ibt -b OUT export OUT/exports`
```

OUT must not be a backup folder or a folder in one. `extract` refuses it and writes nothing. A later `extract` into the same OUT does not touch export folders.

In `index.tsv`, a tab, line break or backslash in a file name is written as `\t`, `\n` or `\\`. Each entry has one of these statuses:

- `ok`: the file decrypted, and its size matches the manifest.
- `size-diff`: a live SQLite file changed after iOS recorded its size. The content is fine.
- `not-local`: an iCloud Drive file that was not on the device. The backup has no bytes for it.
- `fail`: the file did not decrypt.

Without `IBT_TMPDIR`, `extract` puts its temp folder in `OUT/.ibt-tmp/`, inside the vault.

## Export app data

`export` turns app databases into files that open anywhere. `extract` copies every file as it is. `export` reads the databases and writes a vCard, HTML and so on. The output is plaintext: put it inside the vault.

An export from an `extract` folder on the same APFS volume clones the files it copies. A clone uses almost no extra space. On another volume, ibt copies the bytes.

The bytes are the same either way. The modified time can differ. A clone keeps the modified time of the file in the extract folder. A copy gets the time of the copy. Photos with a date always get the photo date.

| To do this | Export | Then open |
|---|---|---|
| Read and keep your messages | `messages` | `messages/index.html` in a web browser |
| Move contacts to another phone or app | `contacts` | Import `contacts/contacts.vcf` into Contacts, Google Contacts or Outlook |
| Move calendars | `calendar` | Import each `.ics` file into Calendar or Google Calendar |
| Move your to-do lists | `reminders` | Import each `.ics` file into Reminders, Tasks or another to-do app |
| Sort or search your call history | `calls` | `calls/calls.csv` in Numbers, Excel or Google Sheets |
| Keep your voicemail | `voicemail` | The `.amr` audio in a player that can play AMR, such as VLC. `voicemail.csv` lists each message. |
| Read and keep your notes | `notes` | `notes/index.html` in a web browser |
| Read and keep your WhatsApp chats | `whatsapp` | `whatsapp/index.html` in a web browser |
| Keep your voice memos | `voice-memos` | The `.m4a` and `.qta` audio in a player. `voice-memos.csv` lists each memo. |
| Import your Safari bookmarks into another browser | `safari` | Import `safari/bookmarks.html` in Chrome, Firefox or Edge. The Reading List is a folder in it. |
| Look up a page you visited | `safari` | Open `safari/history.csv` in a spreadsheet. One row per visit. |
| Chart your steps, heart rate, sleep and workouts | `health` | `health/daily.csv` and the other CSV files in a spreadsheet. Open a route `.gpx` in a map app. Not in `--all`. |
| Move your saved website passwords to another password manager | `passwords` | Import `passwords/passwords.csv` into Apple Passwords, 1Password or Bitwarden, then delete it. Not in `--all`. |
| Keep your photos and videos | `photos` | The files in `photos/<year>/` in any viewer. `photos.csv` lists dates, places and albums. Not in `--all`. |
| Read the data from a script | any type | the `.json` files |

The input can be a recent backup or an old one from a phone that you no longer have.

```sh
ibt -b "$B" export /Volumes/vault/apps --all --estimate   # size of each type, writes nothing
ibt -b "$B" export /Volumes/vault/apps --all        # every data type the backup has, except health, passwords and photos
ibt -b "$B" export /Volumes/vault/apps contacts     # only these
ibt -b "$B" export /Volumes/vault/apps messages     # alias: sms
ibt -b "$B" export /Volumes/vault/apps calendar
ibt -b "$B" export /Volumes/vault/apps reminders
ibt -b "$B" export /Volumes/vault/apps calls
ibt -b "$B" export /Volumes/vault/apps voicemail
ibt -b "$B" export /Volumes/vault/apps notes
ibt -b "$B" export /Volumes/vault/apps whatsapp
ibt -b "$B" export /Volumes/vault/apps voice-memos
ibt -b "$B" export /Volumes/vault/apps safari
ibt -b "$B" export /Volumes/vault/apps health       # not in --all
ibt -b "$B" export /Volumes/vault/apps passwords    # not in --all, plain text
ibt -b "$B" export /Volumes/vault/apps photos       # not in --all
```

`-b` takes a backup or an extract folder. An extract folder needs no password, except for `passwords`. Both give byte-identical output.

OUT can be an extract folder or a folder in it. This is the usual way to keep exports beside an extract:

```sh
ibt -b "$O" export "$O/exports" --all
```

`export` never changes `index.tsv`, `Manifest.db`, the plists or `files/`. `ls`, `info` and `audit` on the extract folder give the same output after it. OUT must not be a backup folder, a folder in a backup, or a folder in the `files/` of any extract folder. `export` refuses it and writes nothing.

| Data | Source in the backup | Output |
|---|---|---|
| `contacts` | `HomeDomain/Library/AddressBook/AddressBook.sqlitedb` | `contacts/contacts.vcf` and `contacts.json` |
| `messages` | `HomeDomain/Library/SMS/sms.db`, attachments in `MediaDomain/Library/SMS` | `messages/index.html` and `index.json`, one folder per conversation |
| `calendar` | `HomeDomain/Library/Calendar/Calendar.sqlitedb` | `calendar/<title>-<id>.ics` and `.json`, one pair per calendar |
| `reminders` | `AppDomainGroup-group.com.apple.reminders/Container_v1/Stores/Data-<id>.sqlite`, one per account | `reminders/<list>.ics` and `.json`, one pair per list |
| `calls` | `HomeDomain/Library/CallHistoryDB/CallHistory.storedata` | `calls/calls.csv` and `calls.json` |
| `voicemail` | `HomeDomain/Library/Voicemail/voicemail.db`, audio in `HomeDomain/Library/Voicemail/<id>.amr` | `voicemail/voicemail.csv`, `voicemail.json` and the audio files |
| `notes` | `AppDomainGroup-group.com.apple.notes/NoteStore.sqlite`, attachments in `AppDomainGroup-group.com.apple.notes/Accounts` | `notes/index.html` and `index.json`, one folder per note |
| `whatsapp` | `AppDomainGroup-group.net.whatsapp.WhatsApp.shared/ChatStorage.sqlite`, media in `AppDomainGroup-group.net.whatsapp.WhatsApp.shared/Message` | `whatsapp/index.html` and `index.json`, one folder per chat |
| `voice-memos` | `AppDomainGroup-group.com.apple.VoiceMemos.shared/Recordings/CloudRecordings.db`, audio in `AppDomainGroup-group.com.apple.VoiceMemos.shared/Recordings` | `voice-memos/voice-memos.csv`, `voice-memos.json` and the audio files |
| `safari` | `HomeDomain/Library/Safari/Bookmarks.db` and `History.db` | `safari/bookmarks.html`, `bookmarks.json`, `history.csv` and `history.json` |
| `health` | `HealthDomain/Health/healthdb_secure.sqlite`, source names in `HealthDomain/Health/healthdb.sqlite` | `health/<type>.csv` and `.json` per type, `daily.csv`, `daily.json`, `workouts.csv`, `workouts.json` and `routes/<start>-<activity>.gpx` |
| `passwords` | `KeychainDomain/keychain-backup.plist`, keys from the keybag in `Manifest.plist` | `passwords/passwords.csv` and `passwords.json` |
| `photos` | `CameraRollDomain/Media/PhotoData/Photos.sqlite`, originals in `CameraRollDomain/Media` | `photos/<year>/` files, `photos.csv` and `photos.json` |

Name the data to export, or pass `--all` for every type except `health`, `passwords` and `photos`. Health data can be millions of rows, passwords are every saved password in plain text, and photos are often tens of GB, so you must name them. `--all` and a DATA name cannot be used together. With neither, `export` stops with `name the data to export, or use --all` before it asks for a password or creates a folder. Exports can be very large, so nothing runs by default.

`export` first prints a size estimate for the selected types, from the backup's file list. It decrypts nothing but Manifest.db. `--estimate` prints it and stops: nothing is made in OUT, and a backup without the data does not fail.

```
estimate (from the backup list, can be a little high):
  contacts   140 MB
  messages   76.0 GB
  calls      not in this backup
  total      76.2 GB
  health     not in --all (820 MB)
  passwords  not in --all (1 MB)
  photos     not in --all (48.3 GB)
```

With `--all`, the last lines show the size of each type that `--all` leaves out. It is not in the total.

The estimate adds up every file the exporter can read. An export can skip files, for example attachments that no message links to, so the real size can be smaller. Sizes use decimal units (1 kB = 1000 B), like Finder. Sizes below 1 GB are rounded down.

Each data type gets its own folder, `OUT/<data>`. After the estimate, `export` prints one line per type to stdout and then `done -> OUT`. The lines hold counts only, never names or text. A type that fails prints `<data>: FAIL <reason>` to stderr. If `OUT/<data>` exists, that type fails and the rest still run. If the backup has none of the selected data, `export` stops before it writes anything. If a type fails, the exit status is non-zero and its half-written folder is removed.

If the disk fills up, ibt stops that type. It removes the folder of that type and prints `<data>: FAIL the disk is full`. The other types still run. Check the free space with `--estimate` first.

### Index

After each run, `export` writes `OUT/index.html` and `OUT/index.json`. Open `index.html` to start. It lists every type folder in OUT, from this run and from earlier runs. Each row links the main file of the type and shows its counts. `--estimate` writes no index.

| Data | Link | Counts |
|---|---|---|
| `contacts` | `contacts/contacts.vcf` | `contacts` |
| `messages`, `whatsapp` | `<data>/index.html` | `conversations`, `messages` |
| `calendar` | `calendar/`, and each `.ics` file | `calendars`, `events` |
| `reminders` | `reminders/`, and each `.ics` file | `lists`, `reminders` |
| `calls` | `calls/calls.csv` | `calls` |
| `voicemail` | `voicemail/voicemail.csv` | `voicemails` |
| `notes` | `notes/index.html` | `notes` |
| `voice-memos` | `voice-memos/voice-memos.csv` | `voice_memos` |
| `safari` | `safari/bookmarks.html` | `bookmarks`, `folders`, `reading_list`, `history_visits` |
| `health` | `health/daily.csv` | `samples`, `types`, `workouts` |
| `passwords` | `passwords/passwords.csv` | `passwords` |
| `photos` | `photos/photos.csv` | `photos`, `videos` |

The counts come from the JSON of each type. A JSON file that is missing or cannot be read gives counts of 0.

`index.json`: `{version, exports: [{type, path, counts}]}`. `path` is relative to OUT. `counts` maps each name in the table to a number.

The first line of `index.html` is `<!-- ibt export index -->`. `export` replaces the index only if `index.html` starts with that line and `index.json` is absent or has `"version": 1` and an `exports` list. If OUT has another `index.html` or `index.json`, `export` does not change it, writes no index, and prints `index: not written: OUT has an index file that export did not write` to stderr. The run does not fail. If OUT is an extract folder, the index links only to the type folders, never into `files/`.

### JSON

Every export also writes JSON beside its other files. There is no flag. A backup and its extract folder give the same bytes.

- One top-level object. Its first key is `"version": 1`.
- Keys are `snake_case`. The file is pretty-printed with 2-space indent and a final newline.
- A time is RFC 3339 in the local time zone of the Mac, with its offset, to the second: `2026-12-07T14:03:00-08:00`. `TZ` changes it. A photo date uses the photo's own offset when the library has one. A missing or invalid date is `null`.
- Missing text is `""`. A yes/no value is `true` or `false`. A count or duration is a number.
- An all-day date is `YYYY-MM-DD`.
- A file path is relative to the JSON file.

The fields of each file are listed under its data type.

### contacts

Output: `contacts/contacts.vcf`, vCard 3.0, one card per contact in address book order. `contacts/contacts.json` holds the same contacts.

Fields: name, organization and department, job title, nickname, note, birthday, phone numbers, emails, addresses, URLs and the photo. A label such as Mobile or Home becomes `TYPE=`. The photo is the full-size image, else the thumbnail.

JSON: `contacts/contacts.json` is `{"version": 1, "contacts": [...]}`, in the vCard order. Each contact has `display_name`, `first`, `last`, `middle`, `prefix`, `suffix`, `organization`, `department`, `title`, `nickname`, `note`, `birthday`, `phones`, `emails`, `urls`, `addresses` and `photo_jpeg_base64`. `phones`, `emails` and `urls` are lists of `{label, value}`. `addresses` is a list of `{label, street, city, state, zip, country}`. `label` is empty when the contact has none. `birthday` is `YYYY-MM-DD` or `null`. `photo_jpeg_base64` is the vCard photo bytes in base64, or `null`.

Known limits:

- Related names, instant messaging accounts, social profiles and custom dates are not exported.
- A contact with no name uses its organization as the display name.
- The photo is labeled JPEG without a check of the bytes.

### messages

`sms` is an alias. The command reads iMessage and SMS from `sms.db` and its `-wal`, with the `imessage-database` crate.

```
messages/index.html                                  all conversations, newest first
messages/index.json                                  the same list as JSON
messages/<title>-<chat id>/index.html                one conversation, oldest message first
messages/<title>-<chat id>/conversation.json         the same conversation as JSON
messages/<title>-<chat id>/attachments/<id>-<name>   the attachment files, copied as they are
messages/Orphaned/index.html                         messages that belong to no chat, if any
```

`index.html` lists each conversation with its title, its message count and the date of its last message. Click a title to open the conversation.

A conversation page shows the participants and then each message: the sender, the date and time, the text and the attachments. The sender is `Me` for your messages. For others it is the contact name, else the phone number or email. An image, video or audio attachment plays in the page. Other files are links. Tapbacks show under the message they react to, as `<emoji> <sender>`. An unsent message shows `(unsent)`.

The title is the group name, else the participant names. Chats with the same people on iMessage and SMS become one conversation. A message in both chats shows once. Times use the local time zone of the Mac. Set `TZ` to change it.

JSON: `index.json` is `{"version": 1, "conversations": [...]}`, in the `index.html` order. Each conversation has `title`, `path`, `messages` and `last`. `path` is `<folder>/conversation.json`. `messages` is the message count. `last` is the date of the last message. `conversation.json` is `{"version": 1, "title", "participants", "messages": [...]}`, in the page order. Each message has `date`, `from_me`, `sender`, `text`, `unsent`, `system`, `reactions` and `attachments`. `system` is `true` for a group or system event. It is always `false` here. A reaction is `{emoji, sender}`. An attachment is `{path, name, kind, missing}`. `path` is `attachments/<id>-<name>`, or `null` when the file was not copied. `kind` is `image`, `video`, `audio` or `other`. `missing` is `true` when the file was not copied. Dates are RFC 3339 in the local time zone, or `null` when missing. Paths are not URL-encoded.

Known limits:

- No conversion: HEIC, CAF and AMR files are copied as they are. Some browsers cannot show them.
- An attachment that is not in the backup (iCloud only, or its blob is gone) shows `[missing: <name>]`. The summary line counts it as missing.
- An attachment that cannot be read or decrypted also shows `[missing: <name>]`. The summary line counts it as failed, and stderr gets `messages: attachment <id>: <error kind>`. The export goes on and exits 0.
- An edited message shows its final text only. The edit history is not shown.
- The page layout is built in. There is no flag to use your own templates.
- Polls, app messages, link previews and stickers show only their text and attachments.
- System rows, such as a group rename or a member change, show as empty messages.

### calendar

Output: one iCalendar file per calendar that has events, `calendar/<title>-<id>.ics`. `<id>` is the calendar's row number, so two calendars with the same title do not collide. An event whose calendar row is missing goes to `calendar/Orphaned.ics`, and that file counts as a calendar. The summary line also counts skipped events: the start date is missing or not a date, or an all-day end date is out of range.

Fields: UID, summary, description, location (with its address), URL, start and end, and the recurrence. Times are UTC. An all-day event gets dates, and its end is the day after the last day, as iCalendar wants. A moved occurrence of a repeating event is its own event with `RECURRENCE-ID` and the UID of the series. For an all-day event, `RECURRENCE-ID` is a date. Hidden events are left out. Events are sorted by start. `DTSTAMP` is the start time, so the same backup always gives the same file.

JSON: each `.ics` has a `.json` file with the same name, such as `calendar/Work-1.json` and `calendar/Orphaned.json`. It is `{"version": 1, "calendar": "<title>", "events": [...]}`, with the events in the `.ics` order. Each event has `uid`, `summary`, `description`, `location`, `url`, `all_day`, `start`, `end`, `recurrence_id` and `recurrence`. `location` is the place and address, joined as in the `.ics`. Timed events use RFC 3339 for `start`, `end` and `recurrence_id`. All-day events use `YYYY-MM-DD`. For an all-day event, `end` is the last day as iOS stores it, not the day after that the `.ics` uses. `end` and `recurrence_id` are `null` when missing. `recurrence` is `null` or `{frequency, interval, count, until}`. `frequency` is `daily`, `weekly`, `monthly` or `yearly`. `count` and `until` are `null` when unset, and `until` is `null` when `count` is set. `until` follows the date type of `start`.

Known limits:

- Recurrence rules keep the frequency, interval, and the count or the end date. If iOS stores both, the count is kept, because iCalendar allows only one. The day rules (every second Tuesday, the 15th of the month) are lost, so such an event repeats on the wrong days.
- If an event has more than one recurrence rule, only the first is exported.
- Deleted occurrences of a repeating event are not exported (no `EXDATE`). A cancelled occurrence comes back.
- Alarms and attendees are not exported. Reminders have their own export.

### reminders

Output: one iCalendar file per list, `reminders/<list>.ics`. Each reminder is a `VTODO`. Two lists with the same name (also when only the case differs) get `-2`, `-3` and so on. A list with no reminders still gets a file. Deleted lists, deleted reminders and smart lists are left out. The summary line is `<n> reminders in <l> lists (<c> completed)`.

Fields: UID, summary, notes (`DESCRIPTION`), due date, start date, status, completion date, created, priority and the parent of a subtask (`RELATED-TO`). Times are UTC. An all-day reminder gets dates. `PRIORITY` is 1 (high), 5 (medium) or 9 (low), and is left out for none. A reminder with no stored id gets `reminder-<row>`. `DTSTAMP` is the created date, so the same backup always gives the same file.

JSON: each `.ics` has a `.json` file with the same name. It is `{"version": 1, "list": "<name>", "reminders": [...]}`. Each reminder has `title`, `notes`, `due`, `all_day`, `start`, `completed`, `completed_date`, `created`, `priority`, `flagged` and `parent`. Timed values use RFC 3339. `due` and `start` of an all-day reminder use `YYYY-MM-DD`. A missing date is `null`. `completed_date` is `null` when the reminder is not completed. `priority` is the number iOS stores (0, 1, 5 or 9). `flagged` is only in the JSON. `parent` is the UID of the parent reminder, or `null`.

The source is every `Data-<id>.sqlite` store in the Reminders group, one per account. Their lists are merged.

Not exported: alarms, repeat rules, attachments, tags, sections and the members of shared lists.

### calls

Output: `calls/calls.csv`, one row per call, with this header:

```
date,direction,answered,duration_s,type,number,name
```

- `date`: local time of the Mac, `YYYY-MM-DD HH:MM:SS`. Set `TZ` to change it.
- `direction`: `out` or `in`.
- `answered`: `yes` or `no`.
- `duration_s`: whole seconds, rounded down.
- `type`: `phone`, `facetime-video` or `facetime-audio`. Any other call type shows as its number.
- `number`: the phone number or email as the phone stored it.
- `name`: the contact name for that number or email, else empty.

JSON: `calls/calls.json` is `{"version": 1, "calls": [...]}`. Each call has `date`, `direction`, `answered`, `duration_s`, `type`, `number` and `name`, with the same values and order as the CSV. `answered` is `true` or `false`. `date` is RFC 3339 or `null`.

Rows are sorted by date. A call with a missing or invalid date has an empty `date` field and comes last. The summary line counts these calls. With no calls, `calls.csv` holds the header only. A field with a comma, a quote or a line break is quoted, as CSV wants.

Known limits:

- Names match on the last 10 digits of a number, so two numbers that differ only in the country code give the same name.
- A call with no address has an empty `number`.

### voicemail

Output: the audio files and `voicemail/voicemail.csv`, one row per voicemail.

```
voicemail/<date>-<name or number>-<id>.amr    the audio, copied as it is
voicemail/voicemail.csv                       date,number,name,duration_s,trashed,file
```

- `date`: local time of the Mac, `YYYY-MM-DD HH:MM:SS`. Set `TZ` to change it. In the file name it is `YYYY-MM-DD_HHMM`.
- `number`: the sender as the phone stored it.
- `name`: the contact name for that number, else empty. The file name uses the number when there is no name.
- `duration_s`: whole seconds, rounded down.
- `trashed`: `yes` for a voicemail in the Deleted folder. It is exported like the others.
- `file`: the audio file name, or empty when the audio is not in the backup.

JSON: `voicemail/voicemail.json` is `{"version": 1, "voicemails": [...]}`. Each voicemail has `date`, `number`, `name`, `duration_s`, `trashed` and `file`, in the CSV order. `trashed` is `true` or `false`. `date` is RFC 3339 or `null`. `file` is the audio file name beside the JSON, or `null` when the audio is not in the backup.

Rows are sorted by date. A voicemail with a missing or invalid date has an empty `date` field, `unknown-date` in its file name, and comes last. `voicemail.csv` is written even when no audio is in the backup. With no voicemails it holds the header only.

The summary line counts voicemails, missing audio, failed audio and voicemails without a date. Audio that is not in the backup is missing. Audio that cannot be read or decrypted is failed: stderr gets `voicemail: audio <id>: <error kind>`, the export goes on and exits 0. Both leave `file` empty.

Known limits:

- AMR is not converted. Some players cannot open it.
- Transcripts are not exported.

### notes

Output: one HTML page per note, in one folder per Notes folder, with the note's attachments beside it.

```
notes/index.html
notes/index.json
notes/<folder>/<title>-<id>/index.html
notes/<folder>/<title>-<id>/note.json
notes/<folder>/<title>-<id>/attachments/<n>-<name>
```

- `index.html`: the Notes folders by name. Each folder lists its notes, newest modified first. `index.json` and `note.json` hold the same data as JSON.
- `<folder>`: the Notes folder name. A note with no folder, or whose folder is missing, goes to `notes/Notes`. Notes in Recently Deleted are exported too. They go to the folder named by that folder's title, like any other folder.
- `<title>`: the note title. A note with no title is named `_-<id>`.
- `<id>`: the note's row number. Two notes with the same title do not collide.
- `<n>`: the attachment's position in the note. `<name>`: its file name.

The page keeps:

- Titles, headings and subheadings.
- Bold, italic, underline, strikethrough, superscript, subscript and text color.
- Bulleted, dashed and numbered lists. Checklists show ☐ or ☑.
- Monospaced text, block quotes, alignment and indent.
- Links. Only `http`, `https`, `mailto` and `tel` links are links. Other links show as text.
- Hashtags, mentions and inline links, as their text.
- Images, audio, video, PDFs, scans and other files. They are copied as they are, without conversion.
- Drawings, as the image that Notes saved with them.
- Tables, as HTML tables. Cell text is kept. Line breaks in a cell are kept.

The page's modified time is the note's modified date, or its created date if there is no modified date. If neither is a date, the page keeps the time it was written.

The summary line counts notes written, attachment files, locked notes and unreadable notes. A locked note (password protected) is skipped. A note whose data cannot be decoded is skipped and counted as unreadable. An attachment whose file is not in the backup counts as missing. One that cannot be read or decrypted counts as failed and shows its note's row number on stderr. A missing or failed attachment shows `[missing: <type>]` on the page. A drawing that is not in the backup shows `[drawing not in backup]`. iOS often keeps a drawing only in iCloud. Open the note on the device, then back up again. A table that cannot be read also counts as a failed attachment, but the page shows `[table]` for it. None of these stop the export.

JSON: `index.json` is `{"version": 1, "folders": [...]}`, in the `index.html` order. Each folder has `name` and `notes`. Each note has `title`, `path` and `modified`. `path` is `<folder>/<title>-<id>/note.json`. `note.json` is `{"version": 1, "title", "folder", "modified", "text", "html", "attachments": [...]}`. `text` is the plain text of the note, without the attachment marks (U+FFFC). `html` is the body that the page shows. `attachments` lists each attachment in note order, also the ones the page shows inline. An attachment is `{path, type, missing}`. `type` is the attachment's UTI. `path` is `attachments/<n>-<name>`, or `null` when no file was copied. A table, a link, a hashtag or a mention has no file. `missing` is `true` when the summary line counts the attachment as missing or failed. A table that cannot be read is `missing` too. Dates are RFC 3339 in the local time zone, or `null` when missing. Paths are not URL-encoded. The JSON files keep the time they were written.

Known limits:

- A drawing is exported as its saved image, not as strokes. A drawing with no saved image shows as missing.
- Cell formatting in tables is not kept. A cell shows plain text.
- A table that cannot be read shows `[table]`.
- Indent is a margin. Nested lists are not nested.
- A block quote is dropped on list items and monospaced text.
- Fonts and highlight colors are not kept.
- Locked notes are skipped. The backup holds them encrypted.
- Unreadable notes are skipped.
- iOS 8 and older (`notes.sqlite`) are not supported. The command reports `not in this backup`.

### whatsapp

Output: one HTML page per chat, with its media beside it. The layout and the JSON are the same as `messages`.

```
whatsapp/index.html                                  all chats, newest first
whatsapp/index.json                                  the same list as JSON
whatsapp/<title>-<chat id>/index.html                one chat, oldest message first
whatsapp/<title>-<chat id>/conversation.json         the same chat as JSON
whatsapp/<title>-<chat id>/attachments/<id>-<name>   the media files, copied as they are
```

The source is `ChatStorage.sqlite` in `AppDomainGroup-group.net.whatsapp.WhatsApp.shared`. Media files come from the `Message` folder of the same domain.

A chat page shows each message: the sender, the time, the text and the media. The pages use WhatsApp-like colors. They follow the light or dark mode of the browser.

- Text shows as text. An image, video or audio file plays in the page. Other files are links.
- The caption of a photo, video, GIF or sticker shows as its text. The attachment name is the file name. A document shows its own name.
- A location shows `Location: <latitude>, <longitude>`, with 6 decimals. If the location has a place name, it shows `Location: <place> (<latitude>, <longitude>)`.
- A contact card shows `Contact: <name>`.
- A deleted message shows `This message was deleted`. In JSON, `unsent` is `true`.
- A group or system event shows as a centered line. In JSON, `system` is `true` and `sender` is `""`. With no text, it shows `group event` or `system message`.
- A photo, video, audio, document, GIF or sticker whose file is not on the phone shows `[missing: <name>]`.
- A link preview has no file. It shows only its text.
- A message with no text and no media is skipped. The summary line counts it.

Names:

- The sender is `Me` for your messages.
- For others, the name is the contact name for the phone number. Else it is the name in the group member list. Else it is the WhatsApp profile name. Else it is `+<number>`.
- An `@lid` sender with no name shows the raw JID, for example `123456789@lid`. The digits of an `@lid` JID are not a phone number.
- In a group, a message with no member row and no number shows `Unknown`.
- A chat page shows the sender above each incoming message whose sender is not the chat title.
- The title of a one-to-one chat is the contact name, else the chat name in WhatsApp. The title of a group is the group name.
- The participants of a group are its members.

A chat with no messages writes no folder. A removed chat is not exported. Status updates and broadcast lists are not exported. The summary line is `<n> chats, <m> messages, <a> attachments (<x> missing, <y> failed), <s> skipped`. An attachment that cannot be read or decrypted counts as failed, and stderr gets `whatsapp: attachment <id>: <error kind>`.

JSON: the same as `messages`. `reactions` is always empty.

Known limits:

- Calls, reactions, edit history, polls and status updates are not exported.
- Files are copied as they are. Opus voice notes do not play in some browsers.
- The page layout is built in. There is no flag to use your own templates.

### voice-memos

Output: the audio files and `voice-memos/voice-memos.csv`, one row per recording.

```
voice-memos/<date>-<title>-<id>.m4a     the audio, copied as it is (`.qta` for some recordings)
voice-memos/voice-memos.csv             date,title,duration_s,file
voice-memos/voice-memos.json            the same list as JSON
```

- `date`: local time of the Mac, `YYYY-MM-DD HH:MM:SS`. Set `TZ` to change it. In the file name it is `YYYY-MM-DD_HHMM`.
- `title`: the name of the recording in Voice Memos.
- `duration_s`: whole seconds, rounded down.
- `file`: empty when the audio is not in the backup. iOS can keep a recording only in iCloud.

JSON: `{"version": 1, "voice_memos": [{date, title, duration_s, file}]}`. `date` is RFC 3339 in the local time zone. `file` is `null` when no audio was copied. Rows are in date order.

A recording with a missing or invalid date has an empty `date` field, `unknown-date` in its file name, and comes last.

The source is `CloudRecordings.db` in `AppDomainGroup-group.com.apple.VoiceMemos.shared`. Folder names are encrypted in the database, so folders are not exported. The summary line is `<n> voice memos (<x> missing, <y> failed)`.

Audio that is not in the backup is missing. Audio that cannot be read or decrypted is failed: stderr gets `voice-memos: audio <id>: <error kind>`, and the export goes on. Both leave `file` empty.

### safari

Output: `safari/bookmarks.html`, `safari/bookmarks.json`, `safari/history.csv` and `safari/history.json`.

```
safari/bookmarks.html    Netscape bookmark file, any browser can import it
safari/bookmarks.json    the same data as JSON
safari/history.csv      one row per visit: date, title, url, loaded
safari/history.json     the same data as JSON
```

- The Favorites bar is the folder `Favorites`. The Bookmarks menu is the folder `Bookmarks Menu`. Other folders keep their names, in Safari's order.
- The Reading List is the last folder, `Reading List`.
- Deleted items are skipped. Bookmarks with no URL are skipped. Hidden folders are skipped. A special folder with nothing in it is skipped.
- Titles and URLs are HTML-escaped. A URL that does not start with `http`, `https`, `mailto` or `tel`, such as `javascript:`, is written as text after the title and not as a link.

JSON: `{"version": 1, "bookmarks": [...], "reading_list": [{title, url, read}]}`. A folder is `{title, children}` and a bookmark is `{title, url}`. `read` is `true` or `false`.

The summary line is `<n> bookmarks in <f> folders, <r> in the Reading List`. Folders count the Favorites and Bookmarks Menu folders and every folder in them. Reading List items are not in `<n>`. When the backup has `History.db`, the line ends with `, <v> history visits`. Open tabs and iCloud tabs are not exported. Saved passwords are in `passwords`.

History has one row per visit, oldest first. The date is local time. `loaded` is `yes` or `no`. A visit that is a redirect step stays in the list. A backup with no `History.db` writes no history files. A visit whose page row is missing is skipped. JSON: `{"version": 1, "visits": [{date, title, url, loaded}]}`, with `loaded` as `true` or `false`.

### health

Not in `--all`. Name it: `export OUT health`. A Health database with years of watch data holds millions of samples.

```
health/<type>.csv         start,end,value,unit,source     one file per type that has samples
health/<type>.json        the same samples as JSON
health/daily.csv          date,steps,distance_m,active_energy_kcal,flights,exercise_min,resting_heart_rate
health/daily.json         the same days as JSON
health/workouts.csv       start,end,duration_s,activity,distance_m,energy_kcal,source,indoor,route
health/workouts.json      the same workouts as JSON
health/routes/<start>-<activity>.gpx    the route of a workout, GPX 1.1
```

The types and their units:

| Type | Unit |
|---|---|
| `steps` | count |
| `distance` (walking and running) | m |
| `active_energy` | kcal |
| `resting_energy` | kcal |
| `flights_climbed` | count |
| `exercise_minutes` | min |
| `stand_hours` | `stood` or `idle` |
| `heart_rate` | count/min |
| `resting_heart_rate` | count/min |
| `walking_heart_rate_average` | count/min |
| `heart_rate_variability` (SDNN) | ms |
| `vo2_max` | mL/(kg*min) |
| `blood_oxygen` | % |
| `respiratory_rate` | count/min |
| `body_mass` | kg |
| `height` | m |
| `sleep` | `in_bed`, `asleep`, `awake`, `core`, `deep` or `REM` |
| `mindful_minutes` | `mindful` (the time is the session) |

- iOS stores each type as a number that is not public. ibt knows only the numbers in the table, which were checked on a real backup. A sample of another type is not written. The summary counts those types. Body fat, blood pressure, blood glucose and menstrual flow are not in the table yet: the backup that was checked had no samples of them.
- A category type writes the name of its value. A value that is not in the table is written as its number.
- Values are rounded to 6 decimals. Times are local, like the other CSV files.
- `source`: the app or device that wrote the sample. Empty when it is unknown.
- `daily.csv`: one row per local day that has one of these values. The sums take the source with the highest total that day. A phone and a watch both count steps, and Health does not add them up. A day that is split between two devices can be a little low. `resting_heart_rate` is the mean of the day. An empty cell means no samples.
- `workouts.csv`: `distance_m` is from the walking, running or cycling statistics of the workout, else from the total distance that iOS stored. `energy_kcal` is the active energy. `indoor` is `yes` for an indoor workout. `route` is relative to `health/`, empty when the workout has no route.
- A route file has one `<trkpt>` per location with `lat`, `lon`, `<ele>` (m) and `<time>` (UTC). Two workouts that start in the same second get `-<id>` added to the name of the second route. A point with no latitude or longitude is skipped. A route that is not linked to a workout is not exported.

JSON: `{"version": 1, "type": ..., "unit": ..., "samples": [{start, end, value, source}]}` per type. `value` is a number, or the value name for a category type. A category value that is not in the table is its number. `daily.json` is `{"version": 1, "days": [{date, steps, distance_m, active_energy_kcal, flights, exercise_min, resting_heart_rate}]}`. `workouts.json` is `{"version": 1, "workouts": [{start, end, duration_s, activity, distance_m, energy_kcal, source, indoor, route}]}`. A missing date, number or route is `null`.

Not exported: the points inside a sample (for example the heart rate a watch records every few seconds during a workout), ECGs, clinical records, medications, state of mind and audiograms.

The summary line is `<s> samples in <t> types, <w> workouts (<r> routes), <u> unknown types skipped`. An older Health database can have no workout tables. Then ibt writes no workout files, and the line is `<s> samples in <t> types, <u> unknown types skipped, workouts not in this backup`. When the route tables are missing, the workouts have no routes.

### passwords

Warning: this writes your saved passwords as plain text. Keep OUT in an encrypted disk image. Import the CSV file, then delete it. Before it writes, `export` prints to stderr: `passwords: writes your saved passwords as plain text. Keep OUT in an encrypted disk image.`

Not in `--all`. Name it: `export OUT passwords`. It needs the backup password, also from an extract folder: the keychain items are encrypted again with the class keys in the backup keybag. The extract folder has the keybag in its copy of `Manifest.plist`.

```
passwords/passwords.csv    Title,URL,Username,Password,Notes,OTPAuth
passwords/passwords.json   the same passwords as JSON
```

- The CSV file is the Apple Passwords import format. 1Password and Bitwarden also import it.
- One row per website password (`inet` item), sorted by title, then user name. `Title` is the host. `URL` is built from the protocol, host, port and path, for example `https://example.com` or `http://example.com:8080/login`. `Notes` is the item comment, often empty. `OTPAuth` is always empty.
- Items that are "this device only" (classes 9 to 12) are skipped and counted. Their class keys also need the device key, which is never in a backup.
- Not exported: app passwords and tokens (`genp`), Wi-Fi passwords, certificates, keys and verification codes.
- ibt exports the passwords that you saved in Safari or the Passwords app (access groups `com.apple.password-manager` and, on older iOS, `com.apple.cfnetwork`).
- iCloud Keychain passwords are not in a backup. If iCloud Keychain is on, this export can be empty. To export those passwords, use the Passwords app on a Mac: File > Export All Passwords.
- Other apps keep their own logins in website items too. ibt skips and counts them as `app logins`. To export them, add `--app-logins`. `Notes` then says `App: <access group>`, and JSON `app` is the access group. Some app logins are tokens, not passwords that you can type. `--app-logins` needs `passwords`.
- Apple's other groups, such as Health and system services, are not passwords. ibt always skips and counts them as `Apple system items`.
- Some website items hold a token, not a password: their secret is binary data, such as a binary plist. A password manager cannot import them, so ibt skips and counts them as `not text`.
- ibt reads keychain items of version 3, the version that current iOS writes to a backup. An item of another version, or one that does not decrypt, is counted as `could not be read`.

JSON: `{"version": 1, "passwords": [{title, url, username, password, notes, app}]}`. `app` is `""` for a saved password.

The summary line is `<n> passwords (<d> this-device-only skipped)`. App logins add `, <a> app logins skipped (--app-logins exports them)`, or `, <a> app logins` with `--app-logins`. Apple system items add `, <s> Apple system items skipped`. Skipped tokens add `, <k> not text skipped`. When some items could not be read, it ends with `, <f> could not be read`. It never shows a host, a user name or a password.

### photos

Not in `--all`. Name it: `export OUT photos`. It is often tens of GB. From an `extract` folder on the same APFS volume, the files are clones and use almost no extra space. Check the size with `--estimate` first.

```
photos/<year>/<date>-<name>     the original file, copied as it is (HEIC, JPG, MOV and so on)
photos/photos.csv               date,file,original_name,kind,latitude,longitude,albums,hidden,deleted
photos/photos.json              the same list as JSON
```

- `<year>` and `<date>` are `unknown-date` for a photo with a missing or invalid date: `photos/unknown-date/unknown-date-<name>`. ibt does not set the modified time of such a file.
- `<date>` is `YYYY-MM-DD_HHMMSS`. `<name>` is the file name from the camera or import (`original_name`), else the name in the backup. If two files get the same name, the second gets `-<id>` before the extension. Names that differ only in case count as the same. If that name is also taken, `-<id>` is added again until the name is free. A photo never replaces another.
- `date`: the time where the photo was taken, when iOS kept its time zone. Else the local time of the Mac (set `TZ` to change it). Each copied file gets this date as its modified time.
- `file`: relative to `photos/`. Empty when the file is not in the backup. iOS can keep an original only in iCloud.
- `kind`: `photo` or `video`.
- `latitude`, `longitude`: empty when the photo has no place.
- `albums`: the names of your own albums that hold it, separated by `; `. Smart albums and folders are not listed.
- `hidden`: `yes` for a photo in the Hidden album. Hidden photos are exported.
- `deleted`: `yes` for a photo in Recently Deleted. Only `--deleted` exports these.

JSON: `{"version": 1, "photos": [{date, file, original_name, kind, latitude, longitude, albums, hidden, deleted}]}`. `date` is RFC 3339 with the photo's own offset when the library has one, else the local offset of the Mac. A missing `date`, `file`, `latitude` or `longitude` is `null`. A missing `original_name` is `""`. `albums` is a list. `hidden` and `deleted` are `true` or `false`. Rows are in date order. Photos without a date come last.

Photos in Recently Deleted are skipped. To export them too, add `--deleted`:

```sh
ibt -b "$B" export /Volumes/vault/apps photos --deleted
```

They go to `photos/deleted/<year>/<date>-<name>`, apart from your library. iOS keeps a deleted photo for 30 days, so a backup holds only the photos deleted in the 30 days before it. `--deleted` needs `photos`. Edited versions, the video half of a Live Photo, shared albums, faces and memories are not exported. The estimate counts `CameraRollDomain/Media/DCIM` and `Photos.sqlite` only. Originals in other folders under `Media`, such as `PhotoData`, are copied too, so the real size can be larger. The estimate can also be too high. It counts all of `DCIM`, also files that are not exported, such as the video half of a Live Photo.

The summary line is `<n> photos, <v> videos (<x> missing, <y> failed), <t> deleted skipped`. With `--deleted`, it ends in `<t> deleted`, and `<n>` and `<v>` include them.

A file that is not in the backup is missing. A file that cannot be read or decrypted is failed: stderr gets `photos: asset <id>: <error kind>`, and the export goes on. Both leave `file` empty. If ibt cannot set the modified time of a copied file, stderr gets `photos: asset <id>: set time: <error kind>`. The file is still exported and is not counted as failed.

## Back up and restore

`ibt` talks to devices through the macOS USB service (usbmuxd), over USB or Wi-Fi. It uses the pairing that "Trust This Computer" made. It needs no Finder, no libimobiledevice and no access to `~/Library`, so it can write backups straight to an external drive.

```sh
ibt devices                                      # UDID, name, USB link speed
ibt devices --query                              # also iOS version, encryption, Find My, lock state, setup, Wi-Fi backups
ibt backup /Volumes/External/backups             # writes /Volumes/External/backups/<UDID>
ibt backup /Volumes/External/backups --wifi      # over Wi-Fi, also when the cable is in
ibt restore /Volumes/External/backups/<UDID>.clean
```

If several devices are connected, add `--udid`. The error message lists the UDIDs.

`backup` was tested on one iPhone with iOS 27.2.1: a full backup over USB and incremental backups over Wi-Fi. `restore`, the pairing and the encryption setup are not tested on a real device yet. Until they are, restore with Finder if you care about the device.

### The first backup

1. Connect the cable and unlock the device.
2. Run `ibt backup ROOT`. The backup goes into `ROOT/<UDID>`.
3. If the device does not trust this Mac, tap Trust. If you tap Don't Trust, `backup` stops and says what to do.
4. If backup encryption is off, type a new backup password twice.
5. When the device asks, enter its passcode.
6. At the end, type the backup password. `backup` then checks the new backup.
7. If `backup` offers to turn on Wi-Fi backups, answer `y` to use them.

iOS 16.1 and later ask for the passcode before each backup. Enter it within about a minute, or the backup stops with `Device locked`. The device then prepares the backup, which can take some minutes.

### Backup encryption

`backup` makes only encrypted backups. An unencrypted backup leaves out saved passwords, Wi-Fi networks, Health data, call history and website data, and `repack` cannot use it.

Keep the backup password. If you lose it, you cannot open these backups. Only "Reset All Settings" on the device clears it.

The device keeps the password and encrypts the files itself. `backup` asks for the password only to set it, or to check the backup at the end.

If encryption is off and there is no terminal, `backup` stops. The option `--allow-unencrypted` backs up without encryption and prints a warning. `--help` does not list it.

`Info.plist` is never encrypted. It holds the device name, iOS version, serial number, phone number and app list. Finder lists backups by this file.

### Back up over Wi-Fi

`backup` uses USB when the cable is in, and Wi-Fi when it is not. `--wifi` uses Wi-Fi also when the cable is in. The `link:` line shows which one it uses.

The device must have Wi-Fi backups on. This is the setting "Show this iPhone when on Wi-Fi" in Finder. If it is off, `backup` asks `Turn on Wi-Fi backups for <name>? [y/N]` after a backup over USB. Nothing changes without `y`. Without a terminal, `backup` prints a hint and changes nothing. `ibt devices --query` and `ibt doctor` show the state.

Before you start, unlock the device and connect it to the same network as this Mac. A locked device goes to sleep and leaves Wi-Fi after some seconds, and then `backup` finds no device. You can lock the device after the data starts to move.

A locked device protects some files, such as Health data. The pairing on this Mac contains a key that lets a backup read them (the escrow bag). `backup` reads it from macOS and keeps no copy. The key works only after the first unlock since the device started.

### Full and incremental backups

The first backup into a folder is full. After that, the device compares its files with the backup and sends only the files that changed. The device decides this, and it can choose a full backup again.

iOS sends a changed file as a whole. The databases of Photos and Health are large and change often, so an incremental backup can be several GB, also a few minutes after the last one. On the test iPhone, incremental backups of a 369 GB backup were about 5 GB and took about 15 minutes over Wi-Fi.

During the run, `backup` shows the percentage, the data so far and the time left. The estimate starts 30 seconds after the first data. Without a terminal, for example in a log, `backup` prints one line for each 10%.

The last lines show the result, for example `incremental backup, 4.9 GB received`, and the folder.

### If a backup stops

Before an incremental backup, `backup` clones the folder to `<UDID>.prev`. A run succeeds only when the device marks the backup as `finished` in `Status.plist`.

| What happens | What `backup` does |
|---|---|
| The run succeeds | It deletes `.prev`. |
| The run fails, you press Ctrl-C, or you cancel on the device | It puts `.prev` back. |
| A first backup fails | It deletes the incomplete folder. |
| The Mac crashes, or something kills `backup` | `.prev` stays. The next `backup` does not start until you check it. |

If `.prev` is still there, look for `finished` in its `Status.plist`. If you find it, delete the folder without `.prev` and rename `.prev` to `<UDID>`.

`backup` renames a folder to `<UDID>.delete-<number>` or `<UDID>.prev.delete-<number>` before it deletes it. If such a folder stays behind, you can delete it.

`backup` takes the same lock as a Finder sync. If a sync runs, `backup` waits 10 seconds and then stops. `backup` and `restore` keep the Mac awake, but they cannot do that when you close the lid.

### The check at the end

`backup` opens the new backup with your password and runs [`verify`](#verify-a-backup). This finds a wrong password or a missing file while the device still has its data.

`--no-verify` skips the check and its password prompt. You can run `ibt -b ROOT/<UDID> verify` later.

### Restore

> [!WARNING]
> `restore` erases the device.

Turn off Find My on the device first. The device refuses a restore while it is on.

Before the erase, `restore` checks these things:

- The backup is complete: `SnapshotState` in `Status.plist` is `finished`.
- The password is right and no file is missing. `restore` always runs `verify`.
- You typed the name of the device.

Then it does what Finder does:

1. It erases the device. If the device already waits in Setup after an erase, `restore` skips this step. `ibt devices --query` shows `locked` and `setup done`.
2. It waits until the device starts in Setup, and pairs with it again. The erase deletes the "Trust This Computer" pairing.
3. It sends the app list and the backup. The device removes files that are not in the backup, and it reboots at the end.

The erase is necessary because a device with a passcode cannot take a restore. iOS guards its most protected files (protection class 1, shown as `p1` by `ls -l`) with the passcode. The restore then stops with error 208 ("setting protection class (device locked?)"). An erased device has no passcode.

### Apps after a restore

A backup holds the data of your apps. iOS downloads the apps again from the App Store.

1. After the restore, sign in to Settings → [your name] → Media & Purchases. Until you do, iOS does not download your apps.
2. If apps are still missing, get them from App Store → Purchased → "Not on this iPhone". Each app gets its restored data when it installs.

`restore` sends the app list from `Info.plist` (`Applications`), which tells iOS what to install. This worked with idevicebackup2 on iOS 10. It is not known if iOS 27 still uses the list.

Finder backups (checked on macOS 27) and backups made by ibt before v0.5.0 have no app list. `restore` says so before the erase. To add the list, run `ibt backup` again while the device still has its apps.

## Verify a backup

```sh
ibt -b "$B" verify
```

`verify` checks that the backup is complete. A backup stores each file as `xx/<fileID>`. Folders and symlinks exist only as rows in `Manifest.db`. `verify` compares the two:

- `missing`: a file that the manifest lists, but that is not on disk. `verify` fails. Do not restore this backup.
- `extra`: a file on disk that the manifest does not list, for example a `.DS_Store` from Finder. `verify` warns. Remove them before a restore.

Then it runs the `check-repack` test. It reads no file contents, so it takes seconds.

## Audit a backup

`audit` lists the settings and files that change how a device behaves and survive a restore. It reads only. Each line names the `DOMAIN/PATH` (and the key path, after `:`) to pass to `repack --delete` or `--edit`.

```sh
ibt -b "$B" audit                                # findings
ibt -b "$B" audit --all                          # everything: every network service, app, domain and disabled service
```

`-b` can also name an extract folder. Then `audit` reads the decrypted files and needs no password. It runs the orphan check only if the folder has `Manifest.plist`. Extract folders from older `ibt` versions do not have it.

| Area | What it reports | warn when |
|---|---|---|
| `proxy` | Proxies and PAC files in network settings | a proxy is on |
| `vpn`, `netext` | VPN services, and VPN, DNS, content filter and relay configs from apps | a config can see or redirect traffic (DNS, filter, relay) |
| `managed` | Managed Preferences from profiles or Screen Time | proxy keys, or web filter settings on |
| `profile`, `supervised` | Installed configuration profiles, and the supervision flag | a profile not from iOS, or with device management, root certificate, proxy, VPN, DNS or filter payloads |
| `cert` | Certificates in the trust store | a certificate is a trusted root: its owner can read HTTPS traffic |
| `keychain` | Keychain item count by protection class. "This device only" items cannot be read from the backup, and a restore to another device drops them. `--all` shows each class. | never |
| `jailbreak` | Data of jailbreak tools, package managers, sideloaders and known tweaks | always |
| `launchd` | System services that are turned off | a service for iOS updates is off |
| `orphan` | Data of apps that the backup does not list as installed | (note only) |
| `cruft` | Network settings of older device models | (note only) |

A `warn` is not always bad. A work VPN or a profile from your employer is real. Check each one before you remove it.

Not covered yet: provisioning profiles of sideloaded apps (`MobileDeviceDomain/ProvisioningProfiles/mis.db`).

## Search file contents

`scan` decrypts each file in memory and searches it. It writes nothing to disk. The search ignores case and also finds UTF-16 text.

```sh
ibt -b "$B" scan mybloxx myxxdev                       # any pattern can match
ibt -b "$B" scan proxy --domain 'Managed*'             # domain exact or glob, as in ls
ibt -b "$B" scan proxy --max-size 1000000              # skip files over 1 MB (default 16 MiB)
```

A match in a plist prints `DOMAIN/PATH:KEY/PATH = value [fileID]`. You can paste the part before ` = ` into `repack --edit`, unless the key path contains `<data>` (a plist inside a data value). A match in any other file prints `(binary match)`.

## Other commands

```sh
ibt -b "$B" info                                 # device, iOS version, entry count, domain types
ibt -b "$B" check-repack                         # the repack test only (alias: roundtrip)
ibt -b "$B" du -d1                               # size of each domain, biggest first; see commands.md
```

`--tmp DIR` sets the temp folder for one command. It has the same effect as `IBT_TMPDIR`. Every command refuses a temp folder in a backup or in the `files/` of an extract folder.

## Debugging

`RUST_LOG=idevice::services=debug ibt ...` prints the device protocol messages. `ibt` always caps the top-level `idevice` log at `info`, because at `debug` it prints whole requests, and a restore request contains the backup password.

## Tests

`cargo test` runs the unit tests and `tests/e2e.rs`. The end-to-end tests build a small fake encrypted backup the way iOS does: keybag, encrypted Manifest.db and encrypted files.

The tests then run the `ibt` binary on it: `info`, `ls`, `verify`, `extract`, `audit` and `repack`. They check the output files, not only the exit codes. The fake backup has no real data. The generated backup is not checked in: it takes less than a second to build, and the code shows what is in it.

One test compares the fake backup with a real one. It checks names, sizes and types only: Manifest.plist keys, keybag tags, Manifest.db columns, MBFile keys and keychain item versions. It prints no values. It runs only when `IBT_REAL_BACKUP` is set:

```
IBT_REAL_BACKUP=~/path/to/<UDID> IBT_TMPDIR=/Volumes/ibt-vault/tmp cargo test generator_matches_real_backup -- --nocapture
```

It decrypts Manifest.db and the keychain file into `IBT_TMPDIR` and deletes them at the end. `note` lines show what the real backup has and the fake one does not. Those are not failures. Tests for backup and restore on a real device are not automated yet.

## Known gaps

- Symlinks appear only in `index.tsv`. crabapple does not expose their targets.
- `repack` cannot rebuild a backup from an edited extract folder. It works from the original backup and a list of changes.
- Only one detection rule exists so far.
