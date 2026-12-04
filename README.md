# ibt — iOS backup tools

Decrypt an encrypted Finder/iTunes backup into a normal folder tree. Later: remove entries and re-pack.

Step-by-step guide to clean a device and restore it: [docs/clean-restore.md](docs/clean-restore.md).

Work on a copy of the backup. Never point `ibt` at `~/Library/Application Support/MobileSync/Backup`.

## Install

macOS only. The `latest` prerelease is rebuilt from every push to `main`; tagged releases are `v*`. The binary is universal (Apple silicon and Intel). It is unsigned and not notarized, so Gatekeeper blocks it until you clear the quarantine flag.

```sh
base=https://github.com/jpterry/ibt/releases/download/latest
curl -LO "$base/ibt-macos-universal.tar.gz" -LO "$base/ibt-macos-universal.tar.gz.sha256"
shasum -a 256 -c ibt-macos-universal.tar.gz.sha256
tar -xzf ibt-macos-universal.tar.gz
xattr -d com.apple.quarantine ibt 2>/dev/null   # set only if a browser downloaded it
./ibt --help
```

Or build from source: `cargo build --release`.

## Encrypted vault for the export

The export is plaintext. Put it inside an encrypted ASIF image (Apple Sparse Image Format: one file that grows as it fills). If something backs up the vault incrementally, use a sparsebundle instead, so that only changed parts get copied.

```sh
# Create once. macOS asks for the image password in a dialog.
diskutil image create blank --format ASIF --encrypt --fs APFS --size 500G \
  --volumeName ibt-vault "/Volumes/External/ibt-scratch/ibt-vault.asif"

diskutil image attach "/Volumes/External/ibt-scratch/ibt-vault.asif"   # mounts /Volumes/ibt-vault
diskutil eject /Volumes/ibt-vault
```

## Commands

```sh
export IBT_PASSWORD_FILE=/Volumes/ibt-vault/.password   # optional; otherwise ibt prompts
export IBT_TMPDIR=/Volumes/ibt-vault/.ibt-tmp           # keeps decrypted Manifest.db in the vault
B="/Volumes/External/ibt-scratch/<UDID>"

cargo run -r -- -b "$B" info
cargo run -r -- -b "$B" ls [filter]
cargo run -r -- -b "$B" roundtrip
cargo run -r -- -b "$B" extract /Volumes/ibt-vault/<UDID>-<date> [filter]
cargo run -r -- -b "$B" scan mybloxx myxxdev        # search file contents; plists show key paths
cargo run -r -- -b "$B" detect mybloxx              # run detection rules (alias: myxxdev)
cargo run -r -- -b "$B" repack OUT --detect mybloxx # cleaned copy, then verified
cargo run -r -- -b "$B" repack OUT --delete DOMAIN/PATH --edit 'DOMAIN/PATH:Key/Path=false'

# Device commands (no -b needed). Pure Rust over macOS's usbmuxd; no Finder or libimobiledevice.
cargo run -r -- devices --query                     # name, iOS, encryption, Find My state
cargo run -r -- backup "/Volumes/External/ibt-scratch" [--set-password]
cargo run -r -- restore "$B.clean"                  # erases the device; Find My must be off
```

`repack` clones the backup with `cp -c` (APFS clone, so OUT must be on the same volume), then changes only the targeted blobs and `Manifest.db`. Edited plists keep the same file key and encoding, and the size recorded in `Manifest.db` is updated. It then reopens OUT and checks each change.

Detection rules live in `src/detect/`, one module per rule. MYbloXX rules come from <https://gist.github.com/beer-psi/9bc6ea49bb3d7076990e46fe473c8a9a>. The PAC proxy is in `ManagedPreferencesDomain`, which "Reset Network Settings" does not clear.

`extract` writes `OUT/<domain>/<path>` and `OUT/index.tsv`, which lists every entry with a status: `ok`, `size-diff` (a live SQLite file changed after iOS recorded its size; the content is fine), `not-local` (an evicted iCloud file; the backup has no bytes for it) or `fail`. It also writes crabapple's decrypted `Manifest.db` temp file into `OUT/.ibt-tmp/`, so no plaintext lands in `/tmp`.

Known gap: symlinks appear only in `index.tsv`, because crabapple does not expose their targets.
