# Export `--all`, size estimate, one exporter shape: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `export` needs DATA or `--all`, prints a size estimate from the entry list before it writes, can stop after the estimate (`--estimate`), and every exporter has one shared shape.

**Architecture:** A trait `Exporter` in `src/export/mod.rs`, one unit struct per data module. `Data` maps each CLI value to its exporter. The estimate adds up `Entry.size` for the entries under each exporter's `reads()` prefixes. Nothing is decrypted to measure.

**Tech Stack:** Rust 2024, clap derive, existing `Source`/`Entry` (`src/source.rs`).

**Spec:** `docs/superpowers/specs/2026-12-07-export-select-estimate-design.md`

## Global Constraints

- Load the `ponytail` skill before writing code. Strict TDD: write the test, run it, see it fail for the right reason (red must be real), then implement.
- No change to what any exporter writes. `export_both` (backup and extract give the same bytes) must stay green.
- A backup and its extract folder give the same estimate output.
- Never decrypt a file only to measure it. The estimate reads `Entry.size` only.
- Never write to a source backup. No real backup data in the repo. Summaries print counts and sizes only, never names.
- `cargo fmt` clean. `cargo test` green at the end of each task.
- Docs and comments: short STE-style sentences. Comments say why.
- Commit at the end of each task, ending the message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Never push.

## Review Focus

- `export OUT` with no DATA must fail before the password prompt and before any folder is made.
- `--estimate` must make nothing in OUT: no OUT, no `OUT/.ibt-tmp`.
- `--all` together with DATA is a usage error.
- A type that is not in the backup shows `not in this backup` in the estimate, and adds 0 to the total.
- The estimate for `contacts` must not count `AddressBookImages.sqlitedb` twice, and the prefix for `AddressBook.sqlitedb` must not match other files by accident except its `-wal`/`-shm`.

---

### Task 1: One exporter shape

Pure refactor. Behavior does not change.

**Files:**
- Modify: `src/export/mod.rs` (trait, `Data::exporter`, `run` uses the trait)
- Modify: `src/export/{contacts,messages,calendar,calls,voicemail,notes}.rs` (one unit struct each, implementing the trait; the existing `export` fn becomes its body or is called by it)

**Interfaces:**
- Produces:
  ```rust
  pub trait Exporter: Sync {
      /// The CLI value and the folder name under OUT.
      fn name(&self) -> &'static str;
      /// DOMAIN/PATH of the database. No such file entry = not in this backup.
      fn db(&self) -> &'static str;
      /// DOMAIN/PATH prefixes of every file this exporter reads. The estimate adds up their sizes.
      fn reads(&self) -> &'static [&'static str];
      fn export(&self, src: &Source, out: &Path, names: &Names) -> Result<String>;
  }
  impl Data { pub fn exporter(&self) -> &'static dyn Exporter }
  ```
  Unit structs: `contacts::Contacts`, `messages::Messages`, `calendar::Calendar`, `calls::Calls`, `voicemail::Voicemail`, `notes::Notes`.
- `Data::name()` and `Data::db()` go away or delegate to the exporter. `run` calls only trait methods.
- `reads()` values, exactly:
  - contacts: `["HomeDomain/Library/AddressBook/AddressBook.sqlitedb", "HomeDomain/Library/AddressBook/AddressBookImages.sqlitedb"]`
  - messages: `["HomeDomain/Library/SMS/sms.db", "MediaDomain/Library/SMS/Attachments/"]`
  - calendar: `["HomeDomain/Library/Calendar/Calendar.sqlitedb"]`
  - calls: `["HomeDomain/Library/CallHistoryDB/CallHistory.storedata"]`
  - voicemail: `["HomeDomain/Library/Voicemail/"]`
  - notes: `["AppDomainGroup-group.com.apple.notes/"]`

- [ ] **Step 1: Write the failing unit test** in `src/export/mod.rs` `#[cfg(test)]`:

```rust
#[test]
fn every_data_has_its_exporter() {
    for d in Data::value_variants() {
        let e = d.exporter();
        let cli = d.to_possible_value().unwrap();
        assert_eq!(e.name(), cli.get_name());
        assert!(e.reads().iter().any(|p| e.db().starts_with(p)), "{}: reads() must cover db()", e.name());
    }
}
```

- [ ] **Step 2: Run** `cargo test every_data_has_its_exporter`. Expected: compile error, `exporter` not found.
- [ ] **Step 3: Implement** the trait, the six structs and `Data::exporter`. Move each `db` string into its module.
- [ ] **Step 4: Run** `cargo test`. Expected: all pass (28 unit + 1 new, 48 e2e, 2 release).
- [ ] **Step 5: Commit** `export: one Exporter trait for every data type`.

### Task 2: `--all`, and no DATA is an error

**Files:**
- Modify: `src/main.rs` (`Cmd::Export`, the early check, help text)
- Modify: `src/export/mod.rs` (`run` takes the resolved selection; drop the "empty = all" line)
- Modify: `tests/e2e.rs` (new test; existing no-DATA calls get `--all`)
- Modify: `docs/reference.md`, `docs/export.md`, `README.md`

**Interfaces:**
- Consumes: Task 1's `Data::exporter`.
- Produces: `Cmd::Export { out: PathBuf, data: Vec<export::Data>, all: bool }` with `#[arg(long, conflicts_with = "data")] all`. `export::run(src, sel: &[Data], out)` gets a non-empty selection.

- [ ] **Step 1: Write the failing e2e test**:

```rust
#[test]
fn export_needs_data_or_all() {
    let t = Tmp::new("export-needs-data");
    let b = fixture(&t);
    let out = t.0.join("out");
    let o = out.to_str().unwrap();
    // No password: the check runs before the prompt.
    let r = ibt_nopw(&b, &["export", o]);
    let err = String::from_utf8_lossy(&r.stderr);
    assert!(!r.status.success());
    assert!(err.contains("name the data to export, or use --all: contacts, messages, calendar, calls, voicemail, notes"), "{err}");
    assert!(!out.exists(), "OUT must not be created");
    assert_fails(&b, &["export", o, "--all", "calls"], "cannot be used with");
    assert!(!out.exists(), "OUT must not be created");
    ok(&b, &["export", o, "--all"]);
    assert_eq!(subdirs(&out), ["calendar", "calls", "contacts", "messages", "notes", "voicemail"]);
}
```

If `ibt_nopw` returns `Output` with a different shape, adapt the two lines that read it; keep the assertions.

- [ ] **Step 2: Run** `cargo test --test e2e export_needs_data_or_all`. Expected: FAIL. With no DATA the run exports everything today, so the first `assert!(!r.status.success())` or the message check fails.
- [ ] **Step 3: Implement.** Right after `Cli::parse()`, for `Cmd::Export` with empty `data` and no `all`, bail with the exact message above (the list comes from `Data::value_variants()` names joined by `, `). With `all`, the selection is every variant. Help text for `Export`: replace "No DATA = every type." with "Name the DATA, or use --all for every type."
- [ ] **Step 4: Update existing tests** that call `export` with no DATA to pass `--all`: the calls in `out_is_extract_folder`-area test (`x.join("exports")`), `export_then_extract_share_out`, the `files/` guard test loop, `export_nothing_fails_fast` (its no-DATA line becomes `["export", o, "--all"]`; same message), `export_all…` tests, and the real-backup test (`export_all_on_real_backup`). Find them with `grep -n '"export", [^]]*\]' tests/e2e.rs` and check each call with no DATA.
- [ ] **Step 5: Run** `cargo test`. Expected: all pass.
- [ ] **Step 6: Docs.** Every `export` example with no DATA gets `--all`. `docs/reference.md` documents `--all` and the error. `docs/export.md` says why: exports can be very large.
- [ ] **Step 7: Commit** `export: name the data or use --all`.

### Task 3: Size estimate and `--estimate`

**Files:**
- Modify: `src/export/mod.rs` (`estimate`, `human`, `run` prints the estimate first)
- Modify: `src/main.rs` (`--estimate` flag; with it, no dest: temp goes to `--tmp` or system temp, nothing is made in OUT)
- Modify: `tests/e2e.rs`
- Modify: `docs/reference.md`, `docs/export.md`, `README.md`

**Interfaces:**
- Consumes: `Exporter::reads`, `Exporter::db`, `Entry { domain, path, kind, size }`.
- Produces:
  - `pub fn human(bytes: u64) -> String`: decimal units `B`, `kB`, `MB`, `GB`, `TB`. Below GB: no decimals. GB and up: one decimal.
  - `fn estimate(src: &Source, e: &dyn Exporter) -> Option<u64>`: `None` when `db()` has no file entry; else the sum of `size` of `kind == "file"` entries whose `"{domain}/{path}"` starts with any `reads()` prefix.
  - `run(src, sel, out, estimate_only: bool)`.
  - `Cmd::Export { …, #[arg(long)] estimate: bool }`.
- Output, stdout, before anything is written or decrypted beyond Manifest.db:
  ```
  estimate (from the backup list, can be a little high):
    contacts   140 MB
    calls      not in this backup
    total      76.2 GB
  ```
  Each type line is `format!("  {:<10} {}", name, human_or_not_in_backup)`; the total line is `format!("  {:<10} {}", "total", human(sum))`. Header text exactly as above.
- Order in `run`: print the estimate, then the existing "nothing to export" check, then (unless `estimate_only`) the exports. With `estimate_only`, return `Ok(())` after the estimate, before the "nothing to export" check.

- [ ] **Step 1: Write the failing unit test** in `src/export/mod.rs`:

```rust
#[test]
fn human_sizes() {
    assert_eq!(human(0), "0 B");
    assert_eq!(human(999), "999 B");
    assert_eq!(human(1_000), "1 kB");
    assert_eq!(human(140_000_000), "140 MB");
    assert_eq!(human(1_234_567_890), "1.2 GB");
    assert_eq!(human(76_000_000_000), "76.0 GB");
    assert_eq!(human(2_000_000_000_000), "2.0 TB");
}
```

- [ ] **Step 2: Run** `cargo test human_sizes`. Expected: compile error, `human` not found.
- [ ] **Step 3: Implement `human`.** Run: PASS.
- [ ] **Step 4: Write the failing e2e test**:

```rust
#[test]
fn export_estimate_writes_nothing_and_matches_extract() {
    let t = Tmp::new("export-estimate");
    let b = t.0.join("backup");
    let mut c = contents();
    // 2 MB of attachments dominates the small fixture sms.db, so the line is known.
    c.push(("MediaDomain/Library/SMS/Attachments/aa/x.jpg".into(), Item::File(vec![0; 2_000_000], 3)));
    make_backup_with(&b, c);
    let (out, ex) = (t.0.join("out"), t.0.join("ex"));
    let o = out.to_str().unwrap();
    let est = ok(&b, &["export", o, "--all", "--estimate"]);
    assert!(est.starts_with("estimate (from the backup list, can be a little high):\n"), "{est}");
    assert!(est.contains("\n  messages   2 MB\n"), "{est}");
    assert!(est.contains("\n  total      "), "{est}");
    assert!(!out.exists(), "--estimate must make nothing in OUT");
    ok(&b, &["extract", ex.to_str().unwrap()]);
    assert_eq!(ok_nopw(&ex, &["export", o, "--all", "--estimate"]), est, "backup and extract must estimate the same");
    // A normal run prints the same estimate first, then exports.
    let run = ok(&b, &["export", o, "calls"]);
    assert!(run.starts_with("estimate (from the backup list, can be a little high):\n  calls      "), "{run}");
    assert!(out.join("calls").is_dir());
}
```

The fixture sms.db must be under 500 kB for `2 MB` to hold. If it is not, raise the attachment to 20 MB and assert `20 MB`. If the MediaDomain parent folders must exist as `Item::Dir` rows for the fixture to be valid, add them.

- [ ] **Step 5: Run** `cargo test --test e2e export_estimate_writes_nothing_and_matches_extract`. Expected: FAIL, `--estimate` is an unknown argument.
- [ ] **Step 6: Implement** `estimate`, the printing in `run`, and `--estimate` in `main.rs`. With `estimate`, `dest` is `None`, so no temp base or OUT folder is made in OUT.
- [ ] **Step 7: Add the not-in-backup case** to `export_nothing_fails_fast`: `ok`-style run of `["export", o, "--all", "--estimate"]` on the `without_app_data()` backup succeeds, prints `  contacts   not in this backup`, prints `  total      0 B`, and `out` does not exist. Run it red first (it fails before Step 6 code handles it, or confirm it fails by temporarily breaking the not-in-backup branch), then green.
- [ ] **Step 8: Run** `cargo test` and `cargo fmt --check`. Expected: all pass.
- [ ] **Step 9: Docs.** `docs/reference.md`: `--estimate`, the output, and that it can be a little high because an export can skip files. `docs/export.md` and `README.md`: show `ibt -b X export OUT --all --estimate` as the first step.
- [ ] **Step 10: Commit** `export: size estimate from the entry list, and --estimate`.
