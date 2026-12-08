# Export WhatsApp Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A `whatsapp` export type with WhatsApp-style pages and the same JSON as `messages`.

**Architecture:** Move the chat records and the page/JSON writer from `messages.rs` to a new `src/export/chat.rs`. `messages` and a new `whatsapp.rs` fill the records and call the writer with their own templates.

**Tech Stack:** Rust 2024, rusqlite, minijinja (with `serde`), serde/serde_json.

**Spec:** `docs/superpowers/specs/2026-12-07-export-whatsapp-design.md` (tables, columns, name rules, message rules, colors: all verbatim there).

## Global Constraints

- Load the `ponytail` skill before writing code. Strict TDD: red must be real.
- `messages` HTML bytes do not change. Its JSON gains only `"system": false` on each message.
- A backup and its extract give byte-identical output (`export_both`).
- JSON rules from the JSON spec hold (`write_json`, `rfc3339`, `null` path when not copied, `missing`).
- No WhatsApp logo or artwork. CSS only.
- No real backup data in the repo. Summaries print counts only.
- `cargo fmt` clean, `cargo test` green, no warnings, at the end of each task.
- Docs in short plain STE-style sentences, no dashes.
- Commit at the end of each task, message ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Never push.

## Review Focus

- A text message with a media item row but no file must not show a missing attachment.
- A group sender with only a push name shows that name, not a number.
- A chat with no messages writes no folder.
- A `ZMEDIALOCALPATH` with a leading `/` or with `..` must not escape the WhatsApp domain (resolve it only as a DOMAIN/PATH name in `Source`, never as a disk path).
- Text with HTML characters is escaped in the WhatsApp pages, as in `messages`.

---

### Task 1: Shared chat writer

Pure refactor plus one field.

**Files:**
- Create: `src/export/chat.rs`
- Modify: `src/export/mod.rs` (`mod chat;`), `src/export/messages.rs`
- Test: `tests/e2e.rs` (existing messages tests)

**Interfaces:**
- Produces in `src/export/chat.rs`: `pub(super) struct Conversation { folder, title, participants, last: i64, messages: Vec<Msg> }`, `pub(super) struct Msg { date, from_me, sender, text, unsent, system: bool, reactions, attachments }`, `Reaction`, `File` as today, and
  ```rust
  /// Writes each conversation's page and conversation.json, then index.html and index.json.
  pub(super) fn write_chats(out: &Path, convs: Vec<Conversation>, pages: (&str, &str)) -> Result<()>
  ```
  `pages` is (conversation template source, index template source). Index order as today: newest `last` first, then folder.
- `messages.rs` keeps reading sms.db and calls `write_chats(out, convs, (include_str!("templates/conversation.html"), include_str!("templates/index.html")))`.

- [ ] **Step 1: Test.** Add to `export_messages_json` (tests/e2e.rs): every message object has `"system": false`. Run `cargo test --test e2e export_messages_json`: FAIL (no `system` key).
- [ ] **Step 2: Implement** `chat.rs`, move the code, add `system`. Run messages tests: PASS. Check the messages HTML bytes are unchanged with `diff -r` of fixture output from before and after (as Task 5 of the JSON plan did).
- [ ] **Step 3:** `cargo test` green. Commit `export: shared chat writer for messages and later chat apps`.

### Task 2: whatsapp

**Files:**
- Create: `src/export/whatsapp.rs`, `src/export/templates/whatsapp-conversation.html`, `src/export/templates/whatsapp-index.html`
- Modify: `src/export/mod.rs` (`Data::Whatsapp` with CLI value `whatsapp`, last in the enum; `Data::exporter`), `tests/e2e.rs`, `docs/reference.md`, `README.md`, `docs/export.md` if it lists types
- Test: `tests/e2e.rs`

**Interfaces:**
- Consumes: `chat::write_chats`, `Conversation`, `Msg`, `File`, `Copies`, `safe_name`, `cocoa`, `rfc3339`, `Names::get`.
- `pub struct Whatsapp;` implementing `Exporter`: `name()` `"whatsapp"`, `db()` `"AppDomainGroup-group.net.whatsapp.WhatsApp.shared/ChatStorage.sqlite"`, `reads()` that db and `"AppDomainGroup-group.net.whatsapp.WhatsApp.shared/Message/"`.

- [ ] **Step 1: Fixture.** In `tests/e2e.rs`, a `whatsapp_db()` like `sms_db()` that builds the tables and columns the spec lists, with: one 1:1 chat (text with `<b>`, an image with a file, a type 1 image with no local path, a type 0 text that has a media item row with no path, a location, a contact card, a deleted message); one group (a contact-named member, a push-name-only member, a group event); one chat with no messages. Add it and the image file to `contents()` (or a new `with_whatsapp()` content list used only by the new tests, if adding to `contents()` would change other tests' expectations; say which).
- [ ] **Step 2: Test** `export_whatsapp`: with `export_both(&t, &["whatsapp"])`, assert: two chat folders (the empty chat writes none); `index.json` and both `conversation.json` exist; in the 1:1 JSON, the sender of an incoming message is the contact name, the `<b>` text round-trips, the image attachment has a path to an existing file, the no-path image has `missing: true` and `path: null`, the type 0 message with a media row has no attachments, the location text is `Location: <lat>, <lon>` with 6 decimals, the contact card text starts `Contact: `, the deleted message has `unsent: true`; in the group JSON, the push-name-only sender shows the push name and the event has `system: true` and sender `""`; the 1:1 page contains `&lt;b&gt;` and the color `#d9fdd3`; the summary line matches `whatsapp: 2 chats, <m> messages, <a> attachments (1 missing, 0 failed), <s> skipped`. Also `export --all` on the fixture now lists `whatsapp` among the subdirs (update `export_all_writes_every_type`). Run: FAIL.
- [ ] **Step 3: Implement** the exporter and the two templates per the spec's look. Run: PASS. `cargo test` green.
- [ ] **Step 4: Docs.** `docs/reference.md`: the export list, the Output table row, a `### whatsapp` section (source, what each message shows, names, known limits from the spec's non-goals, the JSON is the same as messages), the uses table. README: add WhatsApp to the export line. Commit `export: whatsapp`.
