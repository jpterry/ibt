# Export: voice memos, Safari, index page, photos, and clone copies

Steps 4 to 7 of the export roadmap (see `AGENTS.md`). Branch `export-2`. The user said: keep working on this branch until the roadmap is done. The controller made the calls below from the user's roadmap notes and from the shape of a real backup (counts only).

## Why

- Voice memos and Safari bookmarks are personal data with no other easy way out of a backup.
- The index page gives one place to start in OUT.
- Photos are the largest data in a backup (one test backup: 34k files, 227 GB). The user wants them as an opt-in type.
- Exports from an extract copy tens of GB. On APFS, a clone takes no space and no time.

## Shared rules

Every new type follows the export rules already in place: `Exporter` trait, `--all`, the size estimate from `reads()`, JSON beside every file with `"version": 1`, byte-identical output from a backup and its extract, counts-only summary lines, docs in `docs/reference.md`.

## 1. Clone copies from an extract

- `Source::copy_to` for an extract folder first tries `apfs::clone(src, dest)`. If the clone fails (another volume, not APFS), it copies as today.
- After a clone, set the file mode to 0600, as a copy does.
- Output bytes do not change. Only speed and disk use change.
- Non-goal: clones from an encrypted backup (the bytes must be decrypted).

## 2. `voice-memos`

- Source: domain `AppDomainGroup-group.com.apple.VoiceMemos.shared`, database `Recordings/CloudRecordings.db`, table `ZCLOUDRECORDING`: `ZDATE` (Cocoa seconds), `ZDURATION` (seconds), `ZCUSTOMLABEL` (title), `ZPATH` (file name under `Recordings/`, `.m4a` or `.qta`), `ZEVICTIONDATE` (set when the audio is only in iCloud).
- Output: `voice-memos/<YYYY-MM-DD_HHMM>-<safe title>-<Z_PK>.<ext>`, `voice-memos/voice-memos.csv` with `date,title,duration_s,file`, `voice-memos/voice-memos.json` with `{version, voice_memos: [{date, title, duration_s, file}]}`. `file` is empty in the CSV and `null` in the JSON when the audio was not copied. Order by date, then `Z_PK`.
- Folder names are encrypted (`ZFOLDER.ZENCRYPTEDNAME`), so folders are not exported.
- Summary: `<n> voice memos (<x> missing, <y> failed)`.
- CLI value `voice-memos`.

## 3. `safari`

- Source: `HomeDomain/Library/Safari/Bookmarks.db`, table `bookmarks`: `id`, `parent`, `type` (0 bookmark, 1 folder), `special_id`, `title`, `url`, `order_index`, `deleted`, `hidden`, `read`, `added`.
- Skip rows with `deleted = 1`. Skip `hidden = 1` folders other than the special ones below.
- Tree: from the root (`id 0`). The special folders: `special_id 1` is the Favorites bar, `2` is the Bookmarks menu, `3` is the Reading List (`title com.apple.ReadingList`). Children in `order_index` order.
- Output:
  - `safari/bookmarks.html`: the Netscape bookmark file format (`<!DOCTYPE NETSCAPE-Bookmark-file-1>`, `<DL><DT><H3>`/`<DT><A HREF>`), so any browser can import it. The Reading List is a folder named `Reading List` in it. Titles and URLs are HTML-escaped.
  - `safari/bookmarks.json`: `{version, bookmarks: [<node>], reading_list: [{title, url, read}]}`, node `{title, url}` for a bookmark or `{title, children: [..]}` for a folder.
- Summary: `<n> bookmarks in <f> folders, <r> in the Reading List`.
- Non-goals: History, open tabs, iCloud tabs, passwords.

## 4. `OUT/index.html`

- After every `export` run, `export` rewrites `OUT/index.html` and `OUT/index.json` from all type folders present in OUT, not only from this run. It is the only file outside `OUT/<type>/` that `export` writes, and it replaces an older `OUT/index.html` only when that file is one `export` wrote (its first line has the marker comment `<!-- ibt export index -->`). Otherwise it leaves the file and prints a note.
- For each known type folder present: a link to its main file (`index.html` for messages, whatsapp and notes; the folder listing otherwise: the `.vcf`, `.csv`, `.ics`, `bookmarks.html` files are linked directly) and its counts, read from the type's JSON (for example the number of conversations and messages).
- `OUT/index.json`: `{version, exports: [{type, path, counts: {..}}]}`.
- If OUT is an extract folder, the index links only to the type folders, never into `files/`.

## 5. `photos`

- Opt-in: `--all` leaves it out. Name it: `export OUT photos`. The `--all` help and the docs say so, and the estimate for `--all` adds one line `photos     not in --all (<size>)` so the user sees the size.
- Source: `CameraRollDomain/Media/PhotoData/Photos.sqlite`, table `ZASSET`: `Z_PK`, `ZDIRECTORY`, `ZFILENAME`, `ZDATECREATED` (Cocoa seconds), `ZLATITUDE`, `ZLONGITUDE` (`-180` means none), `ZKIND` (0 photo, 1 video), `ZTRASHEDSTATE`, `ZHIDDEN`. `ZADDITIONALASSETATTRIBUTES` (`ZASSET` FK, `ZORIGINALFILENAME`, `ZTIMEZONEOFFSET`). Albums: `ZGENERICALBUM` (`Z_PK`, `ZTITLE`, `ZKIND`, `ZTRASHEDSTATE`) and the join table whose name matches `Z_<n>ASSETS` with columns `Z_<n>ALBUMS` and `Z_<m>ASSETS` (find it from `sqlite_master` and `pragma_table_info`, because `<n>` changes between iOS versions).
- File: `CameraRollDomain/Media/<ZDIRECTORY>/<ZFILENAME>`.
- Output: `photos/<YYYY>/<YYYY-MM-DD_HHMMSS>-<original file name or ZFILENAME>` (date in the photo's own time zone offset when known, else local), the bytes as they are (HEIC, MOV, JPG). A name clash gets `-<Z_PK>` before the extension. `photos/photos.csv`: `date,file,original_name,kind,latitude,longitude,albums,hidden`; `photos/photos.json`: `{version, photos: [{date, file, original_name, kind, latitude, longitude, albums: [..], hidden}]}`. `file` relative to `photos/`, `null`/empty when not copied. Trashed assets are skipped. Hidden assets are exported and marked.
- Each copied file gets its modified time set to the photo's date.
- Summary: `<n> photos, <v> videos (<x> missing, <y> failed), <t> trashed skipped`.
- Non-goals: edited versions (adjustments), Live Photo video halves, shared albums, iCloud-only originals (counted as missing), faces, memories.

## Left to the builder

- Fixtures for each type in `tests/e2e.rs`, built like `sms_db()`.
- Whether the index reads counts from each type's JSON or from a summary each exporter returns. The JSON is the default.
