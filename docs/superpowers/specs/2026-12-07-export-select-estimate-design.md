# Export: `--all`, size estimate, one exporter shape

Step 1 of the export roadmap (see `AGENTS.md`). Steps 2 and 3, JSON output and WhatsApp, build on this.

## Why

- Exports can be very large. Messages alone can be 76 GB. An export with no DATA must not start all of that by accident.
- The user wants to see the size before the export writes anything. The estimate must not decrypt files only to measure them.
- The exporters must be easy to move into a separate crate later.

## Goals

- `export OUT` with no DATA and no `--all` is an error. The message names the types and `--all`.
- `--all` selects every type. Later, it selects every type except opt-in types such as `photos`. `--all` with DATA is a usage error.
- Before it writes, `export` prints one line per selected type with its estimated size, and a total.
- `--estimate` prints the estimate and stops. It writes nothing, and OUT is optional with it.
- Every exporter has the same shape.

## Non-goals

- No new crate now.
- No exact size. No decrypt to measure.
- No change to what any exporter writes.

## Approaches

- Size, picked: **from folders.** Each exporter names the DOMAIN/PATH prefixes it reads. The estimate is the sum of the sizes of the files under them, from the entry list (Manifest.db `Size` for a backup, `index.tsv` `size` for an extract). It needs only the decrypted Manifest.db, which every command opens anyway. It can be a little high, because an export can skip files.
- Size, not picked: exact, from each database. It needs a decrypt of each database, sms.db included. That is slow, and the user ruled out a decrypt only to measure.
- Shape, picked: **one shared exporter shape in this crate.**
- Shape, not picked: a separate crate now. It moves `Source` too, and nothing needs it yet.

## Design

- A trait in `src/export/mod.rs`. Each data module implements it:
  - `name()`: the CLI value and the folder under OUT.
  - `db()`: the DOMAIN/PATH of its database. `export` uses it to refuse a backup with nothing to export.
  - `reads()`: the DOMAIN/PATH prefixes the estimate adds up. A prefix also matches `-wal` and `-shm` files.
  - `export(src, out, ctx)`: writes the files and returns the summary line.
  - `Data` maps each value to its exporter. `run` uses only the trait.
- Prefixes:
  - contacts: `AddressBook.sqlitedb`, `AddressBookImages.sqlitedb`
  - messages: `sms.db`, `MediaDomain/Library/SMS/Attachments/`
  - calendar: `Calendar.sqlitedb`
  - calls: `CallHistory.storedata`
  - voicemail: `HomeDomain/Library/Voicemail/`
  - notes: the whole `AppDomainGroup-group.com.apple.notes` domain
- Output, on stderr like the summaries:
  ```
  estimate (read from the backup list, can be a little high):
    contacts    140 MB
    messages    76.0 GB
    calls       not in this backup
    total       76.2 GB
  ```
  Units are decimal: kB, MB, GB, with one decimal place from GB up.
- With `--estimate`, the backup and OUT checks still run when OUT is given. It makes no OUT folder. Its temp folder, for the decrypted Manifest.db, goes in `--tmp` or the system temp folder, as for `ls`.

## Left to the builder

- Trait and method names, and the exact type of the shared context (today it is `Names`).
- Where the size formatting function goes.
- Docs: `docs/reference.md`, `docs/export.md` and `README.md` show `--all` and `--estimate`.
