# Clean a device with an edited backup

Some leftovers survive a restore. The MYbloXX PAC proxy is one example. To remove them, back up the device, delete the junk from the backup, erase the device, and restore the edited backup.

You can do this in two ways:

- Path A: Finder or Apple Configurator makes the backup and does the restore.
- Path B: `ibt` makes the backup and does the restore over USB. It needs no Finder and no access to `~/Library`. Nobody tested it on a real restore yet.

`ibt` only reads the source backup. `repack` writes a new folder next to it. So you can work directly in Finder's backup folder.

Both paths use the same `ibt detect` and `ibt repack` step in the middle.

## Before you start

- A Mac, a cable, and the device's passcode.
- Your Apple ID password, to turn Find My off and on again.
- Free space for one backup: about 1.2 × the device's used storage. The repacked copy must be on the same APFS volume as the backup. Then it is an APFS clone and uses almost no extra space.
- The device must run the same iOS version as the backup, or a newer one.
- `ibt` on your PATH. Download a release (see the [README](../README.md)), or build it from a clone of this repo:
  ```sh
  cargo install --path .
  ```
- You do not need a vault for this guide. `ibt` keeps the edited files encrypted on disk. Only `Manifest.db`, the backup index, goes to a temp file while a command runs. To keep it off the system disk, set `IBT_TMPDIR` to a folder on an encrypted volume.

### Backup password

Every command that opens a backup needs the backup password. `restore` needs it too. `ibt` reads it from the first source that is set:

1. `IBT_PASSWORD`, an environment variable.
2. `IBT_PASSWORD_FILE`, the path of a file that holds the password.
3. A prompt.

Set it once per shell, so that each command does not ask again. Type it with `read -s`, so that it does not go into your shell history:

```sh
read -s IBT_PASSWORD && export IBT_PASSWORD
```

Or keep it in a file on an encrypted volume, for example the vault:

```sh
export IBT_PASSWORD_FILE=/Volumes/ibt-vault/.password
```

### Folders

Set these variables once per shell. `BK` is the folder that holds the backup (see A0):

```sh
BK="$HOME/Library/Application Support/MobileSync/Backup"   # or your external folder
UDID=<your-device-udid>                                      # `ibt devices` prints it
```

## Path A: Finder or Apple Configurator

Apple Configurator uses the same backup folder as Finder. Where the steps below name a Finder button, use the Configurator menu instead: **Actions → Back Up** and **Actions → Restore from Backup**.

### A0. Choose where the backup lives

Finder always writes backups to `~/Library/Application Support/MobileSync/Backup`. Terminal needs Full Disk Access to read that folder: System Settings → Privacy & Security → Full Disk Access → add Terminal. Quit and reopen Terminal.

Option 1: keep the backup in Finder's folder. Use this option if the Mac's disk has room for one backup.

- The Mac's disk is APFS, so the repacked copy costs almost no space.
- Turn off automatic sync for the device in Finder while you work. Finder must not write to the backup folder during the steps.
- Is this backup your only real backup of the device? Then keep the original folder until the restored device works. A4 moves it aside, and A8 removes it.

Option 2: keep the backup on an external APFS drive. Use this option if the Mac's disk is too small. Replace Finder's folder with a symlink to the drive:

1. Close any Finder window that shows the device.
2. Run:
   ```sh
   cd ~/Library/Application\ Support/MobileSync
   mv Backup Backup.local            # keeps existing backups
   ln -s "/Volumes/External/ibt-scratch" Backup
   ```

To undo the symlink: `rm Backup && mv Backup.local Backup`. While the symlink exists, a Finder backup fails if the drive is not mounted.

When you finish all steps, you can remove Full Disk Access from Terminal again.

### A1. Turn off Find My

On the device: Settings → [your name] → Find My → Find My iPhone → Off. Enter your Apple ID password.

This step also turns off Activation Lock. Finder does not restore a device while Find My is on. If you erase the device with Find My on, setup asks for your Apple ID.

### A2. Make an encrypted backup

1. Connect the device. In Finder, select it in the sidebar.
2. General → "Back up all of the data on your iPhone to this Mac".
3. Tick **Encrypt local backup** and set a password. Save it in your password manager.
4. Click **Back Up Now** and wait until it finishes.

The backup is now in `"$BK/$UDID"`.

If you forgot an old backup password, go to Settings → General → Transfer or Reset → Reset → **Reset All Settings** on the device. This clears the backup password and keeps your data.

### A3. Detect and repack

```sh
ibt -b "$BK/$UDID" verify                                 # backup complete, password right, ibt can rewrite it
ibt -b "$BK/$UDID" detect mybloxx                         # read-only report
ibt -b "$BK/$UDID" repack "$BK/$UDID.clean" --detect mybloxx
```

`repack` prints each change. Then it reopens the copy and checks it. If it reports an error, stop here.

### A4. Swap the folders

Finder finds a backup by its folder name. So the clean copy must use the UDID as its name. Move the original aside first. Both folders are on the same volume, so the renames are instant.

```sh
mv "$BK/$UDID"       "$BK/$UDID.orig"
mv "$BK/$UDID.clean" "$BK/$UDID"
```

To roll back, swap the names again.

### A5. Erase the device

Settings → General → Transfer or Reset iPhone → **Erase All Content and Settings**.

Do not skip this step. A restore may keep a file that is on the device but not in the backup. The junk is that kind of file.

### A6. Restore

1. When the device shows "Hello", connect it to the Mac.
2. In Finder, select the device → **Restore from this backup** → pick the backup with today's date → enter the backup password.
3. Keep the device connected until it reboots and shows the Home Screen. Then the apps download again over Wi-Fi.

### A7. Check, then turn Find My on again

1. Turn off Wi-Fi. Load a website over cellular.
2. Turn on Wi-Fi. If you changed DNS by hand, set it back to Automatic: Settings → Wi-Fi → (i) → Configure DNS → Automatic. An example is DNS that points at a workaround server.
3. Check Settings → General → VPN & Device Management. It should list nothing unexpected.
4. Check that Settings does not say "This iPhone is supervised".
5. Turn Find My on again: Settings → [your name] → Find My → Find My iPhone → On.

### A8. Stop the junk from coming back

Old iCloud backups still contain the junk. A later "Restore from iCloud Backup" can bring it back.

1. Settings → [your name] → iCloud → Manage Account Storage → Backups.
2. Delete the old backups of this device.
3. Settings → [your name] → iCloud → iCloud Backup → **Back Up Now**.

Remove the original backup when the restored device works well:

```sh
rm -rf "$BK/$UDID.orig"
```

Until then, it shares most of its blocks with the clean copy, so it uses little space. If you need it again, swap the folder names back.

## Path B: ibt only (no Finder)

`ibt` talks to the device through the macOS USB service (`/var/run/usbmuxd`). It uses the pairing that "Trust This Computer" made. It needs no symlink and no Full Disk Access. It writes the backup straight to the external drive.

`ibt backup` was tested on one iPhone (iOS 27.2.1). Nobody tested this path on a real restore yet. Until someone does, use Path A for a device that you care about.

```sh
ibt doctor "$BK"                          # B0: Find My, encryption, link speed, APFS, clones, free space
```

- B1. Turn off Find My on the device (same as A1). Run `ibt doctor "$BK"` again. It must show "Find My is off".
- B2. Back up:
  ```sh
  ibt backup "$BK"                        # writes $BK/$UDID
  ```
  Use the cable for the first backup. If the device does not trust this Mac, tap Trust. When the device asks for its passcode, enter it within about a minute.

  If backup encryption is off, `backup` asks for a new backup password twice and sets it. Keep that password. You need it to restore. Without encryption, a backup leaves out saved passwords, Wi-Fi networks, Health data and more.

  If you used the device after this backup, run `backup` again before B3. The device then sends only what changed. See [Back up and restore](reference.md#back-up-and-restore) for Wi-Fi and for a backup that stops.

  When the backup finishes, `ibt` opens it with your password and runs `verify`. A wrong password or a missing file fails here, before you erase anything.
- B3. Detect and repack (same as A3).
- B4. You do not need to swap folders. `restore` accepts any folder name.
- B5. You do not need to erase the device yourself. `restore` erases it first, as Finder does.
- B6. Restore:
  ```sh
  ibt restore "$BK/$UDID.clean"          # asks for the backup password, then for the device name
  ```
  `restore` runs `verify` on the backup first. A wrong password or a missing file stops it before the erase. Then it erases the device, waits until it restarts in Setup, and sends the backup. The device reboots when it finishes. Keep it plugged in.

  After the reboot, sign in to **Settings → [your name] → Media & Purchases**. Until you do, iOS does not download your apps. If apps still do not download, get them from **App Store → account picture → Purchased → Not on this iPhone**. Each app gets its restored data when it installs.
- B7 and B8. Do the same as in A7 and A8.
