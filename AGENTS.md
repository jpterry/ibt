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
- `src/source.rs`: one reader for a backup or an `extract` folder (`Source`, `Entry`). Read-only commands and `export` use it. `Source::sqlite` gives an open private copy of a database, with its WAL.
- `src/keybag.rs`: class keys from the backup keybag in `Manifest.plist`, for `passwords`.
- `src/export/`: `export` command. `mod.rs` has `Data`, `Options` (`--deleted`, `--app-logins` and the class keys for `passwords`), the `Exporter` trait, `Cx` (what `export` gets: source, OUT folder, names, options), `run` and the shared helpers (`csv_row`, `csv_time`, `yes_no`, `has_tables` and others). Every exporter is a unit struct. There is one module per data type. Every exporter also writes JSON beside its files, from typed `Serialize` records, with `write_json` and `rfc3339` in `mod.rs`. Paths are relative to the JSON file. A missing date or a file that was not copied is `null`. `index.rs` writes `OUT/index.html` and `index.json` after each run, from the JSON of every type folder in OUT. It replaces only its own `index.html` (marker first line).
- `src/audit.rs`: read-only report. Works on a backup or on an `extract` folder (`index.tsv` present).
- `src/device.rs`: `devices`, `doctor`, `backup`, `restore` (erases first, re-pairs, waits for setup).
- `src/session.rs`: what the Mac does around a backup: Info.plist, the sync lock, passcode and cancel notifications.
- `src/iokit.rs`: USB link speed from the I/O Registry (the speed from usbmuxd can be wrong) and the hold on idle sleep.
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
- Keychain item v3: after the header, u32 wrapped-key length, the AES-KW wrapped item key, then AES-256-GCM with no IV (tag at the end). The plaintext is a DER set of attributes. The access group (`agrp`) is inside it, so it is not readable without the password. The backup keybag unwraps WRAP 2 classes with the password. WRAP 3 classes also need the device key.
- `inet` groups: saved passwords are `com.apple.password-manager` (older iOS: `com.apple.cfnetwork`). Other `com.apple.*` groups are system data. Every other group is an app login. iCloud Keychain items are not in a backup. The test backup had 0 saved passwords, 43 app items and 4 system items.
- Restore error 208 at class 1 files means the device has a passcode. That is why restore erases first.

## Work

- Build and test: `cargo test`. `IBT_REAL_BACKUP=… cargo test generator_matches_real_backup -- --nocapture` compares the fake backup with a real one.
- Format: `cargo fmt` (`rustfmt.toml`). CI fails on unformatted code and runs `cargo audit`.
- Password: `IBT_PASSWORD` or `IBT_PASSWORD_FILE`, else a prompt. The user runs every command that needs the backup password. Never ask for it, read it or log it.
- Real data: `/Volumes/ibt-vault/<device>-<date>` (an extract in the vault). Check counts, schemas and value ranges only, with `sqlite3 -readonly "file:<db>?immutable=1"`. Never print rows, names, numbers or secrets. To check exporter output, print shapes and counts only.
- Style: minimal code (reuse, std, existing deps first). Comments say why. Docs and user replies use plain, short STE-style sentences.
- Release: `.github/workflows/release.yml`. Cargo.toml holds `MAJOR.MINOR.0-dev`. The workflow drops the suffix and takes the next patch (highest tag + 1, `.github/next-version.sh`). To start a new series, change it, for example to `0.6.0-dev`. It is `0.5.0-dev` now.

## Open threads

- `idevicebackup2.c` (libimobiledevice, C) is the checklist for device steps. When a device run fails, compare the steps. ibt follows it except: no app icons in Info.plist, no suspend and resume notifications.
- Tested on hardware (iOS 27.2.1, December 2026): full backup over USB, incremental backup over `--wifi`, the passcode notification, Info.plist, the sync lock. The phone probably locked during a Wi-Fi run, and the Health files came through (escrow bag). Expect 3-5 GB for each incremental run: iOS sends a changed database (Photos, Health) again as a whole.
- Not tested on hardware: erase, re-pair, restore wait, the app list that `restore` sends (RestoreApplications.plist, from `Applications` of Info.plist), the cancel notification, Ctrl-C with the current cleanup order, the `backup` pairing prompt, the encryption setup (password change) and the Wi-Fi backup offer. A real-device test suite is planned. It waits until the user has a spare device and a backup to sacrifice. `pack` waits too.
- Export: not possible for Signal (iOS keeps its database out of backups, and the key is this-device-only) or Telegram (no files in a test backup).
- Last release: v0.4.1. It added `reminders`, Safari history, opt-in `health` and opt-in `passwords` (with `--app-logins`). No export work is open.
- Known gaps, deferred on purpose:
  - Health: body fat, blood pressure, blood glucose and menstrual flow are not in `TYPES`, because the test backup had no rows. Check them on a backup that has them.
  - Health: `index.rs` reads every health JSON on each export run. On a large OUT this costs seconds.
  - Passwords: from a backup, ibt derives the password key twice, because crabapple does not expose its class keys. ibt does not zeroize the keys.
  - Reminders: older iOS keeps reminders in Calendar.sqlitedb. ibt reports them as "not in this backup".
  - `audit` reads the class of a keychain item without checking its version.
- Ideas, not requested: a `pack` command that builds a backup from an export, symlink targets in `extract`, an audit of `mis.db` provisioning profiles, keychain owner names for classes 6-8.
