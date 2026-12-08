# Export: reminders, Safari history, health, passwords

## Intent

The user wants four more exports, in this order. All use the shared `Exporter` shape, write JSON beside their files (the JSON spec rules hold), print counts only, and give byte-identical output from a backup and from its extract.

| Type | `--all` | Why |
|---|---|---|
| `reminders` | yes | Small, and like `calendar`. |
| Safari history | yes, inside `safari` | The user expected it in `safari` already. |
| `health` | no (opt-in) | Large, and medical data. |
| `passwords` | no (opt-in) | The most sensitive output ibt can write. |

Non-goals: device tests and `pack` (they wait for a spare device), Signal, Telegram.

Anti-goals: a password or a health value in any log or summary; a passwords file written without a warning; a new type in `--all` that is opt-in here.

Real data (one iOS 27.2.1 iPhone backup, counts only) is given per type below.

## 1. reminders

Source: `AppDomainGroup-group.com.apple.reminders/Container_v1/Stores/Data-<UUID>.sqlite`. One store per account; read every store (real: 3 stores, one with data). The store names are random, so `db()` cannot be one file name.

- Change: `Exporter::db()` is a name prefix. `estimate` and the "not in this backup" check accept any file entry that starts with it. Existing types pass a full name, which is its own prefix, so they do not change. `reminders` passes `AppDomainGroup-group.com.apple.reminders/Container_v1/Stores/Data-` and `reads()` the same prefix. `Source` gives the matching names (add a helper if none exists).
- Entities: look up entity numbers in `Z_PRIMARYKEY` (`Z_NAME`), never hard-code them. Lists are `ZREMCDBASELIST` rows whose entity is `REMCDList` (not smart lists, not groups), with `ZMARKEDFORDELETION = 0`. Reminders are `ZREMCDREMINDER` with `ZMARKEDFORDELETION = 0`, joined by `ZLIST`.
- Columns: `ZTITLE`, `ZNOTES`, `ZDUEDATE`, `ZALLDAY`, `ZSTARTDATE`, `ZCOMPLETED`, `ZCOMPLETIONDATE`, `ZCREATIONDATE`, `ZPRIORITY` (0 none, 1 high, 5 medium, 9 low), `ZFLAGGED`, `ZPARENTREMINDER`, `ZTIMEZONE`.
- Real: 124 reminders (116 completed) in 4 lists; 5 with a due date (2 all-day); 0 notes, 0 subtasks, 0 recurrence rules; 3 alarms; 1,859 deleted-reminder change records (not reminders).
- Output: per list, `reminders/<list>.ics` (iCalendar `VTODO`: `SUMMARY`, `DESCRIPTION`, `DUE` as a date for all-day, `DTSTART`, `STATUS:COMPLETED` and `COMPLETED`, `CREATED`, `PRIORITY`, `RELATED-TO` for a subtask) and `reminders/<list>.json` `{"version":1,"list":..., "reminders":[{title, notes, due, all_day, start, completed, completed_date, created, priority, flagged, parent}]}`. Reuse the calendar exporter's iCalendar helpers (escaping, folding, `safe_name`, `-<id>` on a name clash).
- Not exported (say so in the docs): alarms, recurrence, attachments, tags, sections, shared-list members.
- Summary: `<n> reminders in <l> lists (<c> completed)`.

## 2. Safari history (inside `safari`)

Source: `HomeDomain/Library/Safari/History.db`. `history_visits` (`visit_time`, Cocoa seconds; `title`; `load_successful`; `redirect_source`; `origin`) joins `history_items` (`url`, `visit_count`). Real: 582 visits of 234 pages over about 2 weeks, all `origin = 0` (this device).

- Output: `safari/history.csv` `date,title,url,loaded` (one row per visit, date order, then id) and `safari/history.json` `{"version":1,"visits":[{date, title, url, loaded}]}`. `loaded` is `yes`/`no` and `true`/`false`. A visit that is a redirect step (it has `redirect_destination`) is kept; the docs say so.
- `reads()` adds `History.db`. `db()` stays `Bookmarks.db`. If only `History.db` exists, the type is still "not in this backup" (ponytail; note it).
- Summary: the existing line plus `, <v> history visits`. The index shows the visit count.

## 3. health (opt-in)

Source: `HealthDomain/Health/healthdb_secure.sqlite` (real: 874 MB, about 2.7 million samples since 2014, 552 workouts, 225 workout routes with 427k points; 5.7 million heart-rate series points). `healthdb.sqlite` holds sources and devices only.

- `Data::Health`, `in_all()` false, like photos. The `--all` estimate shows its size on the `not in --all` line.
- Tables: `samples` (`data_id`, `data_type`, `start_date`, `end_date`, Cocoa seconds) joins `quantity_samples` (`quantity`, in HealthKit's canonical unit) or `category_samples` (`value`). `objects` and `data_provenances` give the source (app or device name).
- Types: a table in the code maps HealthKit's internal `data_type` number to a file name, a unit and a kind (quantity or category). The numbers are not public API. The implementer fills the table from a public reference (for example iLEAPP's health parsers) and checks each one against the real backup by row count and value range only. A type the table does not name is skipped and counted. Include, when they have rows: step count, walking and running distance, active energy, resting energy, flights climbed, exercise minutes, stand hours, heart rate, resting heart rate, walking heart rate average, heart rate variability, VO2 max, blood oxygen, respiratory rate, body mass, height, body fat, blood pressure (systolic and diastolic), blood glucose, sleep (category: in bed, asleep, awake, core, deep, REM), mindful minutes, menstrual flow.
- Output, `health/`:
  - `<type>.csv` `start,end,value,unit,source` and `<type>.json` `{"version":1,"type":...,"unit":...,"samples":[{start, end, value, source}]}`, one pair per type with rows. Category types write the value as its name (`deep`, `REM`).
  - `daily.csv` and `daily.json`: one row per local day: steps, distance, active energy, flights, exercise minutes (sums) and resting heart rate (mean). These open well in a spreadsheet.
  - `workouts.csv` and `workouts.json`: start, end, duration, activity (name from `workout_activities.activity_type`), distance, energy, source, indoor, route file.
  - `routes/<start>-<activity>.gpx`: GPX 1.1 track from `location_series_data` (time, lat, lon, ele). Find the workout to route link in the database (for example `associations`) and check it on real data.
- Not exported (docs): series points inside a sample (heart rate during a workout at high rate), ECGs, clinical records, medications, state of mind, audiograms. A ponytail note names series points as the upgrade path.
- Summary: `<s> samples in <t> types, <w> workouts (<r> routes), <u> unknown types skipped`.

## 4. passwords (opt-in)

Source: `KeychainDomain/keychain-backup.plist`. Real: `inet` 47 items (classes 6 and 7), `genp` 4,880, `cert` 49, `keys` 419.

- `Data::Passwords`, `in_all()` false. The `--all` estimate line for it says `not in --all`. No size shown is needed, but the same line format is fine.
- Before it writes, `export` prints to stderr: `passwords: writes your saved passwords as plain text. Keep OUT in an encrypted disk image.` The docs say the same at the top of the section.
- Items: `inet` (website passwords). Decrypt with the backup keybag class keys: `v_Data` is version (u32 LE), class (u32 LE), wrapped key length (u32 LE), the AES-KW wrapped key, then AES-256-GCM ciphertext with its tag. The plaintext is a DER dictionary (older versions) or a protobuf with separate metadata and secret parts (newer versions); support what the real backup has, found by version number counts. Use crabapple's unwrapped class keys if it exposes them; else unwrap them the way crabapple does. New crates: `aes-gcm` (same RustCrypto family as `aes-kw`) if needed; a small DER reader in the module before a new crate.
- Classes 9 to 11 are this-device-only. Try them; if the backup keybag cannot unwrap them (the expected case), skip and count them.
- `genp` (app tokens and other app secrets) is not exported. Docs say so.
- Output: `passwords/passwords.csv` with the header `Title,URL,Username,Password,Notes,OTPAuth` (the Apple Passwords import format; 1Password and Bitwarden read it too) and `passwords/passwords.json` `{"version":1,"passwords":[{title, url, username, password, notes}]}`. Title is the host. URL is `https://<srvr><path>` built from the protocol, server, port and path attributes.
- Never print a host, user name or password. The e2e test uses fake values and checks the summary and stderr do not hold them.
- Test fixture: build a fake keychain with the same crypto as the fake backup's keybag (tests/e2e.rs already builds class keys).
- Summary: `<n> passwords (<d> this-device-only skipped)`.

## 5. Docs

`docs/reference.md` (export list, Output table, uses table, one `###` section per type), `README.md` export line, `docs/export.md` type list. The README also gets one line: extract copies the raw files out of the backup; export turns app data into formats that other apps open. AGENTS.md: remove the finished roadmap items.

## Order

One plan, five tasks in the order above. Each task commits on branch `export-3`. A PR at the end; the user merges.
