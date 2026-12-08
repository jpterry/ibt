# Export rest of roadmap Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Clone copies from an extract, then the `voice-memos`, `safari` and opt-in `photos` types, then `OUT/index.html`.

**Architecture:** Each type is one module in `src/export/` implementing `Exporter`, with records feeding both its file and its JSON. Clone copies live in `Source::copy_to`. The index runs at the end of `export::run`.

**Tech Stack:** Rust 2024, rusqlite, minijinja (serde), serde_json, libc (for `getattrlist`, already a dependency).

**Spec:** `docs/superpowers/specs/2026-12-07-export-rest-design.md` (sources, columns, file names, CSV headers, JSON schemas, summary lines: all verbatim there).

## Global Constraints

- Load the `ponytail` skill before writing code. Strict TDD: red must be real.
- Existing output bytes of other types do not change, except where a task says so.
- A backup and its extract give byte-identical output (`export_both`).
- JSON: `write_json` (`"version": 1` first), `rfc3339` times, relative paths, `null` for a missing date or a file that was not copied.
- File writes: `export::write` / `Copies::copy` (mode 0600, never over an existing file).
- No real backup data in the repo. Summaries print counts only, never names.
- `cargo fmt` clean, `cargo test` green, no warnings, at the end of each task.
- Docs: `docs/reference.md` (export list, Output table, uses table, one `###` section per type), `README.md` export line. Short plain STE-style sentences, no dashes.
- Commit at the end of each task, ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Never push. Never `git add -A`.

## Review Focus

- A clone must leave the output file at mode 0600 and must never change the source file.
- `--all` must not export photos, and must still show their size.
- The index must never overwrite an `OUT/index.html` that `export` did not write.
- Photo file names from the database (`ZFILENAME`, `ZORIGINALFILENAME`) are untrusted: `safe_name` them; a `ZDIRECTORY` with `..` must not escape `CameraRollDomain/Media/` (resolve only as DOMAIN/PATH names).
- Safari titles and URLs are HTML-escaped in `bookmarks.html`; a `javascript:` URL is written as text, not as a link.

---

### Task 1: Clone copies from an extract

**Files:** `src/source.rs` (`copy_to`), `src/apfs.rs` if a helper is needed. Test in `src/source.rs` tests.

**Interfaces:** `Source::copy_to` keeps its signature. For `Source::Export`, clone `root.join(name)` to `dest`, then set mode 0600; on any clone error fall back to a plain copy. Note: `std::fs::copy` on macOS already tries `fclonefileat` first and falls back to a copy, so it may be all that is needed; `apfs::clone` is the other option.

Scope (user request: use clones anywhere attachments are copied): every exporter copies files through `Copies::copy` → `Source::copy_to`, and `Source::sqlite` copies databases the same way, so this one change covers messages, whatsapp, notes, voicemail, voice memos, photos and the temp database copies. Check with `grep -rn "io::copy\|fs::copy" src/export src/source.rs` that no exporter copies files another way.

- [ ] **Step 1: Unit test** `copy_to_clones_from_an_extract`: an extract folder in a temp dir on the same volume, a 1 MB file; after `copy_to`, the bytes match, the mode is 0600, the source mode and bytes are unchanged, and the destination is a clone. Prove the clone with `getattrlist` `ATTR_CMNEXT_PRIVATESIZE` (private size 0 for a full clone; a copy has private size ≥ the file size), or another observable you can show is reliable. Run: FAIL (a stream copy is not a clone).
- [ ] **Step 2: Implement.** Run: PASS. `cargo test` green.
- [ ] **Step 3: Docs** (reference.md "Export app data": an export from an extract on the same APFS volume clones files, so it uses almost no space). Commit `source: clone files out of an extract on the same APFS volume`.

### Task 2: voice-memos

**Files:** create `src/export/voice_memos.rs`; modify `src/export/mod.rs` (`Data::VoiceMemos`, CLI value `voice-memos`, after `Whatsapp`), `tests/e2e.rs`, docs.

**Interfaces:** `pub struct VoiceMemos;` `db()` `AppDomainGroup-group.com.apple.VoiceMemos.shared/Recordings/CloudRecordings.db`, `reads()` `["AppDomainGroup-group.com.apple.VoiceMemos.shared/Recordings/"]`. Pattern: `voicemail.rs`.

- [ ] **Step 1: Fixture and test** `export_voice_memos`: a fake `CloudRecordings.db` with three recordings (one `.m4a` with its file, one `.qta` with its file, one with no file in the backup); `export_both(&t, &["voice-memos"])`; assert the file names, CSV header and rows, JSON per the spec (null `file` for the missing one), and the summary `voice-memos: 3 voice memos (1 missing, 0 failed)`. Update `--all` subdir and estimate expectations if the fixture is in `contents()`. Run: FAIL.
- [ ] **Step 2: Implement.** PASS; `cargo test` green.
- [ ] **Step 3: Docs, commit** `export: voice-memos`.

### Task 3: safari

**Files:** create `src/export/safari.rs`; modify `src/export/mod.rs` (`Data::Safari`, after `VoiceMemos`), `tests/e2e.rs`, docs.

**Interfaces:** `pub struct Safari;` `db()` and `reads()` `HomeDomain/Library/Safari/Bookmarks.db`.

- [ ] **Step 1: Fixture and test** `export_safari`: a fake `Bookmarks.db` with root, Favorites bar (two bookmarks, one in a subfolder), Bookmarks menu (one bookmark with `<&>` in its title), a deleted bookmark, a `javascript:` bookmark, and a Reading List with one read and one unread item; `export_both(&t, &["safari"])`; assert `bookmarks.html` starts with `<!DOCTYPE NETSCAPE-Bookmark-file-1>`, keeps order, escapes the title, has no deleted item, has the `javascript:` URL only as text, and has a `Reading List` folder; assert `bookmarks.json` per the spec; summary per the spec. Run: FAIL.
- [ ] **Step 2: Implement.** PASS; `cargo test` green.
- [ ] **Step 3: Docs, commit** `export: safari bookmarks and Reading List`.

### Task 4: photos (opt-in)

**Files:** create `src/export/photos.rs`; modify `src/export/mod.rs` (`Data::Photos`, last; `--all` leaves it out; the estimate line `photos     not in --all (<size>)` when `--all` is used), `src/main.rs` help text for `--all`, `tests/e2e.rs`, docs.

**Interfaces:**
- `pub struct Photos;` `db()` `CameraRollDomain/Media/PhotoData/Photos.sqlite`, `reads()` `["CameraRollDomain/Media/DCIM/", "CameraRollDomain/Media/PhotoData/Photos.sqlite"]` (other originals under `Media/` that `ZDIRECTORY` names are still copied; the estimate counts DCIM only, and the docs say so).
- A way for `Data` to mark a type opt-in (for example `fn in_all(&self) -> bool` on `Data` or on the trait, default true). `--all` uses it, and the no-DATA error message still lists every type.

- [ ] **Step 1: Fixture and test** `export_photos`: a fake `Photos.sqlite` with `ZASSET`, `ZADDITIONALASSETATTRIBUTES`, `ZGENERICALBUM` and a `Z_<n>ASSETS` join table (use a number other than the real backup's, for example `Z_27ASSETS` with `Z_27ALBUMS`/`Z_3ASSETS`, so the lookup is tested), and four assets: a photo with original name, time zone offset, location and one album; a video; a trashed photo; a hidden photo whose file is not in the backup. `export_both(&t, &["photos"])`; assert the year folders and names per the spec, the CSV header and rows, the JSON, the modified time of a copied file, and the summary. A second test: `export OUT --all` writes no `photos` folder and its estimate has the `photos     not in --all (` line. Run: FAIL.
- [ ] **Step 2: Implement.** PASS; `cargo test` green.
- [ ] **Step 3: Docs** (opt-in, size, what is not exported), **commit** `export: photos, opt-in`.

### Task 5: OUT/index.html

**Files:** create `src/export/index.rs` and `src/export/templates/out-index.html`; modify `src/export/mod.rs` (`run` calls it at the end, also when some types failed, not with `--estimate`), `tests/e2e.rs`, docs.

**Interfaces:** `pub(super) fn write_index(out: &Path) -> Result<()>`: reads each known type folder in OUT and its JSON, writes `OUT/index.html` (first line `<!-- ibt export index -->`) and `OUT/index.json` per the spec. `export::write` refuses to overwrite, so this one writer replaces its own earlier file explicitly, and only when the marker is present.

- [ ] **Step 1: Test** `export_index`: export `calls` into OUT, then `contacts` into the same OUT in a second run; `OUT/index.html` links both with their counts, and `OUT/index.json` lists both. A third run into an OUT whose `index.html` has no marker leaves that file unchanged and prints a note. An OUT that is an extract folder: the index links no path under `files/`. Run: FAIL.
- [ ] **Step 2: Implement.** PASS; `cargo test` green. Update tests that list OUT's top level (`export_then_extract_share_out` and similar) for the two new files.
- [ ] **Step 3: Docs** (reference.md: the index; AGENTS.md: remove the finished roadmap items), **commit** `export: OUT/index.html`.
