# ibt command reference

This page lists every `ibt` command with its arguments and options. For guides, see the [reference](reference.md), [clean-restore.md](clean-restore.md) and [export.md](export.md).

## Synopsis

```
ibt [-b DIR] [--tmp DIR] COMMAND [ARGS] [OPTIONS]
ibt help [COMMAND]
ibt --version
```

| Command | What it does | Needs a device | Needs the password |
|---|---|---|---|
| [`info`](#info) | Prints device info and entry counts | no | yes, from a backup |
| [`ls`](#ls) | Lists entries | no | yes, from a backup |
| [`du`](#du) | Shows the size of each domain and folder | no | yes, from a backup |
| [`extract`](#extract) | Decrypts entries into a folder | no | yes |
| [`export`](#export) | Writes app data as plain files | no | yes, from a backup. `passwords` always needs it. |
| [`check-repack`](#check-repack) | Tests that ibt can rewrite the backup | no | yes |
| [`verify`](#verify) | Checks that the backup is complete | no | yes |
| [`scan`](#scan) | Searches decrypted file contents | no | yes, from a backup |
| [`audit`](#audit) | Reports settings that survive a restore | no | yes, from a backup |
| [`detect`](#detect) | Prints the fixes of detection rules | no | yes |
| [`repack`](#repack) | Writes a cleaned copy of the backup | no | yes |
| [`doctor`](#doctor) | Checks devices and a backup folder | optional | no |
| [`devices`](#devices) | Lists connected devices | yes | no |
| [`backup`](#backup) | Makes an encrypted backup over USB | yes | yes, for the check at the end |
| [`restore`](#restore) | Erases the device and restores a backup | yes | yes |

## Global options

Global options can go before or after the command name. `ibt -b "$B" verify` and `ibt verify -b "$B"` do the same thing.

A command that does not use an option refuses it, for example `devices does not take -b`. Its `--help` does not show the option. The environment variables do not cause this error.

| Option | Commands that take it |
|---|---|
| `-b` | `info`, `ls`, `du`, `extract`, `export`, `check-repack`, `verify`, `scan`, `audit`, `detect`, `repack` |
| `--tmp` | The same commands, and `backup` and `restore` |

`-b`, `--backup DIR`
: The backup folder. This is the folder named by the device UDID, the one that holds `Manifest.plist`. `info`, `ls`, `du`, `scan`, `audit` and `export` also take an extract folder. Default: the current folder. Environment variable: `IBT_BACKUP`.

`--tmp DIR`
: The folder for the decrypted copy of `Manifest.db`. Keep it inside the encrypted vault. Environment variable: `IBT_TMPDIR`. ibt refuses a folder in a backup or in the `files/` of an extract folder.

`-h`, `--help`
: Prints help. `ibt COMMAND --help` prints the help of one command.

`-V`, `--version`
: Prints the version.

## Environment

| Variable | Use |
|---|---|
| `IBT_BACKUP` | The backup folder, if `-b` is not given. |
| `IBT_TMPDIR` | The temp folder, if `--tmp` is not given. |
| `IBT_PASSWORD` | The backup password. |
| `IBT_PASSWORD_FILE` | A file that holds the backup password. ibt reads it if `IBT_PASSWORD` is not set. |
| `TZ` | The time zone for dates in exports. Default: the time zone of the Mac. |
| `RUST_LOG` | The log level. `RUST_LOG=idevice::services=debug` prints the device protocol messages. |

If neither password variable is set, ibt asks for the password. ibt never logs the password. It caps the top-level `idevice` log at `info`, because a restore request holds the password.

## Exit status

`0` when the command succeeds. `1` when it fails, and stderr gives the reason. `doctor` returns `1` when it finds an error. `verify` returns `1` when a file is missing. `export` returns `1` when one data type fails.

## Read a backup

### info

```
ibt info
```

Prints the device name, the iOS version, the encryption state, the entry count and the domain types.

### ls

```
ibt ls [PATTERN]... [--domain DOMAIN] [--kind KIND] [--list FILE] [-l]
```

Lists entries as `DOMAIN/PATH`, one per line. With no filter, it lists every entry. The output can go into `extract --list -`.

`PATTERN`
: A pattern with `*` or `?` is a glob over the whole `DOMAIN/PATH`. `*` also matches `/`. A pattern without them matches any part of the name. If you give several patterns, an entry must match one of them.

`--domain DOMAIN`
: The domain name, exact or a glob, for example `'AppDomain-*'`.

`--kind KIND`
: `file`, `dir` or `link`.

`--list FILE`
: A file of exact `DOMAIN/PATH` names, one per line. `-` reads stdin.

`-l`, `--long`
: Also shows the kind, the protection class and the size. See [Protection class](#protection-class).

Patterns and `--list` combine with "or". `--domain` and `--kind` must also match. If the filter selects nothing, `ls` fails with `no entries match`.

With `-l`, each line has this form:

```
file p3         4096 HomeDomain/Library/Preferences/com.apple.example.plist
```

#### Protection class

iOS gives each file a data protection class. The class tells when the device can read the file. `ls -l` shows it as `p` and a number.

| Class | iOS name | The device can read the file |
|---|---|---|
| `p1` | Complete | only while the device is unlocked |
| `p2` | Complete unless open | while it is unlocked, or while the file stays open |
| `p3` | Complete until first user authentication | after the first unlock since the device started |
| `p4` | None | always |
| other | | ibt shows the number that the backup records. |
| `p-` | | The class is not known. An extract folder does not record it in `index.tsv`. |

The class does not change what ibt can read. In an encrypted backup, the backup password unlocks the keys of classes 1 to 4.

The class matters for a restore. A device with a passcode refuses to write class 1 files, and the restore stops with error 208. This is why `restore` erases the device first.

```sh
ibt -b "$B" ls '*.plist' --domain HomeDomain
ibt -b "$B" ls -l 'HomeDomain/Library/SMS/sms.db*'
```

### du

```
ibt du [PATH]... [-d N] [--bytes]
```

Shows how much space each domain, folder and file uses. It sorts the list from biggest to smallest. The last line is the total. `du` reads only the file list. It decrypts no file contents, so it takes a few seconds.

`PATH`
: A domain or a `DOMAIN/folder` to start from. It must match whole names: `HomeDomain/Library/SMS` does not count `HomeDomain/Library/SMS2`. You can give several. Without PATH, `du` starts at the top of the backup.

`-d`, `--max-depth N`
: How many levels to show below each PATH. `-d0` shows only the total of each PATH. Without `-d`, `du` shows every level.

`--bytes`
: Prints whole bytes. Without it, `du` uses Finder units, as `export --estimate` does.

The sizes come from the manifest. A database that changed after iOS recorded its size can be a little off. If a PATH matches nothing, `du` fails with `no entries match: PATH`. If two PATHs overlap, the total counts the overlap twice, as macOS `du` does. A folder with no files shows `0`.

```sh
ibt -b "$B" du -d1                                  # one line per domain
ibt -b "$B" du HomeDomain -d1                       # the top folders in HomeDomain
ibt -b "$B" du HomeDomain/Library/SMS -d2           # two levels under that folder
ibt -b "$B" du CameraRollDomain AppDomain-net.whatsapp.WhatsApp -d0
```

### scan

```
ibt scan PATTERN... [--domain DOMAIN] [--max-size BYTES]
```

Decrypts each file in memory and searches its contents. It writes nothing to disk. The search ignores case and also finds UTF-16 text.

`PATTERN`
: The text to find. At least one is necessary. Any pattern can match. An empty pattern is not allowed.

`--domain DOMAIN`
: The domain name, exact or a glob, as in `ls`.

`--max-size BYTES`
: Skips files that are bigger than this. Default: `16777216` (16 MiB).

`scan` fails if `--domain` or `--max-size` leaves no files to search. A pattern that finds nothing is not an error.

A match in a plist prints `DOMAIN/PATH:KEY/PATH = value [fileID]`. You can give the part before ` = ` to `repack --edit`. This does not work if the key path contains `<data>`, which is a plist inside a data value. A match in another file prints `(binary match)`.

```sh
ibt -b "$B" scan mybloxx myxxdev
ibt -b "$B" scan proxy --domain 'Managed*'
```

### audit

```
ibt audit [--all]
```

Reports the settings and files that change how a device behaves and that survive a restore. It reads only. Each line names the `DOMAIN/PATH` to give to `repack --delete` or `--edit`. A key path follows a `:`.

`--all`
: Also lists every network service, app, domain and disabled service.

The areas are `proxy`, `vpn`, `netext`, `managed`, `profile`, `supervised`, `cert`, `keychain`, `jailbreak`, `launchd`, `orphan` and `cruft`. The [reference](reference.md#audit-a-backup) tells when each area gives a warning.

From an extract folder, `audit` needs no password. It runs the orphan check only if the folder has `Manifest.plist`.

## Copy data out

### extract

```
ibt extract OUT [PATTERN]... [--domain DOMAIN] [--kind KIND] [--list FILE]
```

Decrypts entries into `OUT/files/<domain>/<path>`. It also writes `OUT/index.tsv`, a decrypted `Manifest.db` and copies of the top-level plists. With no filter, it decrypts every entry. The filter is the same as in [`ls`](#ls).

Warning: the output is plaintext. Put OUT inside an encrypted disk image.

`OUT`
: The output folder. It must not be a backup folder or a folder in one.

If the filter selects nothing, `extract` fails with `no entries match` and writes nothing.

Each line of `index.tsv` has a status: `ok`, `size-diff`, `not-local` or `fail`. A later `extract` into the same OUT does not touch the export folders. Without `IBT_TMPDIR`, the temp folder is `OUT/.ibt-tmp/`.

```sh
ibt -b "$B" extract /Volumes/ibt-vault/<UDID>-<date>
ibt -b "$B" ls 'HomeDomain/Library/SMS/*' | ibt -b "$B" extract OUT --list -
```

### export

```
ibt export OUT DATA... [--estimate] [--deleted] [--app-logins]
ibt export OUT --all [--estimate]
```

Reads app databases and writes their data as files that open anywhere: vCard, iCalendar, HTML, CSV and GPX. Every type also writes JSON. `-b` can be a backup or an extract folder. Both give the same bytes.

Warning: the output is plaintext. Put OUT inside an encrypted disk image.

`OUT`
: The output folder. Each type gets `OUT/<data>`. OUT can be an extract folder or a folder in it, for example `X/exports`. It must not be a backup folder, a folder in a backup, or a folder in `files/`.

`DATA`
: One or more of `contacts`, `messages` (alias `sms`), `calendar`, `reminders`, `calls`, `voicemail`, `notes`, `whatsapp`, `voice-memos`, `safari`, `health`, `passwords` and `photos`.

`--all`
: Exports every type except `health`, `passwords` and `photos`. You cannot use it with a DATA name.

`--estimate`
: Prints the size estimate and stops. It writes nothing to OUT.

`--deleted`
: Also exports the photos in Recently Deleted, into `photos/deleted`. It needs `photos`.

`--app-logins`
: Also exports the logins that other apps keep. Notes then names the app. Some of these logins are tokens, not passwords. It needs `passwords`.

You must give DATA or `--all`. With neither, `export` stops before it asks for the password. `passwords` needs the backup password, also from an extract folder.

`export` prints a size estimate first. Then it prints one line of counts per type, and `done -> OUT`. If `OUT/<data>` exists, that type fails and the others still run. A type that fails removes its folder. After each run, `export` writes `OUT/index.html` and `OUT/index.json`. These list every type folder in OUT.

The [reference](reference.md#export-app-data) gives the files and fields of each type.

```sh
ibt -b "$B" export /Volumes/vault/apps --all --estimate
ibt -b "$B" export /Volumes/vault/apps contacts messages
ibt -b "$O" export "$O/exports" photos --deleted
```

## Check a backup

### check-repack

```
ibt check-repack
```

Alias: `roundtrip`. Decrypts `Manifest.db`, encrypts it again with the same key and compares the result with the original. The two must be the same, byte for byte. A match proves that the password is correct and that ibt can rewrite the backup. Run it before `repack`.

### verify

```
ibt verify
```

Checks that the backup is complete. Then it runs the `check-repack` test. It reads no file contents, so it takes seconds.

- `missing`: the manifest lists a file that is not on disk. `verify` fails. Do not restore this backup.
- `extra`: a file on disk is not in the manifest, for example a `.DS_Store`. `verify` gives a warning. Remove these files before a restore.

## Clean a backup

### detect

```
ibt detect RULE...
```

Runs detection rules and prints the fixes that `repack` would apply. It changes nothing. Each fix is a `plan: delete` or a `plan: set` line.

`RULE`
: At least one is necessary. The only rule now is `mybloxx` (alias `myxxdev`). It finds the MYbloXX ad blocker: its PAC proxy, the supervision flag it sets, and its tweak settings.

### repack

```
ibt repack OUT [--delete TARGET]... [--edit FILE:KEY[=VALUE]]... [--detect RULE]...
```

Writes a cleaned copy of the backup to OUT and verifies it. It never writes to the source backup.

`OUT`
: The new backup folder. It must be on the same APFS volume as the backup, because `repack` clones the backup.

`--delete TARGET`
: Deletes entries. You can give it more than once. `DOMAIN/FILE` deletes one file. `DOMAIN/DIR` deletes the folder and everything in it. `DOMAIN` deletes the whole domain.

`--edit FILE:KEY`
: Removes a key from a plist. You can give it more than once.

`--edit FILE:KEY=VALUE`
: Sets a key in a plist. `true` and `false` become booleans. A number becomes an integer. Any other value becomes a string. KEY is a path, for example `NetworkServices/<id>/Proxies`. `scan` prints these paths.

`--detect RULE`
: Also applies the fixes of a detection rule. You can give it more than once.

`repack` changes only the targets and `Manifest.db`. Then it opens OUT again and checks each change. If a step fails, it deletes OUT. To see what a target covers, run `ibt ls TARGET` first.

```sh
ibt -b "$B" repack "$B.clean" --detect mybloxx
ibt -b "$B" repack "$B.clean" --delete AppDomain-com.spotify.client
ibt -b "$B" repack "$B.clean" --edit 'DOMAIN/PATH:Key/Path=false'
```

## Work with a device

These commands use the USB service of macOS (usbmuxd) and the pairing from "Trust This Computer". They need no Finder.

Warning: `backup` and `restore` are not fully tested on real devices yet. Use Finder for a device that you care about.

### doctor

```
ibt doctor [PATH]
```

Checks the connected devices and a backup folder before you start. It finds the problems that make a backup, repack or restore fail or run slowly.

`PATH`
: The backup folder to check. If PATH does not exist, `doctor` checks its parent. Without PATH, `doctor` checks only the devices.

| Finding | Level |
|---|---|
| Find My is on | warning |
| Backup encryption is off | warning (`backup` asks for one on a terminal) |
| The link is Wi-Fi only, or USB 2 or slower | warning |
| Wi-Fi backups are off | note |
| Free space is less than the device data + 10% | warning |
| ibt cannot read the folder (give Terminal Full Disk Access) | error |
| The folder is not on APFS, or a test clone fails | error |

`doctor` fails if it finds an error. Warnings do not make it fail.

### devices

```
ibt devices [--query]
```

Lists the connected devices with their UDID, name and USB link speed.

`--query`
: Also reads the iOS version, the encryption state, Find My, whether the device is locked, the setup state and whether Wi-Fi backups are on.

### backup

```
ibt backup ROOT [--udid UDID] [--wifi] [--no-verify]
```

Makes an encrypted backup into `ROOT/<UDID>/`. The first backup is full. After that, the device sends only the files that changed.

`backup` uses USB when the cable is in, else Wi-Fi. If necessary, it pairs with the device and turns on backup encryption, for which it asks for a new password twice. Without a terminal, it stops when encryption is off. iOS asks for the passcode on the device before each backup.

At the end, `backup` opens the new backup with the password and runs `verify`. It takes the password from `IBT_PASSWORD` or `IBT_PASSWORD_FILE`, else from a prompt. If neither variable is set and there is no terminal, for example in a script, `backup` skips this check and prints a note.

After a USB backup with Wi-Fi backups off, `backup` asks if you want to turn them on (terminal only).

`ROOT`
: The folder that holds the backup folders.

`--tmp DIR`
: The temp folder for the check at the end. See [Global options](#global-options).

`--udid UDID`
: The device to back up. It is necessary if more than one device is connected. The error message lists the UDIDs.

`--wifi`
: Back up over Wi-Fi, also when the cable is in. Wi-Fi backups must be on. `backup` offers to turn them on.

`--no-verify`
: Skip the check at the end. `backup` then does not ask for the backup password, except to set a new one when encryption is off. Run `ibt -b DIR verify` later to check the backup.

If a run fails or you press Ctrl-C, `backup` puts the previous backup back. If the Mac crashes, the previous backup stays in `<UDID>.prev`, and the next `backup` does not start until you check it. See [If a backup stops](reference.md#if-a-backup-stops).

### restore

```
ibt restore DIR [--udid UDID]
```

Warning: `restore` erases the device.

Restores a backup folder onto the device. It refuses a backup that the device did not finish. It asks for the backup password and runs `verify` before it touches the device. Then it asks you to type the device name. Find My must be off.

`DIR`
: The backup folder to restore.

`--tmp DIR`
: The temp folder for the check before the restore. See [Global options](#global-options).

`--udid UDID`
: The device to restore. It is necessary if more than one device is connected.

The steps:

1. `restore` erases the device, because iOS refuses a restore to a device with a passcode (error 208). If the device already waits in Setup, `restore` skips this step.
2. It waits for the device to start in Setup. Then it pairs with the device again.
3. It sends the app list and the backup, and removes files that are not in the backup. The device restarts.

After the restore, sign in to Media & Purchases in Settings. iOS does not download your apps until you do.
