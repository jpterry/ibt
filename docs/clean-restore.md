# Clean a device with an edited backup

Remove leftovers that survive restores (for example the MYbloXX PAC proxy): back up, delete the junk from the backup, erase the device, and restore the edited backup.

There are two ways to do this:

- **Path A, Finder.** Apple's own tools do the backup and restore. Tested.
- **Path B, ibt only.** `ibt` does the backup and restore over USB, with no Finder and no `~/Library` access. Not tested on a real restore yet.

Both use the same `ibt detect` / `ibt repack` step in the middle.

## Before you start

- A Mac, a cable, and the device's passcode.
- Your Apple ID password, to turn Find My off and on again.
- An external APFS drive with free space of about 1.2 × the device's used storage. The repacked copy is an APFS clone, so it costs almost no extra space. It must be on the same drive as the backup.
- The device must run the same iOS version as the backup, or newer.
- `ibt` on your PATH:
  ```sh
  cargo install --path /Users/john/Projects/ios-backup-tools
  ```
- Optional: a vault for plaintext temp files (see the README).
  ```sh
  diskutil image attach "/Volumes/External/ibt-scratch/ibt-vault.asif"
  export IBT_TMPDIR=/Volumes/ibt-vault/.ibt-tmp
  ```

Set these once per shell. Adjust them to your drive:

```sh
EXT="/Volumes/External/ibt-scratch"
UDID=<your-device-udid>              # `ibt devices` prints it
```

## Path A: Finder

### A0. Make Finder back up to the external drive (once)

Finder always writes to `~/Library/Application Support/MobileSync/Backup`. Replace that folder with a symlink to the external drive.

1. Give Terminal Full Disk Access: System Settings → Privacy & Security → Full Disk Access → add Terminal. Quit and reopen Terminal.
2. Close any Finder window that shows the device.
3. Run:
   ```sh
   cd ~/Library/Application\ Support/MobileSync
   mv Backup Backup.local            # keeps existing backups
   ln -s "$EXT" Backup
   ```
4. Optional: remove Full Disk Access from Terminal again.

To undo: `rm Backup && mv Backup.local Backup`.

While the symlink exists, Finder backups fail if the drive is not mounted. That is expected.

### A1. Turn off Find My

On the device: Settings → [your name] → Find My → Find My iPhone → Off. Enter your Apple ID password.

This also turns off Activation Lock. Finder refuses to restore while it is on, and an erase with it on would ask for your Apple ID during setup.

### A2. Make an encrypted backup

1. Connect the device. In Finder, select it in the sidebar.
2. General → "Back up all of the data on your iPhone to this Mac".
3. Tick **Encrypt local backup** and set a password. Save it in your password manager.
4. Click **Back Up Now** and wait until it finishes.

The backup is now in `$EXT/$UDID`.

If you forgot an old backup password: on the device, use Settings → General → Transfer or Reset → Reset → **Reset All Settings**. This clears the backup password but keeps your data.

### A3. Detect and repack

```sh
ibt -b "$EXT/$UDID" detect mybloxx                         # read-only report
ibt -b "$EXT/$UDID" repack "$EXT/$UDID.clean" --detect mybloxx
```

`repack` prints each change, then reopens the copy and checks it. Stop here if it reports an error.

### A4. Swap the folders

Finder finds a backup by its folder name, so the clean copy must use the UDID as its name. Both renames are on the same drive, so they are instant.

```sh
mv "$EXT/$UDID"       "$EXT/$UDID.orig"
mv "$EXT/$UDID.clean" "$EXT/$UDID"
```

To roll back, swap the names again.

### A5. Erase the device

Settings → General → Transfer or Reset iPhone → **Erase All Content and Settings**.

Do not skip this step. A restore may not delete files that exist on the device but not in the backup. The junk is exactly such a file.

### A6. Restore

1. When the device shows "Hello", connect it to the Mac.
2. In Finder, select the device → **Restore from this backup** → pick the backup with today's date → enter the backup password.
3. Keep the device connected until it reboots and shows the Home Screen. Apps then download again over Wi-Fi.

### A7. Check, then turn Find My on again

1. Turn off Wi-Fi. Load a website over cellular.
2. Turn on Wi-Fi. If you changed DNS by hand (for example to point at a workaround server), set it back: Settings → Wi-Fi → (i) → Configure DNS → Automatic.
3. Check Settings → General → VPN & Device Management. It should list nothing unexpected.
4. Check that Settings does not say "This iPhone is supervised".
5. Turn Find My on again: Settings → [your name] → Find My → Find My iPhone → On.

### A8. Stop the junk from coming back

Old iCloud backups still contain the junk. A future "Restore from iCloud Backup" would bring it back.

1. Settings → [your name] → iCloud → Manage Account Storage → Backups.
2. Delete the old backups of this device.
3. Settings → [your name] → iCloud → iCloud Backup → **Back Up Now**.

Keep `$EXT/$UDID.orig` until you have used the device for a few days. It shares most of its blocks with the clean copy, so it costs little space.

## Path B: ibt only (no Finder)

`ibt` talks to the device through macOS's own USB service (`/var/run/usbmuxd`) and uses the existing "Trust This Computer" pairing. It needs no symlink and no Full Disk Access. It writes the backup straight to the external drive.

Not yet tested on a real restore. Use Path A for the device you care about until it is.

```sh
ibt devices --query                       # B0: name, iOS, encryption, Find My state
```

- **B1.** Turn off Find My on the device (same as A1). Run `ibt devices --query` again. It should show `Find My on: Some(false)`.
- **B2.** Back up:
  ```sh
  ibt backup "$EXT"                       # writes $EXT/$UDID
  ibt backup "$EXT" --set-password        # only if encryption is off; prompts for a new password
  ```
- **B3.** Detect and repack (same as A3).
- **B4.** No swap is needed. `restore` takes any folder name.
- **B5.** Erase the device (same as A5). Then go through setup until the device asks how to transfer data, and connect it. Or skip the erase: `restore` asks the device to remove items that are not in the backup. Erasing is still the safer choice.
- **B6.** Restore:
  ```sh
  ibt restore "$EXT/$UDID.clean"          # asks for the backup password, then for the device name
  ```
  The device reboots when it finishes. Keep it plugged in.
- **B7, B8.** Same as A7 and A8.
