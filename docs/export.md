# Extract a backup into an encrypted vault

An extract folder holds every file from a backup, decrypted: messages, photos, app data and settings. It is plaintext, so it goes into an encrypted disk image (the vault). Unmounted, the vault is just an encrypted file.

## 1. Pick an image format

| Format | Use it when |
|---|---|
| ASIF (`.asif`) | The vault is an archive that you rarely copy. It is one file, and it is faster. |
| Sparsebundle (`.sparsebundle`) | Time Machine or a cloud service backs up the vault. It is a folder of small parts, so a backup tool copies only the parts that changed. |

Both grow as they fill. The size you give is a limit, not a reservation. Make the limit about 1.5 × the backup size, so later extracts fit too.

## 2. Create the vault (once)

macOS asks for a new image password. Save it in your password manager. Without it, the vault cannot be opened.

```sh
# ASIF
diskutil image create blank --format ASIF --encrypt --fs APFS --size 500G \
  --volumeName ibt-vault "/Volumes/External/ibt-vault.asif"

# or sparsebundle
hdiutil create -type SPARSEBUNDLE -fs APFS -size 500g -encryption AES-256 \
  -volname ibt-vault "/Volumes/External/ibt-vault.sparsebundle"
```

## 3. Mount it and stop macOS indexing it

```sh
diskutil image attach "/Volumes/External/ibt-vault.asif"    # mounts /Volumes/ibt-vault
```

Spotlight indexes plaintext into its own database, and fsevents logs file names. Turn both off for the vault (once):

```sh
mdutil -i off /Volumes/ibt-vault
touch /Volumes/ibt-vault/.metadata_never_index
mkdir -p /Volumes/ibt-vault/.fseventsd && touch /Volumes/ibt-vault/.fseventsd/no_log
```

## 4. Keep secrets and temp files inside the vault

```sh
read -s p && printf '%s' "$p" > /Volumes/ibt-vault/.password && chmod 600 /Volumes/ibt-vault/.password
export IBT_PASSWORD_FILE=/Volumes/ibt-vault/.password      # backup password, stored encrypted
export IBT_TMPDIR=/Volumes/ibt-vault/.ibt-tmp              # decrypted Manifest.db stays in the vault
```

## 5. Extract

Use a new dated folder for each extract:

```sh
B="$HOME/Library/Application Support/MobileSync/Backup/<UDID>"
ibt -b "$B" extract "/Volumes/ibt-vault/<device>-$(date +%F)"
```

`extract` prints progress every 1000 entries. Our test extract of a 115 GB iPad backup on an external drive took about 20 minutes.

To extract only part of the backup, add patterns. See [List and pick files](reference.md#list-and-pick-files).

## 6. Check the result

The last line counts each status. Every entry is also in `index.tsv`:

```sh
O="/Volumes/ibt-vault/<device>-$(date +%F)"
cut -f1 "$O/index.tsv" | sort | uniq -c
grep '^fail' "$O/index.tsv"
```

| Status | Meaning |
|---|---|
| `ok` | The file decrypted, and its size matches the manifest. |
| `size-diff` | A live database changed after iOS recorded its size. The content is fine. |
| `not-local` | An iCloud Drive file that was only in the cloud. The backup has no bytes for it. Download it from iCloud Drive if you want it. |
| `fail` | The file did not decrypt. `extract` prints the reason. If it repeats, open an issue. |

To audit the extract folder for proxies, VPNs, profiles and root certificates, run `ibt -b "$O" audit`. It needs no password.

## 7. Browse without changing anything

Remount the vault read-only. Then Finder cannot add `.DS_Store` files.

```sh
diskutil eject /Volumes/ibt-vault
diskutil image attach --readOnly "/Volumes/External/ibt-vault.asif"
```

Some places to start:

| Data | Path in the extract folder (inside `files/`) |
|---|---|
| Messages | `HomeDomain/Library/SMS/sms.db`, attachments in `MediaDomain/Library/SMS` |
| Photos | `CameraRollDomain/Media/DCIM` |
| Notes | `AppDomainGroup-group.com.apple.notes` |
| An app's data | `AppDomain-<app id>` |

To read the app data without the raw databases, use `export`. It writes messages, notes and WhatsApp chats as web pages, contacts as vCard, calendars and reminders as iCalendar, and calls and voicemail as CSV. It copies voice memos with a CSV list, and Safari bookmarks and the Reading List as a bookmarks file that browsers import, and the Safari history as CSV. It writes Health samples, daily totals and workouts as CSV, and workout routes as GPX. It writes saved website passwords as a CSV file that password managers import. It copies photos and videos into year folders with a CSV list. Every export also writes JSON. Each run writes `OUT/index.html`, a start page that links to each export in OUT. [Uses and formats](reference.md#export-app-data).

To read messages as web pages, first check the size with `ibt -b "$O" export "$O/exports" messages --estimate`. It writes nothing.

Then run `ibt -b "$O" export "$O/exports" messages`. It needs no password. It writes one HTML page per conversation, with the attachments beside it, in `$O/exports/messages`. It does not change the extract.

`export` has no default: name the data or use `--all`, because exports can be very large. `--all` exports every type except `health`, `passwords` and `photos`. Health data can be millions of rows, passwords are plain text, and photos are often tens of GB, so name them to export them: `ibt -b "$O" export "$O/exports" health photos`. Run it before you remount read-only: OUT must be writable. See "Export app data" in [reference.md](reference.md).

## 8. Eject when done

```sh
diskutil eject /Volumes/ibt-vault
```

To free space later, delete old dated extract folders inside the vault. A sparsebundle may need `hdiutil compact` to give the space back to the drive.
