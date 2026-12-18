# Backup UX: pairing, Wi-Fi, incremental

## Intent

`ibt backup ROOT` is one straightforward command. It pairs if needed, picks the link, says what it did and what to do next. The user then shows on a real device that a second backup is incremental, over USB and over Wi-Fi.

## Goals

- An untrusted device: ibt asks for trust and waits. No Finder.
- Link choice: USB when the cable is in, else Wi-Fi. `--wifi` forces Wi-Fi.
- ibt prints the link it uses (USB speed or Wi-Fi).
- After the run, ibt prints `full` or `incremental`, and the bytes received.
- Wi-Fi sync off: after a USB backup, ibt asks `Turn on Wi-Fi backups? [y/N]` (terminal only).
- Every error says what to do next.

## Non-goals

- No change to where backups go: `ROOT/<UDID>/`, as now (user picked A).
- No auto-turning on encryption.
- No automated device tests. The user runs the device checks.

## Anti-goals

- ibt changes no device setting without a yes from the user.
- A failed run never loses the last good backup (the `.prev` clone stays as is).

## Constraints

- `idevice` crate only. Pairing: `LockdownClient::pair`, saved with `UsbmuxdConnection::save_pair_record`, as `restore` does (`src/device.rs:289`). Wi-Fi sync: lockdown `set_value("EnableWifiConnections", true, "com.apple.mobile.wireless_lockdown")`.
- Do not touch a device while the user runs a restore.

## Approaches

1. Auto link only: unplug to use Wi-Fi. Fewest flags. Cannot force Wi-Fi with the cable in.
2. Auto link plus `--wifi`. **Picked by the user.** Lets a Wi-Fi run happen with the cable in.

## Design

- `provider(udid, wifi)`: with `wifi`, keep only network entries. If none, error: "not on Wi-Fi. Turn on Wi-Fi backups over USB first (ibt backup asks), and keep the device unlocked on the same network."
- `ensure_paired(provider)`: try `start_session`. On a missing or rejected pair record, print "Unlock the device and tap Trust", call `pair` (it waits for the tap), save the record.
- Before the run: print `link: USB 3, 5000 Mb/s` or `link: Wi-Fi`, and `previous backup: yes/no`.
- After the run: read `Status.plist` `IsFullBackup`. Print `full backup, 12.3 GB received` or `incremental backup, 85 MB received`. Bytes come from the progress delegate.
- After a USB run with Wi-Fi sync off, ask on a terminal. Not a terminal: print the hint only.
- Docs: `docs/reference.md` backup section; README one line.

## Tests

TDD for pure logic: link filter and order, the summary line from `Status.plist` and byte count, the prompt choice (terminal, Wi-Fi state, link).

Device checks, run by the user:

1. `ibt backup ROOT` over USB on a new ROOT: `full`.
2. Again: `incremental`, far fewer bytes.
3. Accept the Wi-Fi prompt. `ibt backup ROOT --wifi` with the cable in: `link: Wi-Fi`, `incremental`.
4. Unplug. `ibt backup ROOT`: `link: Wi-Fi`, `incremental`.
5. `ibt -b ROOT/<UDID> verify` passes after each run.

## Left to the builder

Exact message wording, the pair-error match, where the prompt code sits.
