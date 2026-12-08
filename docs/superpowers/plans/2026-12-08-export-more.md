# Export more types Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `reminders`, Safari history inside `safari`, opt-in `health` and opt-in `passwords`.

**Architecture:** One module per type in `src/export/`, implementing `Exporter`, records feeding both the file and its JSON. Run options (`--deleted`, class keys for passwords) travel in one `Options` struct into `export::run`. Class keys come from a new `src/keybag.rs`.

**Tech Stack:** Rust 2024, rusqlite, serde/serde_json, aes-kw (have), aes-gcm (new, Task 4 only if needed), crabapple 0.4.8 (`derive_key_from_password` is public; class keys are not).

**Spec:** `docs/superpowers/specs/2026-12-08-export-more-design.md` (sources, columns, real-data counts, file names, CSV headers, JSON shapes, summary lines: verbatim there).

## Global Constraints

- Load the `ponytail` skill before writing code. Strict TDD: red must be real.
- Existing output bytes of other types do not change, except where a task says so.
- A backup and its extract give byte-identical output (`export_both` in tests/e2e.rs; tests run with TZ=UTC).
- JSON: `write_json` (`"version": 1` first), `rfc3339` times, relative paths, `null` for a missing date or file, `""` for missing text.
- File writes: `export::write` / `Copies::copy` (mode 0600, never over an existing file).
- No real backup data in the repo, tests or logs. Summaries print counts only. Never print a password, user name, host, URL, title or health value.
- Real-data checks are allowed on `/Volumes/ibt-vault/iphone-2026-12-03` (an extract: files under `files/<domain>/<path>`, plus `Manifest.db`, `index.tsv`) with `sqlite3 -readonly "file:<db>?immutable=1"`, counts, schemas and value ranges only. Never print rows. Never write there. Do not run the exporter on it.
- `cargo fmt` clean, `cargo test` green, no warnings, at the end of each task.
- Docs: `docs/reference.md` (export list, Output table, uses table, one `###` section per type), `README.md` export lines, `docs/export.md` type list. Short plain STE-style sentences, no dashes.
- Commit at the end of each task on branch `export-3`, ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Never push. Never `git add -A`.

## Review Focus

- A health type number mapped to the wrong name (steps written as heart rate). Each mapping is checked on real data by count and value range, and the report lists the check per type.
- Passwords: plaintext in any log, summary, panic message or temp file outside OUT; a this-device-only item that fails to decrypt must be counted, not fail the run.
- `passwords` and `health` must not run with `--all`, and the no-DATA error must still list them.
- Reminders: a deleted list or reminder (`ZMARKEDFORDELETION = 1`) or a smart list must not appear.
- iCalendar and GPX output must be escaped (`escape_text` / XML escaping) for titles with `,;\` newlines and `<&>`.

---

### Task 1: reminders, and `db()` as a prefix

**Files:** create `src/export/reminders.rs`; modify `src/export/mod.rs` (`Data::Reminders` after `Calendar` in run order is fine, CLI value `reminders`; `estimate` and the presence check treat `db()` as a prefix), `tests/e2e.rs`, docs.

**Interfaces:**
- `pub struct Reminders;` `db()` and `reads()` `AppDomainGroup-group.com.apple.reminders/Container_v1/Stores/Data-`.
- The exporter finds every store with a name that starts with the prefix and ends in `.sqlite` (from `src.entries()`), opens each with `src.sqlite(name)`, and merges lists. Two lists with the same safe name get `-<n>` (follow `calendar.rs`).
- iCalendar: reuse `escape_text` and `fold` from `mod.rs` and the calendar exporter's date formats.

- [ ] **Step 1: Fixture and test** `export_reminders`: a fake store with `Z_PRIMARYKEY` (`Z_ENT`, `Z_NAME`) naming `REMCDList`, `REMCDSmartList`, `REMCDReminder`; `ZREMCDBASELIST` rows: one list "Groceries", one list "Work", one deleted list, one smart list; `ZREMCDREMINDER` rows: an open reminder with an all-day due date, a completed one with a completion date and priority 1, a subtask of it, a deleted reminder, a reminder in the deleted list, a title with `,;\` and a newline. Add a second, empty store. `export_both(&t, &["reminders"])`; assert two `.ics` files and two `.json` files, the VTODO fields per the spec, `DUE;VALUE=DATE:` for the all-day one, `RELATED-TO` on the subtask, escaped title, no deleted item, the JSON per the spec, and the summary `reminders: 4 reminders in 2 lists (1 completed)`. Update tests that list every type or the `--all` summary. Run: FAIL.
- [ ] **Step 2: Implement.** PASS. `cargo test` green.
- [ ] **Step 3: Docs, commit** `export: reminders`.

### Task 2: Safari history

**Files:** modify `src/export/safari.rs`, `tests/e2e.rs` (safari fixture), `src/export/index.rs` if the index shows the visit count, docs.

- [ ] **Step 1: Fixture and test:** add a fake `HomeDomain/Library/Safari/History.db` (`history_items`, `history_visits` with the spec's columns) with three visits of two pages, one with `load_successful = 0`, one with a title that has `,` and `"`; extend `export_safari`: `safari/history.csv` header `date,title,url,loaded` and rows in date order, `history.json` per the spec, summary ends with `, 3 history visits`. A backup with `Bookmarks.db` and no `History.db` writes no history files and the summary has no visits part. Run: FAIL.
- [ ] **Step 2: Implement** (add `History.db` to `reads()`). PASS. `cargo test` green.
- [ ] **Step 3: Docs, commit** `export: safari history`.

### Task 3: health (opt-in)

**Files:** create `src/export/health.rs`; modify `src/export/mod.rs` (`Data::Health`, `in_all()` false, after `Photos` is fine but before it also fine; keep `Photos` handling), `src/main.rs` help text, `tests/e2e.rs`, docs.

**Interfaces:**
- `pub struct Health;` `db()` `HealthDomain/Health/healthdb_secure.sqlite`, `reads()` that file and `HealthDomain/Health/healthdb.sqlite`.
- A const table `TYPES: &[(i64, &str, &str, Kind)]` = (data_type, file name, unit, quantity or category with value names). Fill it from a public reference and check each entry on the real extract by count and min/max (or the set of category values). Write the checks into the report as a table: id, name, count, min, max, verdict. Only include entries that pass.
- Real schema notes: `samples(data_id, data_type, start_date, end_date)`, `quantity_samples(data_id, quantity, original_quantity, original_unit)`, `category_samples(data_id, value)`, `objects(data_id, provenance, ...)`, `data_provenances(ROWID, source_id, device_id, tz_name, ...)`, `healthdb.sqlite` `sources` for names, `workouts(data_id, total_distance, ...)`, `workout_activities(owner_id, activity_type, start_date, end_date, duration, ...)`, `location_series_data(series_identifier, timestamp, longitude, latitude, altitude, ...)`, `associations(destination_object_id, source_object_id, ...)`, `workout_statistics`. Confirm each join on the real extract (counts only) before relying on it.

- [ ] **Step 1: Fixture and test** `export_health`: a fake `healthdb_secure.sqlite` and `healthdb.sqlite` with the tables above (only the columns used): steps on two days, heart rate, body mass, sleep stages (category), one unknown type number, one running workout with energy and distance statistics and a route of three points, one indoor workout with no route, two sources. `export_both(&t, &["health"])`; assert the per-type CSV and JSON, `daily.csv` sums, `workouts.csv`, the GPX (header, three `<trkpt>` with `lat`, `lon`, `<ele>`, `<time>`), the unknown type is counted not written, and the summary per the spec. A second test: `--all` writes no `health` folder and the estimate has `  health     not in --all (`. Run: FAIL.
- [ ] **Step 2: Implement.** Stream rows (never load all samples into memory at once: real data has 2.7 million). PASS. `cargo test` green.
- [ ] **Step 3: Docs** (opt-in, what is and is not exported, units), **commit** `export: health, opt-in`.

### Task 4: passwords (opt-in)

**Files:** create `src/keybag.rs`, `src/export/passwords.rs`; modify `src/export/mod.rs` (`Data::Passwords`, `in_all()` false; `Options`), `src/main.rs` (ask for the password and build class keys when `passwords` is selected, also from an extract folder, which has `Manifest.plist`), `Cargo.toml` (`aes-gcm` only if needed), `tests/e2e.rs`, docs.

**Interfaces:**
- `src/keybag.rs`: `pub type ClassKeys = HashMap<u32, Vec<u8>>;` `pub fn class_keys(manifest_plist: &[u8], password: &str) -> Result<ClassKeys>`: parse `BackupKeyBag` TLV, derive the key with `crabapple::...::derive_key_from_password` (DPSL/DPIC then SALT/ITER), AES-KW unwrap each `WPKY` whose `WRAP` is 2 (password only). Skip `WRAP` 3 (needs the device key). A wrong password is an error.
- `export::run(src, data, all, out, estimate_only, opts: &Options)` with `pub struct Options<'a> { pub deleted: bool, pub keys: Option<&'a ClassKeys> }`. Replace the `deleted` bool parameter; update callers.
- `pub struct Passwords<'a> { keys: Option<&'a ClassKeys> }`; `exporter()` returns one with `None`, `run` builds one with the keys. With `None`, export fails with `needs the backup password`.
- Item decrypt per the spec (version, class, wrapped key length, AES-KW wrapped key, AES-256-GCM). Check the real `v_Data` version numbers on the extract (counts per version only) and support those. Decide the plaintext format from public sources and test it with the fixture.

- [ ] **Step 1: Unit test** for `class_keys` with the e2e fixture's keybag shape (classes 1..=4 and 6..=8 with WRAP 2, 9..=11 with WRAP 3): returns 1..=4 and 6..=8. Run: FAIL.
- [ ] **Step 2: Implement** `keybag.rs`. PASS.
- [ ] **Step 3: Fixture and e2e test** `export_passwords`: extend the fixture keybag with classes 6..=11 (check no other test breaks) and add a fake `KeychainDomain/keychain-backup.plist` with three `inet` items (class 6, 7 and 10, fake hosts, users, passwords, one with a `,` in the password) and one `genp` item. `export_both(&t, &["passwords"])`; assert the CSV header `Title,URL,Username,Password,Notes,OTPAuth`, two rows, the JSON, stderr has the warning line, stdout and stderr hold no fake host, user or password, and the summary `passwords: 2 passwords (1 this-device-only skipped)`. `--all` writes no `passwords` folder. Run: FAIL.
- [ ] **Step 4: Implement.** PASS. `cargo test` green.
- [ ] **Step 5: Docs** (warning first, format, what is skipped), **commit** `export: passwords, opt-in`.

### Task 5: Docs and roadmap

- [ ] README: one line under the feature list or Usage: `extract` copies the raw files out of the backup; `export` turns app data into formats that other apps open. Check `docs/export.md` and `docs/reference.md` list every type and the opt-in types. AGENTS.md: remove the finished roadmap line; update the `src/export/` Map entry for `Options` and `src/keybag.rs`.
- [ ] `cargo test` green. Commit `docs: export and extract terms; roadmap done`.
