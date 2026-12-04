# ibt: iOS backup tools

`ibt` decrypts encrypted Finder and iTunes backups of iPhones and iPads. It exports a backup to a normal folder tree. It also removes files and settings from a backup and writes a clean, re-encrypted copy that you can restore.

To clean a device and restore it, follow the guide in [docs/clean-restore.md](docs/clean-restore.md).

`ibt` only reads the source backup. `repack` writes a new folder next to it. You can work directly in Finder's backup folder, `~/Library/Application Support/MobileSync/Backup`. Terminal needs Full Disk Access to read it. If that backup is your real backup, keep the original until the restored device works.

## Encrypted vault for the export

The export is plaintext. Put it inside an encrypted ASIF image. ASIF (Apple Sparse Image Format) is one file that grows as it fills. If a backup tool copies the vault incrementally, use a sparsebundle instead. Then the tool copies only the changed parts.

```sh
# Create once. macOS asks for the image password in a dialog.
diskutil image create blank --format ASIF --encrypt --fs APFS --size 500G \
  --volumeName ibt-vault "/Volumes/External/ibt-scratch/ibt-vault.asif"

diskutil image attach "/Volumes/External/ibt-scratch/ibt-vault.asif"   # mounts /Volumes/ibt-vault
diskutil eject /Volumes/ibt-vault
```

## Commands

```sh
read -s IBT_PASSWORD && export IBT_PASSWORD               # or IBT_PASSWORD_FILE=<file>; else ibt prompts
export IBT_TMPDIR=/Volumes/ibt-vault/.ibt-tmp           # keeps decrypted Manifest.db in the vault
B="/Volumes/External/ibt-scratch/<UDID>"

cargo run -r -- -b "$B" info
cargo run -r -- -b "$B" ls [filter]
cargo run -r -- -b "$B" check-repack                # can ibt rewrite this backup? (alias: roundtrip)
cargo run -r -- -b "$B" extract /Volumes/ibt-vault/<UDID>-<date> [filter]
cargo run -r -- -b "$B" scan mybloxx myxxdev        # search file contents; plists show key paths
cargo run -r -- -b "$B" detect mybloxx              # run detection rules (alias: myxxdev)
cargo run -r -- -b "$B" repack OUT --detect mybloxx # cleaned copy, then verified
cargo run -r -- -b "$B" repack OUT --delete DOMAIN/PATH --edit 'DOMAIN/PATH:Key/Path=false'

# Device commands (no -b needed). Pure Rust over macOS's usbmuxd; no Finder or libimobiledevice.
cargo run -r -- devices --query                     # name, iOS, encryption, Find My state
cargo run -r -- backup "/Volumes/External/ibt-scratch" [--set-password | --generate-password]
cargo run -r -- restore "$B.clean"                  # erases the device; Find My must be off
```

## How repack works

Run `check-repack` first. It decrypts `Manifest.db`, encrypts it again with the same key, and compares the result with the original file. The two files must match byte for byte. A match shows that the password is right and that `ibt` uses the same encryption as iOS. Then `repack` can write a `Manifest.db` that the device accepts.

1. `repack` clones the backup with `cp -c`. This is an APFS clone, so OUT must be on the same volume as the backup.
2. It changes only the targeted files and `Manifest.db`.
3. An edited plist keeps its file key and its encoding. `repack` updates the size that `Manifest.db` records for it.
4. It reopens OUT and checks each change.

## Detection rules

Each rule is one module in `src/detect/`. The MYbloXX rules come from <https://gist.github.com/beer-psi/9bc6ea49bb3d7076990e46fe473c8a9a>. MYbloXX puts its PAC proxy in `ManagedPreferencesDomain`. "Reset Network Settings" does not clear that domain.

## Extract output

`extract` writes each file to `OUT/<domain>/<path>`. It also writes `OUT/index.tsv`, which lists every entry with one of these statuses:

- `ok`: the file decrypted, and its size matches the manifest.
- `size-diff`: a live SQLite file changed after iOS recorded its size. The content is fine.
- `not-local`: an evicted iCloud file. The backup has no bytes for it.
- `fail`: the file did not decrypt.

crabapple writes a decrypted copy of `Manifest.db` to a temp file. `extract` puts that file in `OUT/.ibt-tmp/`, so no plaintext lands in `/tmp`.

Known gap: symlinks appear only in `index.tsv`, because crabapple does not expose their targets.
