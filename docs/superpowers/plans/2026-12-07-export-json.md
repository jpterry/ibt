# Export JSON Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every export also writes JSON beside its existing files, from the same records, with the same facts.

**Architecture:** Each exporter collects a list of `#[derive(Serialize)]` records. The existing writer (CSV, vCard, iCalendar, HTML) renders from the records. A shared helper in `src/export/mod.rs` writes the JSON with `"version": 1` first.

**Tech Stack:** Rust 2024, `serde` (derive), `serde_json` (new), existing exporters in `src/export/`.

**Spec:** `docs/superpowers/specs/2026-12-07-export-json-design.md` (file names, schemas and rules are there, verbatim; every task follows it).

## Global Constraints

- Load the `ponytail` skill before writing code. Strict TDD: write the test, run it, see it fail for the right reason (red must be real), then implement.
- The existing output bytes (CSV, vCard, `.ics`, HTML) and the summary lines do not change. All existing tests stay green.
- A backup and its extract give byte-identical JSON. `export_both` in `tests/e2e.rs` compares whole trees, so each task's e2e test uses `export_both` where it can.
- Every JSON file: one top-level object, first key `"version": 1`, `snake_case` keys, `serde_json::to_string_pretty` (2-space indent) plus a final `\n`, written with `export::write` (mode 0600, never over an existing file).
- Times: `DateTime::with_timezone(&Local).to_rfc3339_opts(SecondsFormat::Secs, false)`. The e2e tests run with `TZ=UTC`, so they see `+00:00`. All-day dates: `YYYY-MM-DD`. Missing date: `null`. Missing text: `""`.
- Paths in JSON are relative to the JSON file.
- No real backup data. Never write to a source backup. Summaries print counts only.
- `cargo fmt` clean, `cargo test` green, no warnings, at the end of each task.
- Docs: each task adds its JSON file and fields to its section of `docs/reference.md`, in short plain STE-style sentences, no dashes.
- Commit at the end of each task, message ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Never push.

## Review Focus

- Text with quotes, backslashes, line breaks or emoji must round-trip through the JSON unchanged (serde handles it; tests use such text where the fixture has it).
- An attachment that was not copied must show `missing: true` and must not point at a file that does not exist.
- Records first must not change the order of rows in the existing files.
- A type with nothing to write leaves no folder, as today. JSON must not create the folder on its own.
- `calendar/Orphaned.json` beside `Orphaned.ics`, never `Orphaned-<id>.json`.

---

### Task 1: Shared JSON helper, and calls

**Files:**
- Modify: `Cargo.toml` (add `serde = { version = "1", features = ["derive"] }`, `serde_json = "1"`)
- Modify: `src/export/mod.rs` (helpers), `src/export/calls.rs`
- Test: `tests/e2e.rs`; unit test in `src/export/mod.rs`
- Docs: `docs/reference.md` (a short "JSON" part in "Export app data" with the shared rules; the calls JSON), `README.md` (one line: every export also writes JSON), the uses table in `docs/reference.md` (a row: "Read the data from a script → any type → the `.json` files")

**Interfaces:**
- Produces in `src/export/mod.rs`:
  ```rust
  /// Writes `{"version": 1, ...body}` pretty-printed with a final newline.
  pub fn write_json(path: &Path, body: &impl Serialize) -> Result<()>
  /// RFC 3339 in local time with offset, to the second. None stays None (JSON null).
  pub fn rfc3339(d: Option<DateTime<Utc>>) -> Option<String>
  ```
  `write_json` uses a wrapper `struct Versioned<'a, T> { version: u32, #[serde(flatten)] body: &'a T }`.
- calls record: `{ date: Option<String>, direction: &'static str, answered: bool, duration_s: i64, #[serde(rename = "type")] kind: String, number: String, name: String }` inside `{ calls: [...] }`.

- [ ] **Step 1: Unit test** in `src/export/mod.rs`:

```rust
#[test]
fn json_has_version_first() {
    #[derive(serde::Serialize)]
    struct B { calls: Vec<u8> }
    let dir = std::env::temp_dir().join(format!("ibt-json-{}", std::process::id()));
    let p = dir.join("x.json");
    write_json(&p, &B { calls: vec![1] }).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "{\n  \"version\": 1,\n  \"calls\": [\n    1\n  ]\n}\n");
    std::fs::remove_dir_all(dir).unwrap();
}
```

- [ ] **Step 2: Run** `cargo test json_has_version_first`. Expected: compile error, `write_json` not found.
- [ ] **Step 3: Implement** `write_json` and `rfc3339`. Run: PASS.
- [ ] **Step 4: e2e test** `export_calls_json`: use `export_both(&t, &["calls"])`, read `calls/calls.csv` and `calls/calls.json` (parse with `serde_json::Value`). Assert `version == 1`; the number of JSON calls equals the CSV rows; for each row, `direction`, `duration_s`, `type`, `number`, `name` equal the CSV fields, `answered` is `true` exactly when the CSV says `yes`, and `date` is `null` exactly when the CSV date is empty, else `date.replace('T', " ")` minus its `+00:00` suffix equals the CSV date.
- [ ] **Step 5: Run** `cargo test --test e2e export_calls_json`. Expected: FAIL, `calls.json` does not exist.
- [ ] **Step 6: Implement.** Build the records first, sort as today, render the CSV from them, then `write_json(out.join("calls.json"), ...)`. Run: PASS. Then `cargo test`: all green.
- [ ] **Step 7: Docs**, then **commit** `export: JSON helper, and calls.json`.

### Task 2: voicemail

**Files:** `src/export/voicemail.rs`, `tests/e2e.rs`, `docs/reference.md`.

**Interfaces:** Consumes `write_json`, `rfc3339`. Record: `{ date: Option<String>, number, name, duration_s: i64, trashed: bool, file: Option<String> }` in `{ voicemails: [...] }`.

- [ ] **Step 1: e2e test** `export_voicemail_json`, same shape as Task 1's test against `voicemail.csv`: counts match; `trashed` is `true` exactly when the CSV says `yes`; `file` is `null` exactly when the CSV `file` is empty, else equal, and that file exists beside the JSON.
- [ ] **Step 2: Run**, expect FAIL (`voicemail.json` missing).
- [ ] **Step 3: Implement** records first, CSV from records, then JSON. Run: PASS; `cargo test` green.
- [ ] **Step 4: Docs, commit** `export: voicemail.json`.

### Task 3: contacts

**Files:** `src/export/contacts.rs`, `tests/e2e.rs`, `docs/reference.md`.

**Interfaces:** Record per the spec's `contacts.json` schema. `label` is the label as the vCard `TYPE` gets it before `param()` (the plain label), or `""`. `birthday` is `YYYY-MM-DD` or `null`. `photo_jpeg_base64` is `STANDARD.encode(img)` or `null`.

- [ ] **Step 1: e2e test** `export_contacts_json` with `export_both(&t, &["contacts"])`: the number of contacts equals the number of `BEGIN:VCARD` lines; for the first fixture contact that has them, `display_name` equals its `FN:` value (unescaped), its phone and email values appear in the vCard, and `photo_jpeg_base64` is non-null exactly when its card has a `PHOTO` line.
- [ ] **Step 2: Run**, expect FAIL.
- [ ] **Step 3: Implement** records first (one per person, with its phones, emails, urls, addresses and photo), vCard from records, then JSON. Run: PASS; `cargo test` green (the existing vCard tests prove the bytes did not change).
- [ ] **Step 4: Docs, commit** `export: contacts.json`.

### Task 4: calendar

**Files:** `src/export/calendar.rs`, `tests/e2e.rs`, `docs/reference.md`.

**Interfaces:** Record per the spec's calendar schema. Timed events: `start`/`end`/`recurrence_id` from `rfc3339`. All-day: `YYYY-MM-DD`; `end` is the last day as iOS stores it (not the iCalendar day after); say so in the docs. `recurrence.until` follows the same type rule. JSON file name: the `.ics` name with `.json` (`<title>-<id>.json`, `Orphaned.json`).

- [ ] **Step 1: e2e test** `export_calendar_json` with `export_both(&t, &["calendar"])`: one `.json` beside each `.ics` with the same stem; per file, event count equals `BEGIN:VEVENT` count; each JSON `uid` appears as a `UID:` line in its `.ics`; an all-day event has a 10-character `start`. Extend the existing all-day moved-occurrence test (`export_calendar_all_day_moved_occurrence`) to assert its JSON `recurrence_id` is a `YYYY-MM-DD` date.
- [ ] **Step 2: Run**, expect FAIL.
- [ ] **Step 3: Implement** records first per calendar, `.ics` from records, then JSON. Run: PASS; `cargo test` green.
- [ ] **Step 4: Docs, commit** `export: calendar JSON`.

### Task 5: messages

**Files:** `src/export/messages.rs`, `tests/e2e.rs`, `docs/reference.md`.

**Interfaces:** Records per the spec's `messages/index.json` and `conversation.json` schemas. Today's per-message `context!` and the `reactions` map (`Vec<String>` of `"<emoji> <sender>"`) become typed records; the templates read the records (minijinja takes any `Serialize`), so the HTML bytes stay the same. `date` in JSON is `rfc3339`; the HTML keeps its display date (keep a separate display field, marked `#[serde(skip)]`, or format in the template's data). Attachment `path` is `attachments/<file>` (unencoded; the HTML keeps `href()`), and `missing: true` when not copied.

- [ ] **Step 1: e2e test** `export_messages_json` with `export_both(&t, &["messages"])`: `index.json` has one entry per conversation folder, each `path` exists, and `messages` equals that file's message count; for each conversation, the message count equals the number of messages in its `index.html` (count the element the template uses per message); every attachment with `missing: false` has a file at its `path`; a reaction has non-empty `emoji` and `sender`.
- [ ] **Step 2: Run**, expect FAIL.
- [ ] **Step 3: Implement.** Run: PASS; `cargo test` green (existing messages tests prove the HTML did not change).
- [ ] **Step 4: Docs, commit** `export: messages JSON`.

### Task 6: notes

**Files:** `src/export/notes.rs`, `tests/e2e.rs`, `docs/reference.md`.

**Interfaces:** Records per the spec's `notes/index.json` and `note.json` schemas. `Attacher::draw` also records `{ path: Option<String>, type: uti, missing: bool }` per attachment, in note order. `path` is `attachments/<file>` only when a file was copied. `text` is the decoded note text with U+FFFC removed. `html` is the same body string the page gets.

- [ ] **Step 1: e2e test** `export_notes_json` with `export_both(&t, &["notes"])`: `index.json` lists every note folder, and each `path` exists; for one fixture note with attachments, `attachments` has one entry per attachment run in order, each non-null `path` exists, and the drawing-not-in-backup case (reuse the fixture from `export_notes_drawing_not_in_backup`) gives `missing: true` and `path: null`; `html` is a substring of that note's `index.html`; `text` contains no U+FFFC.
- [ ] **Step 2: Run**, expect FAIL.
- [ ] **Step 3: Implement.** Run: PASS; `cargo test` green.
- [ ] **Step 4: Docs, commit** `export: notes JSON`.
