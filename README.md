# ibt: iOS backup tools

`ibt` reads and edits encrypted backups of iPhones and iPads on a Mac. It does three jobs:

| Job | Commands | What you get |
|---|---|---|
| Clean a backup | `detect`, `check-repack`, `repack` | A re-encrypted copy without the files or settings you removed. You restore it to the device. |
| Export a backup | `ls`, `extract`, `scan` | Your data as normal files, inside an encrypted vault. |
| Back up and restore over USB | `doctor`, `devices`, `backup`, `restore` | The same backups and restores that Finder makes, without Finder. |

`ibt` never changes a source backup. It only reads it and writes new folders next to it.

`ibt` works with backups from Finder, iTunes, Apple Configurator and `ibt backup`. It runs on macOS only, because it uses APFS clones and the macOS USB service.

## Install

Download the `latest` release. The binary is universal: it runs on Apple silicon and Intel Macs. Every push to `main` rebuilds `latest`, and tags named `v*` make versioned releases.

The binary is not signed or notarized. If a browser downloads it, Gatekeeper blocks it until you clear the quarantine flag.

```sh
base=https://github.com/jpterry/ibt/releases/download/latest
curl -LO "$base/ibt-macos-universal.tar.gz" -LO "$base/ibt-macos-universal.tar.gz.sha256"
shasum -a 256 -c ibt-macos-universal.tar.gz.sha256
tar -xzf ibt-macos-universal.tar.gz
xattr -d com.apple.quarantine ibt 2>/dev/null   # set only if a browser downloaded it
./ibt --help
```

To build from source, run `cargo install --path .` in a clone of this repo. To run without installing, use `cargo run -r --` in place of `ibt`.

## Before you start

### Check your setup

`doctor` finds the problems that make a backup, repack or restore fail or crawl:

```sh
ibt doctor "$HOME/Library/Application Support/MobileSync/Backup"
```

| Check | Result if it fails |
|---|---|
| Find My is on (Activation Lock) | warning: restore refuses, and an erase asks for the Apple ID |
| Backup encryption is off | warning: `backup` stops |
| The device is on Wi-Fi only, or on USB 2 (480 Mb/s) or slower | warning: everything is slow |
| `ibt` cannot read the folder | error: give Terminal Full Disk Access |
| The folder is not on APFS, or a test clone fails | error: `repack` and backup snapshots need APFS clones |
| Free space is less than the device data + 10% | warning |

### Backup password

Every command that opens a backup needs its password. `ibt` takes it from the first of these that is set:

1. `IBT_PASSWORD`, an environment variable.
2. `IBT_PASSWORD_FILE`, a file that holds the password.
3. A prompt.

Set it once per shell. `read -s` keeps it out of your shell history:

```sh
read -s IBT_PASSWORD && export IBT_PASSWORD
```

### Temp files

crabapple writes a decrypted copy of `Manifest.db` to a temp file. `Manifest.db` is the index of the backup. It holds file names, paths, sizes and wrapped file keys, but no file contents. On an iPad with 160,000 entries, it is about 250 MB.

Each `ibt` process makes its own temp folder with `mkdtemp`. The folder has a random name, and only you can read it. `ibt` deletes it when the command ends. A process that you kill with Ctrl-C leaves its folder behind.

To keep these files off the system disk, set `IBT_TMPDIR` to a folder on an encrypted volume.

## Clean a backup

Some files and settings survive every restore. The MYbloXX PAC proxy is one example: an old jailbreak ad blocker that hides in `ManagedPreferencesDomain`. "Reset Network Settings" does not clear it. To remove such leftovers, you edit a backup and restore it.

The full steps, from backup to restore, are in [docs/clean-restore.md](docs/clean-restore.md).

```sh
B="$HOME/Library/Application Support/MobileSync/Backup/<UDID>"

ibt -b "$B" check-repack                         # password right, and ibt can rewrite this backup
ibt -b "$B" detect mybloxx                       # report only (alias: myxxdev)
ibt -b "$B" repack "$B.clean" --detect mybloxx   # write a clean copy, then verify it

# Manual changes, instead of or on top of a rule:
ibt -b "$B" repack "$B.clean" --delete DOMAIN/PATH --edit 'DOMAIN/PATH:Key/Path=false'
```

You can work in Finder's backup folder. Terminal needs Full Disk Access to read it. `repack` writes the clean copy next to the original. Then you swap the two folders and restore. If the backup is your only real backup, keep the original until the restored device works.

`--delete` takes three forms:

- `DOMAIN/FILE` deletes one file.
- `DOMAIN/DIR` deletes the folder and everything in it.
- `DOMAIN` deletes the whole domain, for example all data of one app: `--delete AppDomain-com.spotify.client`.

`--edit FILE:KEY` removes a key from a plist. `--edit FILE:KEY=VALUE` sets it. A value of `true` or `false` becomes a boolean, a number becomes an integer, and anything else becomes a string. `KEY` is a path such as `NetworkServices/<id>/Proxies`. `scan` prints these paths for you.

To see what a target covers before you delete it, run `ibt -b "$B" ls TARGET`.

### How repack works

1. `check-repack` decrypts `Manifest.db`, encrypts it again with the same key and compares the result with the original. The two must match byte for byte. A match proves that the password is right and that `ibt` encrypts the same way as iOS. Run it first.
2. `repack` clones the backup with `clonefile`, an APFS feature. The clone copies no data, so it takes seconds and almost no space. OUT must be on the same volume as the backup.
3. It changes only the targeted files and `Manifest.db`. An edited plist keeps its file key and its encoding, and `repack` updates the size that `Manifest.db` records for it. The edited files stay encrypted on disk.
4. It reopens OUT and checks each change. If any step fails, it deletes OUT, so you cannot restore a half-written backup.

### Detection rules

A detection rule knows where one kind of leftover hides and how to remove it. `detect` prints what a rule finds. `repack --detect` applies the fixes.

| Rule | What it removes |
|---|---|
| `mybloxx` (alias `myxxdev`) | The MYbloXX PAC proxy, the "supervised" flag it sets, and its tweak settings files. It follows [beer-psi's guide](https://gist.github.com/beer-psi/9bc6ea49bb3d7076990e46fe473c8a9a). It deletes the managed proxy file only if the file mentions MYbloXX, because a real device management profile can also write there. |

Each rule is one module in `src/detect/`. To add a rule, add a module and one `Rule` variant.

To find leftovers that no rule knows yet, search the decrypted contents:

```sh
ibt -b "$B" scan mybloxx myxxdev                 # plists print exact key paths for --edit
```

## Export a backup

Use this to keep your data as files that you can browse and back up: messages, photos, app data and settings.

The export is plaintext and holds all of your private data. Put it inside an encrypted vault. An encrypted ASIF image (Apple Sparse Image Format) works well. It is one file that grows as it fills. If a backup tool copies the vault incrementally, use a sparsebundle instead, so the tool copies only the parts that changed.

```sh
# Create once. macOS asks for the image password in a dialog.
diskutil image create blank --format ASIF --encrypt --fs APFS --size 500G \
  --volumeName ibt-vault "/Volumes/External/ibt-vault.asif"

diskutil image attach "/Volumes/External/ibt-vault.asif"   # mounts /Volumes/ibt-vault
ibt -b "$B" extract /Volumes/ibt-vault/<UDID>-<date>       # everything
diskutil eject /Volumes/ibt-vault
```

To browse the vault without changes, attach it with `--readOnly`. Then Finder cannot add `.DS_Store` files.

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

- A pattern with `*` or `?` is a glob over the whole `DOMAIN/PATH`. A pattern without them matches any part of the name.
- Several patterns and `--list` combine with "or".
- `--domain` and `--kind` must also match.

### What extract writes

`extract` writes each file to `OUT/<domain>/<path>` with its original date. It also writes `OUT/index.tsv`, which lists every entry with one of these statuses:

- `ok`: the file decrypted, and its size matches the manifest.
- `size-diff`: a live SQLite file changed after iOS recorded its size. The content is fine.
- `not-local`: an iCloud Drive file that was not on the device. The backup has no bytes for it.
- `fail`: the file did not decrypt.

Without `IBT_TMPDIR`, `extract` puts its temp folder in `OUT/.ibt-tmp/`, inside the vault.

## Back up and restore over USB

`ibt` talks to devices through the macOS USB service (usbmuxd). It uses the pairing that "Trust This Computer" made. It needs no Finder, no libimobiledevice and no access to `~/Library`, so it can write backups straight to an external drive.

```sh
ibt devices                                      # UDID, name, USB link speed
ibt devices --query                              # also iOS version, encryption, Find My
ibt backup /Volumes/External/backups             # writes /Volumes/External/backups/<UDID>
ibt restore /Volumes/External/backups/<UDID>.clean
```

If several devices are connected, add `--udid`. The error message lists the UDIDs.

`backup` makes only encrypted backups. It does not need the password, because the device keeps it. If encryption is off, `backup` stops. An unencrypted backup leaves out saved passwords, Wi-Fi networks, Health data, call history and website data. Turn encryption on in Finder, or pass `--allow-unencrypted`. When the backup ends, `backup` opens it with your password and runs `check-repack`. A wrong password fails here, before you erase anything.

If the backup folder already exists, the device updates it in place (an incremental backup). `backup` first clones the folder to `<UDID>.prev`. If the run succeeds, it deletes `.prev`. If the run fails, it puts `.prev` back. If a run is interrupted, `.prev` stays, and the next `backup` refuses to start until you check it. A failed first backup deletes its incomplete folder.

`restore` erases the device and loads the backup. It asks for the backup password, then asks you to type the device name. Find My must be off. It also tells the device to remove files that are not in the backup.

`backup` and `restore` are new and not fully tested on real devices yet. Until they are, use Finder for a device that you care about.

## Other commands

```sh
ibt -b "$B" info                                 # device, iOS version, entry count, domain types
```

## Known gaps

- Symlinks appear only in `index.tsv`. crabapple does not expose their targets.
- `repack` cannot rebuild a backup from an edited export. It works from the original backup and a list of changes.
- Only one detection rule exists so far.

## Credits

`ibt` stands on other people's work:

- [crabapple](https://github.com/ReagentX/crabapple) by Christopher Sardegna (ReagentX) reads and decrypts encrypted iOS backups. It is also the base of [imessage-exporter](https://github.com/ReagentX/imessage-exporter). `ibt` uses it for the keys, `Manifest.db` and file decryption.
- [idevice](https://github.com/jkcoxson/idevice) by Jackson Coxson talks to iOS devices in pure Rust. `ibt` uses it for the device list, lockdown, backup and restore over the macOS usbmuxd service.
- [libimobiledevice](https://libimobiledevice.org/) is the long-standing open-source implementation of these device protocols. Its `idevicebackup2` tool was the reference for how backup and restore work.
- [beer-psi's guide](https://gist.github.com/beer-psi/9bc6ea49bb3d7076990e46fe473c8a9a) found where MYbloXX hides its proxy settings. The `mybloxx` detection rule follows it.

Thank you.

## License

GPL-3.0-or-later, the same license as the `crabapple` library that `ibt` uses. See [LICENSE](LICENSE).
