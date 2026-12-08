# AGENTS.md

`ibt`: Rust CLI (macOS only) for encrypted iOS backups. Decrypt, export, audit, clean and repack. Back up and restore over USB in pure Rust. GPL-3.0-or-later. Public repo `jpterry/ibt`.

## Hard rules

- No real backup data, UDIDs, device or drive names, or passwords in the repo, commits, issues or logs. `.gitignore` blocks the common files. Check new files anyway.
- Never write to a source backup. `repack` writes an APFS clone (`src/apfs.rs`) to a new folder.
- Never log the backup password. `main` caps the `idevice` log at info because debug dumps the restore request.
- No external executables for device work. Use the `idevice` crate.
- Decrypted output is plaintext. Keep it in the encrypted vault image or `IBT_TMPDIR`, never in the repo.
- Commit when the work is done. Push only when the user says "push". Every push to `main` makes a patch release.
- Don't touch a device while the user runs a restore.

## Map

- `src/main.rs`: CLI (clap), per-process `TMPDIR`, `extract`, `verify`, `check_repack`.
- `src/repack.rs`: delete entries and edit plists, re-encrypt Manifest.db, reopen and verify.
- `src/detect/`: rules that add fixes to a repack `Plan`. One module per rule.
- `src/source.rs`: one reader for a backup or an `extract` folder (`Source`, `Entry`). Read-only commands and `export` use it.
- `src/export/`: `export` command. `mod.rs` has `Data`, `run` and the shared helpers; one module per data type.
- `src/audit.rs`: read-only report. Works on a backup or on an `extract` folder (`index.tsv` present).
- `src/device.rs`: `devices`, `doctor`, `backup`, `restore` (erases first, re-pairs, waits for setup).
- `src/scan.rs`: content search.
- `tests/e2e.rs`: builds a fake encrypted backup, then runs the binary from decrypt to repack.
- Docs: `README.md` (short), `docs/reference.md` (every command), `docs/clean-restore.md`, `docs/export.md`.

## Format facts

- Backup: `xx/<fileID>` blobs, `fileID = sha1("<domain>-<path>")`. Folders and symlinks are Manifest.db rows only. Top level: Manifest.db, Manifest.plist, Info.plist, Status.plist.
- Crypto (crabapple 0.4.8): password → PBKDF2-SHA256(DPSL, DPIC) → PBKDF2-SHA1(SALT, ITER) → unwraps the class keys in the keybag. Per-file key is AES-KW wrapped in MBFile `EncryptionKey` (class u32 LE + 40 bytes). AES-256-CBC with zero IV, so output is deterministic: `check_repack` relies on that.
- MBFile is an NSKeyedArchiver plist. After a plist edit, its `Size` must match the new bytes.
- Empty blob plus Size 0 means an iCloud file that is not on the device.
- crabapple writes the decrypted Manifest.db to `temp_dir()/crabapple-Manifest.db`. `main` gives each process its own TMPDIR. Two `Backup`s in one process collide.
- Keychain item header: u32 version, u32 class. Classes 9-12 are this-device-only (tied to the UID, which survives an erase). Class 12 and Secure Enclave keys are never backed up.
- Restore error 208 at class 1 files means the device has a passcode. That is why restore erases first.

## Work

- Build and test: `cargo test`. `IBT_REAL_BACKUP=… cargo test generator_matches_real_backup -- --nocapture` compares the fake backup with a real one.
- Format: `cargo fmt` (`rustfmt.toml`). CI fails on unformatted code and runs `cargo audit`.
- Password: `IBT_PASSWORD` or `IBT_PASSWORD_FILE`, else a prompt.
- Style: minimal code (reuse, std, existing deps first). Comments say why. Docs and user replies use plain, short STE-style sentences.
- Release: `.github/workflows/release.yml`. Cargo.toml holds `MAJOR.MINOR.0-dev`. The workflow drops the suffix and takes the next patch (highest tag + 1, `.github/next-version.sh`). To start a new series, change it, for example to `0.3.0-dev`.

## Open threads

- Device paths (erase, re-pair, restore wait) are not tested on hardware. A real-device test suite is planned.
- Export roadmap. The user wants all of these, in this order: `--all` and the size estimate (branch `export-2`), JSON, `whatsapp`, then `voice-memos`, `safari`, `OUT/index.html` and `photos`.
  - `--all`: `export OUT` with no DATA is an error. `--all` selects every type except `photos`. Exports can be very large.
  - Size estimate: before it writes, `export` prints the expected size of each type. Take it from Manifest.db `Size` (backup) or `index.tsv` `size` (extract). Never decrypt files only to measure them.
  - Modular exporters: each exporter has one small interface (inputs: `Source`, OUT dir, shared context; output: summary). Goal: move the exporters later into a separate crate or crates, apart from `ibt`.
  - JSON output: every type can also write JSON.
  - `whatsapp`: messages and media as HTML, like `messages`. Source: `AppDomainGroup-group.net.whatsapp.WhatsApp.shared` `ChatStorage.sqlite`.
  - Not possible: Signal (iOS keeps its database out of backups, and the key is this-device-only) and Telegram (no files in a test backup).
  - `voice-memos`: audio plus CSV, like voicemail. Source: `Recordings/` and `CloudRecordings.db`.
  - `safari`: bookmarks and Reading List as an HTML bookmarks file. Source: `Bookmarks.db`.
  - `OUT/index.html`: one page that links to each export in OUT, with its summary counts.
  - `photos`: originals with the real date in each name, plus a CSV of dates, places and albums. Source: `CameraRollDomain` `Media/DCIM` and `Photos.sqlite`. It is often tens of GB, so it runs only when named. An `export` with no DATA leaves it out, and the docs say so.
- Ideas, not requested: a `pack` command that builds a backup from an export, symlink targets in `extract`, an audit of `mis.db` provisioning profiles, keychain owner names for classes 6-8.
