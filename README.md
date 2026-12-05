# ibt: iOS backup tools

`ibt` works with encrypted Finder and iTunes backups of iPhones and iPads. It has two main uses:

| | Clean a backup | Export a backup |
|---|---|---|
| What it does | Removes files and settings, then writes a re-encrypted copy that you can restore | Decrypts every file into a normal folder tree |
| Commands | `detect`, `check-repack`, `repack` | `extract` |
| Plaintext on disk | Only `Manifest.db`, in a temp file, while a command runs | All of your data |
| Vault | Not needed | Required |
| Disk space | Almost none: the copy is an APFS clone | About the size of the backup |

`ibt` never changes the source backup. It only reads it.

## Install

`ibt` runs on macOS only. The binary is universal, so it runs on Apple silicon and Intel Macs. Every push to `main` rebuilds the `latest` prerelease. Tags named `v*` make versioned releases.

The binary is not signed or notarized. If a browser downloads it, Gatekeeper blocks it until you clear the quarantine flag.

```sh
base=https://github.com/jpterry/ibt/releases/download/latest
curl -LO "$base/ibt-macos-universal.tar.gz" -LO "$base/ibt-macos-universal.tar.gz.sha256"
shasum -a 256 -c ibt-macos-universal.tar.gz.sha256
tar -xzf ibt-macos-universal.tar.gz
xattr -d com.apple.quarantine ibt 2>/dev/null   # set only if a browser downloaded it
./ibt --help
```

To build from source, run `cargo install --path .` in a clone of this repo.

## Clean a backup

Use this to remove leftovers that survive restores, for example the MYbloXX PAC proxy. The full steps, from backup to restore, are in [docs/clean-restore.md](docs/clean-restore.md).

You can work almost in place, in Finder's backup folder: `~/Library/Application Support/MobileSync/Backup`. Terminal needs Full Disk Access to read it. `repack` writes the clean copy next to the original as an APFS clone. Then you swap the folders and restore. If the backup is your real backup, keep the original until the restored device works.

```sh
read -s IBT_PASSWORD && export IBT_PASSWORD     # or IBT_PASSWORD_FILE=<file>; else ibt prompts
B="$HOME/Library/Application Support/MobileSync/Backup/<UDID>"

ibt -b "$B" check-repack                         # password right, and ibt can rewrite this backup
ibt -b "$B" detect mybloxx                       # report only (alias: myxxdev)
ibt -b "$B" repack "$B.clean" --detect mybloxx   # clean copy, then verified

# Manual changes instead of, or on top of, a detection rule:
ibt -b "$B" repack "$B.clean" --delete DOMAIN/PATH --edit 'DOMAIN/PATH:Key/Path=false'
```

`--delete` takes three forms:

- `DOMAIN/FILE` deletes one file.
- `DOMAIN/DIR` deletes the folder and everything in it.
- `DOMAIN` deletes the whole domain, for example all data of one app: `--delete AppDomain-com.spotify.client`.

Use `ibt -b "$B" ls TEXT` to see what a target covers. If `repack` or its check fails, it deletes OUT, so you cannot restore a half-written backup.

The edited files stay encrypted on disk. `ibt` decrypts them in memory only. The one plaintext file is `Manifest.db`, the index of the backup. It holds file names, paths, sizes and wrapped file keys, but no file contents. `ibt` writes it to a temp file and deletes it when the command ends. To keep it off the system disk too, set `IBT_TMPDIR` to a folder on an encrypted volume.

### How repack works

Run `check-repack` first. It decrypts `Manifest.db`, encrypts it again with the same key, and compares the result with the original file. The two files must match byte for byte. A match shows that the password is right and that `ibt` uses the same encryption as iOS. Then `repack` can write a `Manifest.db` that the device accepts.

1. `repack` clones the backup with `cp -c`. This is an APFS clone, so OUT must be on the same volume as the backup.
2. It changes only the targeted files and `Manifest.db`.
3. An edited plist keeps its file key and its encoding. `repack` updates the size that `Manifest.db` records for it.
4. It reopens OUT and checks each change.

### Detection rules

Each rule is one module in `src/detect/`. The MYbloXX rules come from <https://gist.github.com/beer-psi/9bc6ea49bb3d7076990e46fe473c8a9a>. MYbloXX puts its PAC proxy in `ManagedPreferencesDomain`. "Reset Network Settings" does not clear that domain.

## Export a backup

Use this to keep your data in a form that you can browse and back up: messages, photos, app data and settings.

The export is plaintext. It holds all of your private data, so put it inside an encrypted vault. Create the vault as an encrypted ASIF image. ASIF (Apple Sparse Image Format) is one file that grows as it fills. If a backup tool copies the vault incrementally, use a sparsebundle instead. Then the tool copies only the changed parts.

```sh
# Create once. macOS asks for the image password in a dialog.
diskutil image create blank --format ASIF --encrypt --fs APFS --size 500G \
  --volumeName ibt-vault "/Volumes/External/ibt-vault.asif"

diskutil image attach "/Volumes/External/ibt-vault.asif"   # mounts /Volumes/ibt-vault
ibt -b "$B" extract /Volumes/ibt-vault/<UDID>-<date>       # everything
diskutil eject /Volumes/ibt-vault
```

### List and pick files

`ls` and `extract` take the same filter. With no filter, they cover every entry.

```sh
ibt -b "$B" ls '*.plist' --domain HomeDomain          # glob over DOMAIN/PATH; * crosses /
ibt -b "$B" ls --domain 'AppDomain-*' --kind file     # domain exact or glob; kind file|dir|link
ibt -b "$B" ls -l 'HomeDomain/Library/SMS/sms.db*'    # -l adds kind and size
ibt -b "$B" extract OUT 'HomeDomain/Library/SMS/*'    # extract only what matches

# Save a list, edit it, then extract exactly those files:
ibt -b "$B" ls 'HomeDomain/Library/SMS/*' > list.txt
ibt -b "$B" extract OUT --list list.txt               # or pipe: ... ls ... | ibt ... extract OUT --list -
```

A pattern with `*` or `?` is a glob over the whole `DOMAIN/PATH`. A pattern without them matches any part of the name. Several patterns and `--list` combine with "or". `--domain` and `--kind` must also match.

To browse the vault without changes, attach it with `--readOnly`. Then Finder cannot add `.DS_Store` files.

`extract` writes each file to `OUT/<domain>/<path>`. It also writes `OUT/index.tsv`, which lists every entry with one of these statuses:

- `ok`: the file decrypted, and its size matches the manifest.
- `size-diff`: a live SQLite file changed after iOS recorded its size. The content is fine.
- `not-local`: an evicted iCloud file. The backup has no bytes for it.
- `fail`: the file did not decrypt.

`extract` puts its temp copy of `Manifest.db` in `OUT/.ibt-tmp/`, inside the vault, unless `IBT_TMPDIR` is set. Each `ibt` process makes its own temp folder with `mkdtemp`: a random name, readable only by you. It deletes the folder when it ends. A process that you kill with Ctrl-C leaves its folder behind.

Known gap: symlinks appear only in `index.tsv`, because crabapple does not expose their targets.

## Other commands

```sh
ibt -b "$B" info                                 # device, iOS version, entry and domain counts
ibt -b "$B" ls [PATTERN...] [--domain D] [--kind K] [-l]   # list entries (see "List and pick files")
ibt -b "$B" scan mybloxx myxxdev                 # search file contents; plists show key paths

# Device commands (no -b). Pure Rust over the macOS usbmuxd service; no Finder or libimobiledevice.
ibt doctor [PATH]                                # preflight: Find My, encryption, link speed, APFS, clones, space
ibt devices --query                              # name, link speed, iOS, encryption, Find My state
ibt backup <folder>                              # stops if encryption is off (--allow-unencrypted)
                                                 # an existing backup is snapshotted, and restored if the run fails
ibt restore "$B.clean"                           # erases the device; Find My must be off
```

To run from a clone without installing, use `cargo run -r --` in place of `ibt`.

## Credits

`ibt` stands on other people's work:

- [crabapple](https://github.com/ReagentX/crabapple) by Christopher Sardegna (ReagentX) reads and decrypts encrypted iOS backups. It is also the base of [imessage-exporter](https://github.com/ReagentX/imessage-exporter). `ibt` uses it for the keys, `Manifest.db` and file decryption.
- [idevice](https://github.com/jkcoxson/idevice) by Jackson Coxson talks to iOS devices in pure Rust. `ibt` uses it for the device list, lockdown, backup and restore over the macOS usbmuxd service.
- [libimobiledevice](https://libimobiledevice.org/) is the long-standing open-source implementation of these device protocols. Its `idevicebackup2` tool was the reference for how backup and restore work.
- [beer-psi's guide](https://gist.github.com/beer-psi/9bc6ea49bb3d7076990e46fe473c8a9a) found where MYbloXX hides its proxy settings. The `mybloxx` detection rule follows it.

Thank you.

## License

GPL-3.0-or-later, the same license as the `crabapple` library that `ibt` uses. See [LICENSE](LICENSE).
