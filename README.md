# ibt: iOS backup tools

Edit, export and restore encrypted iPhone and iPad backups on a Mac.

- Clean a backup: remove files and settings that survive every restore, such as old jailbreak proxies. Then restore the clean copy.
- Extract a backup: decrypt your messages, photos and app data into normal files.
- Export app data: turn messages, contacts, calendars, reminders, calls, voicemail, notes, WhatsApp chats, voice memos, Safari bookmarks and history, Health data and workouts, saved website passwords, and photos into normal files. They open in a browser, a spreadsheet or another app. Every export also writes JSON, and `OUT/index.html` links them all.
- Back up over USB or Wi-Fi, and restore over USB. `ibt` writes backups straight to an external drive, without Finder.

`ibt` never changes a source backup. Copies are APFS clones, so they take seconds and almost no disk space.

> [!WARNING]
> **No warranty.** `ibt` is provided as is, without warranty of any kind (see sections 15 and 16 of the [license](LICENSE)). You use it at your own risk. You are responsible for your data and your accounts.
>
> **Before you restore a device, secure your sign-ins.** Back up your authenticator apps, and keep the recovery codes for every account that uses two-factor authentication. Keys in the Secure Enclave never leave the device, so no backup contains them. Some apps also mark their data as device-only. Expect to set these up again after a restore.

## Install

macOS only (Apple silicon and Intel).

```sh
base=https://github.com/jpterry/ibt/releases/latest/download
curl -LO "$base/ibt-macos-universal.tar.gz" -LO "$base/ibt-macos-universal.tar.gz.sha256"
shasum -a 256 -c ibt-macos-universal.tar.gz.sha256
tar -xzf ibt-macos-universal.tar.gz
xattr -d com.apple.quarantine ibt 2>/dev/null   # the binary is not notarized
```

Or build from source: `cargo install --path .`

## Usage

```sh
read -s IBT_PASSWORD && export IBT_PASSWORD      # backup password, asked once
B="$HOME/Library/Application Support/MobileSync/Backup/<UDID>"

ibt doctor "$B"                                  # check device and disk before you start
```

Commands that read a backup take `-b DIR`, before or after the command name. To skip `-b`, run `export IBT_BACKUP="$B"`, or `cd` into the backup folder.

Clean a backup:

```sh
ibt -b "$B" audit                                # list proxies, VPNs, profiles, root certificates, jailbreak traces
ibt -b "$B" detect mybloxx                       # find known leftovers
ibt -b "$B" repack "$B.clean" --detect mybloxx   # write a clean, verified copy
ibt -b "$B" repack "$B.clean" --delete AppDomain-com.example.app   # or remove anything by hand
```

Extract a backup into an encrypted disk image, because the output is plaintext ([guide](docs/export.md)):

```sh
ibt -b "$B" ls '*.plist' --domain HomeDomain     # list without extracting
ibt -b "$B" extract /Volumes/vault/out           # everything, or add patterns to pick files
```

`extract` copies the raw files out of the backup. `export` turns app data into formats that other apps open. Some uses of `export`:

- Keep your messages and notes as web pages before you erase, sell or lose a phone.
- Move contacts (vCard) and calendars (iCalendar) to another phone or app.
- Open your call history in a spreadsheet.
- Keep your voicemail audio.
- Copy your photos and videos out with their real dates. `--all` leaves photos out: name `photos`.
- Export your Health samples, daily totals and workout routes. `--all` leaves health out: name `health`.
- Export your saved website passwords as a CSV file that Apple Passwords, 1Password and Bitwarden import. It is plain text. `--all` leaves passwords out: name `passwords`. iCloud Keychain passwords are not in a backup.
- Read the data in an old backup of a phone that you no longer have.

Exports can be very large, so check the size first. `export` needs DATA or `--all`: with neither, it stops with an error. [Details](docs/reference.md#export-app-data).

```sh
ibt -b "$B" export /Volumes/vault/apps --all --estimate   # size first, writes nothing
ibt -b "$B" export /Volumes/vault/apps --all     # every data type the backup has, except health, passwords and photos
ibt -b "$B" export /Volumes/vault/apps health    # Health samples, daily totals, workouts and routes
ibt -b "$B" export /Volumes/vault/apps passwords # saved website passwords, plain text
ibt -b "$B" export /Volumes/vault/apps passwords --app-logins  # also the logins that other apps keep
ibt -b "$B" export /Volumes/vault/apps photos    # photos and videos, often tens of GB
ibt -b "$B" export /Volumes/vault/apps photos --deleted  # also Recently Deleted, in photos/deleted
ibt -b "$B" export /Volumes/vault/apps contacts  # only contacts
ibt -b /Volumes/vault/out export /Volumes/vault/out/exports --all   # from an extract folder, beside it
```

Back up and restore ([details](docs/reference.md#back-up-and-restore)):

```sh
ibt devices                                      # connected devices and link speed
ibt backup /Volumes/External/backups             # encrypted; after the first one, only changed files
ibt backup /Volumes/External/backups --wifi      # over Wi-Fi, also when the cable is in
ibt restore /Volumes/External/backups/<UDID>.clean   # erases the device first
```

Use the cable for the first backup. `ibt` then offers to turn on Wi-Fi backups. If a backup stops halfway, `ibt` puts the previous one back.

`ibt backup` was tested on one iPhone (iOS 27.2.1), over USB and Wi-Fi. `ibt restore` is not tested on a real device yet. Until it is, restore with Finder if you care about the device.

## Docs

- [Clean a device and restore it](docs/clean-restore.md): the full walkthrough, with Finder or with `ibt`.
- [Extract into an encrypted vault](docs/export.md): set up the disk image, extract, check and browse.
- [Export app data](docs/reference.md#export-app-data): what each data type writes, and how to open it.
- [Command reference](docs/commands.md): every command, argument and option, in one place.
- [Reference](docs/reference.md): every command and option, the vault, passwords, detection rules and how `repack` works.

## Credits

Built on [crabapple](https://github.com/ReagentX/crabapple) by Christopher Sardegna and [idevice](https://github.com/jkcoxson/idevice) by Jackson Coxson, with [libimobiledevice](https://libimobiledevice.org/) as the protocol reference. The `mybloxx` rule follows [beer-psi's guide](https://gist.github.com/beer-psi/9bc6ea49bb3d7076990e46fe473c8a9a). Thank you.

## License

GPL-3.0-or-later, the same as crabapple. See [LICENSE](LICENSE).
