//! Talk to a connected device through macOS's own usbmuxd. No external tools needed.
//! Backup/restore use the same mobilebackup2 protocol Finder uses.

use std::{
    io::{IsTerminal, Read, Write},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use idevice::{
    IdeviceError, IdeviceService,
    lockdown::LockdownClient,
    mobilebackup2::{
        BackupDelegate, BackupProgress, DirEntryInfo, FsBackupDelegate, MobileBackup2Client, RestoreOptions,
    },
    provider::{IdeviceProvider, UsbmuxdProvider},
    usbmuxd::{UsbmuxdAddr, UsbmuxdConnection, UsbmuxdDevice},
};
use plist::Value;

/// List devices. With `query`, also read backup-relevant state over lockdown.
pub async fn devices(query: bool) -> Result<()> {
    let mut mux = UsbmuxdConnection::default().await.context("connect usbmuxd")?;
    let devs = mux.get_devices().await?;
    if devs.is_empty() {
        println!("no devices");
    }
    let speeds = link_speeds().unwrap_or_default();
    for d in devs {
        let provider = d.to_provider(UsbmuxdAddr::default(), "ibt");
        let speed = speeds.get(&d.device_id).map_or(String::new(), |bps| format!(" {}", speed_label(*bps)));
        // DeviceName needs no paired session. A busy or locked device just shows "?".
        let name = match LockdownClient::connect(&provider).await {
            Ok(mut ld) => ld.get_value(Some("DeviceName"), None).await.ok().and_then(|v| v.into_string()),
            Err(_) => None,
        };
        println!("{} {} {:?}{speed}", d.udid, name.as_deref().unwrap_or("?"), d.connection_type);
        if query {
            // One locked or untrusted device must not hide the others.
            let s = match State::read(&provider).await {
                Ok(s) => s,
                Err(e) => {
                    println!("  state:       unknown ({e}); unlock it and tap Trust");
                    continue;
                }
            };
            println!("  iOS:         {}", s.version);
            println!("  encrypted:   {}", state_word(s.will_encrypt));
            println!("  Find My on:  {}", state_word(s.find_my));
            println!("  locked:      {}", state_word(s.locked));
            println!("  setup done:  {}", state_word(s.setup_done));
            println!("  Wi-Fi sync:  {}", state_word(s.wifi_sync));
        }
    }
    Ok(())
}

/// The device does not answer every query, and "no" would hide that.
fn state_word(v: Option<bool>) -> &'static str {
    v.map_or("unknown", crate::export::yes_no)
}

/// Report anything that would make backup, repack or restore fail or crawl.
/// Returns false if a check failed hard.
pub async fn doctor(path: Option<&Path>) -> Result<bool> {
    let mut ok = true;
    let mut need = 0u64;
    let mut mux = UsbmuxdConnection::default().await.context("connect usbmuxd")?;
    let devs = mux.get_devices().await?;
    let speeds = link_speeds().unwrap_or_default();
    if devs.is_empty() {
        println!("warn  no device connected. {NO_DEVICE_HELP}");
    }
    for d in devs {
        let usb = matches!(d.connection_type, idevice::usbmuxd::Connection::Usb);
        let s = match State::read(&d.to_provider(UsbmuxdAddr::default(), "ibt")).await {
            Ok(s) => s,
            Err(e) => {
                println!("warn  {}: cannot read device state ({e}); unlock it and tap Trust", d.udid);
                continue;
            }
        };
        let n = &s.name;
        println!("--    {n} (iOS {}) {}", s.version, d.udid);
        match s.find_my {
            Some(true) => {
                println!("warn  {n}: Find My is on (Activation Lock). Restore refuses; erase asks for the Apple ID.")
            }
            Some(false) => println!("ok    {n}: Find My is off"),
            None => println!("warn  {n}: Find My state unknown"),
        }
        match s.will_encrypt {
            Some(true) => println!("ok    {n}: backup encryption is on"),
            _ => println!("warn  {n}: backup encryption is off; ibt backup asks for one on a terminal"),
        }
        match (usb, speeds.get(&d.device_id)) {
            (false, _) => println!("warn  {n}: connected over Wi-Fi only; plug in a cable"),
            (true, Some(&bps)) if bps <= 480_000_000 => {
                println!("warn  {n}: slow link, {}; a USB 3 cable can be several times faster", speed_label(bps))
            }
            (true, Some(&bps)) => println!("ok    {n}: {}", speed_label(bps)),
            (true, None) => println!("warn  {n}: link speed unknown"),
        }
        match s.wifi_sync {
            Some(true) => println!("--    {n}: Wi-Fi backups on"),
            Some(false) => println!("--    {n}: Wi-Fi backups off; ibt backup offers to turn them on"),
            None => {}
        }
        if let Some(u) = s.used {
            println!("--    {n}: {:.1} GB of data on the device", u as f64 / 1e9);
            need = need.max(u);
        }
    }

    let Some(path) = path else { return Ok(ok) };
    let dir = if path.exists() { path } else { path.parent().unwrap_or(path) };
    if let Err(e) = std::fs::read_dir(dir) {
        println!(
            "FAIL  cannot read {}: {e}. For Finder's backup folder, give Terminal Full Disk Access.",
            dir.display()
        );
        return Ok(false);
    }
    let (fs, free) = crate::apfs::volume(dir)?;
    if fs == "apfs" {
        println!("ok    {} is on APFS", dir.display());
    } else {
        ok = false;
        println!("FAIL  {} is on {fs}, not APFS: repack and backup snapshots need APFS clones", dir.display());
    }
    // A real clone next to the backups proves clones work here (and that we can write).
    let probe = dir.join(format!(".ibt-probe-{}", std::process::id()));
    let res = std::fs::write(&probe, b"x").map_err(Into::into).and_then(|_| {
        let c = probe.with_extension("clone");
        let r = crate::apfs::clone(&probe, &c);
        let _ = std::fs::remove_file(&c);
        r
    });
    let _ = std::fs::remove_file(&probe);
    match res {
        Ok(()) => println!("ok    APFS clone works in {}", dir.display()),
        Err(e) => {
            ok = false;
            println!("FAIL  clone test failed: {e:#}");
        }
    }
    let gb = |b: u64| b as f64 / 1e9;
    if need > 0 && free < need + need / 10 {
        println!("warn  {:.1} GB free; a full backup needs about {:.1} GB", gb(free), gb(need + need / 10));
    } else {
        println!("ok    {:.1} GB free", gb(free));
    }
    Ok(ok)
}

#[derive(Debug, PartialEq)]
enum WifiOffer {
    Ask,
    Hint,
    Nothing,
}

/// Wi-Fi backups are a device setting, so only a person at a terminal may switch them on.
/// Over Wi-Fi they are on already, so no offer there.
fn wifi_offer(usb: bool, wifi_sync: Option<bool>, terminal: bool) -> WifiOffer {
    match (usb, wifi_sync, terminal) {
        (true, Some(false), true) => WifiOffer::Ask,
        (true, Some(false), false) => WifiOffer::Hint,
        _ => WifiOffer::Nothing,
    }
}

async fn turn_on_wifi_sync(p: &UsbmuxdProvider) -> Result<()> {
    let mut ld = LockdownClient::connect(p).await?;
    ld.start_session(&p.get_pairing_file().await?).await?;
    ld.set_value("EnableWifiConnections", Value::Boolean(true), Some("com.apple.mobile.wireless_lockdown")).await?;
    Ok(())
}

#[derive(Debug, PartialEq)]
enum Encrypt {
    Ready,
    SetUp,
    Stop,
    Unencrypted,
}

/// What to do about backup encryption. Setting a password needs someone to type it.
fn encrypt_step(will_encrypt: Option<bool>, allow_unencrypted: bool, terminal: bool) -> Encrypt {
    match (will_encrypt, allow_unencrypted, terminal) {
        (Some(true), ..) => Encrypt::Ready,
        (_, true, _) => Encrypt::Unencrypted,
        (_, false, true) => Encrypt::SetUp,
        (_, false, false) => Encrypt::Stop,
    }
}

/// Full backup into `root/<UDID>/`. Returns that folder, whether it is encrypted, and the
/// backup password if this run set one (so the caller need not ask again).
pub async fn backup(
    udid: Option<&str>,
    root: &Path,
    allow_unencrypted: bool,
    wifi: bool,
    new_password: &dyn Fn() -> Result<String>,
) -> Result<(PathBuf, bool, Option<String>)> {
    let (provider, usb) = provider(udid, wifi).await?;
    ensure_paired(&provider, usb).await?;
    let mut s = State::read(&provider).await?;
    let dir = root.join(&provider.udid);
    // The device updates an existing backup in place. Snapshot it first (an APFS clone,
    // no data copied), so a failed run can't destroy the last good backup.
    let prev = root.join(format!("{}.prev", provider.udid));
    // Checked before the encryption step: a run that cannot start must not change a device setting.
    ensure!(
        !prev.exists(),
        "{} exists: an earlier backup was interrupted. It may be your last good backup. \
         Check it, then rename it to {} or delete it.",
        prev.display(),
        dir.display()
    );
    // The protocol reads and writes in root, also when it only sets the password.
    std::fs::create_dir_all(root)?;
    let mut set_here = None;
    let terminal = std::io::stdin().is_terminal();
    let step = encrypt_step(s.will_encrypt, allow_unencrypted, terminal);
    match step {
        Encrypt::Ready => {}
        Encrypt::Stop => {
            bail!("backup encryption is off on {}. Run ibt backup on a terminal to set a backup password.", s.name)
        }
        Encrypt::Unencrypted => eprintln!(
            "warning: backup encryption is off on {}. The backup leaves out saved passwords (Keychain), \
             Wi-Fi networks, Health, call history and website data. repack needs an encrypted backup.",
            s.name
        ),
        Encrypt::SetUp => {
            println!(
                "Backup encryption is off on {}. Without it, a backup leaves out saved passwords, \
                 Health and Wi-Fi networks, and repack cannot use it.",
                s.name
            );
            println!(
                "If you lose the backup password, you cannot open these backups. Only \"Reset All Settings\" \
                 on the device clears it."
            );
            let pw = new_password()?;
            // The call below blocks until the device answers.
            println!("Confirm with your passcode on the device.");
            let mut mb = backup_service(&provider).await.context("start backup service")?;
            mb.change_password_from_path(root, None, Some(&pw), &Progress::new())
                .await
                .context("set the backup password")?;
            s = State::read(&provider).await?;
            ensure!(
                s.will_encrypt == Some(true),
                "encryption is still off. Enter the passcode on the device, then run ibt backup again."
            );
            set_here = Some(pw);
        }
    }
    let encrypted = s.will_encrypt == Some(true);
    println!("backing up {} (iOS {}) to {}", s.name, s.version, root.display());
    let snapshot = dir.exists();
    if usb {
        // A failed speed lookup must not stop a backup.
        let speed = link_speeds().ok().and_then(|m| m.get(&provider.device_id).copied());
        println!("link: {}", speed.map_or_else(|| "USB".to_string(), speed_label));
    } else {
        println!("link: Wi-Fi (slower than USB)");
    }
    println!("previous backup: {}", if snapshot { "yes (incremental if the device agrees)" } else { "none (full)" });
    if snapshot {
        crate::apfs::clone(&dir, &prev)?;
    }

    // iOS 16.1 and later ask before every backup, and refuse it after about a minute.
    println!("Look at the device: enter the passcode when it asks. iOS asks before each backup.");
    let delegate = Progress::new();
    let res = async {
        let mut mb = backup_service(&provider).await.context("start backup service")?;
        check(mb.backup_from_path(root, None, None, &delegate).await?)
    }
    .await;
    // End the progress line.
    eprintln!();
    match (&res, snapshot) {
        (Ok(()), true) => std::fs::remove_dir_all(&prev)?,
        (Ok(()), false) => {}
        (Err(_), true) => {
            // Put the last good backup back.
            std::fs::remove_dir_all(&dir)?;
            std::fs::rename(&prev, &dir)?;
            eprintln!("backup failed; restored the previous backup in {}", dir.display());
        }
        // An incomplete first backup is useless and could be mistaken for a real one.
        (Err(_), false) => {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    res?;
    let status: Option<plist::Dictionary> = plist::from_file(dir.join("Status.plist")).ok();
    println!("{}", summary(status.as_ref(), delegate.bytes.load(Ordering::Relaxed)));
    println!("folder: {}", dir.display());
    match wifi_offer(usb, s.wifi_sync, terminal) {
        WifiOffer::Ask => {
            eprint!("Turn on Wi-Fi backups for {}? [y/N] ", s.name);
            let mut line = String::new();
            // Keys typed during the backup must not answer the prompt: only a y typed here counts.
            unsafe { libc::tcflush(0, libc::TCIFLUSH) };
            // EOF or a read error counts as no.
            let _ = std::io::stdin().read_line(&mut line);
            if matches!(line.trim(), "y" | "Y") {
                match turn_on_wifi_sync(&provider).await {
                    Ok(()) => println!("Wi-Fi backups on. Next time, unplug the cable or pass --wifi."),
                    // The backup itself worked, so this must not fail the run.
                    Err(e) => eprintln!(
                        "warning: could not turn on Wi-Fi backups ({e}). Unlock the device, or turn it on in Finder."
                    ),
                }
            }
        }
        WifiOffer::Hint => {
            println!("Wi-Fi backups are off. Run ibt backup on a terminal over USB to turn them on.")
        }
        WifiOffer::Nothing => {}
    }
    Ok((dir, encrypted, set_here))
}

/// `MobileBackup2Client::connect` with the escrow bag of the pairing. Without it, a locked device
/// refuses its protected files (Health, for example) and the backup fails, as Wi-Fi runs often do.
async fn backup_service(p: &UsbmuxdProvider) -> Result<MobileBackup2Client, IdeviceError> {
    let pairing = p.get_pairing_file().await?;
    let mut ld = LockdownClient::connect(p).await?;
    let legacy = ld.start_session(&pairing).await?;
    let (port, ssl) =
        ld.start_service_with_escrow(MobileBackup2Client::service_name(), pairing.escrow_bag.clone()).await?;
    let mut conn = p.connect(port).await?;
    if ssl {
        conn.start_session(&pairing, legacy).await?;
    }
    conn.set_udid(p.udid.clone());
    MobileBackup2Client::from_stream(conn).await
}

/// Restore `backup_dir` onto the device, like Finder's "Restore Backup": erase first, then
/// restore onto the clean device.
pub async fn restore(udid: Option<&str>, backup_dir: &Path, password: String) -> Result<()> {
    let (provider, _) = provider(udid, false).await?;
    let s = State::read(&provider).await?;
    ensure!(
        s.find_my != Some(true),
        "turn off Find My on {} first; the device refuses restores while it is on",
        s.name
    );

    let root = backup_dir.parent().context("backup dir has no parent")?;
    // Restoring from a folder not named after this device's UDID (e.g. a repacked copy) is
    // allowed: mobilebackup2 takes the source folder name separately.
    let source = backup_dir.file_name().and_then(|n| n.to_str()).context("bad backup dir name")?;

    // A set-up device guards "complete" (p1) files with its passcode, and the restore stops
    // with error 208 at the first one. An erased device has no passcode, so Finder erases
    // first. Skip the erase only for a device that already waits in Setup Assistant.
    let erase = s.setup_done != Some(false);
    let red = |t: &str| println!("\x1b[1;31m{t}\x1b[0m");
    if erase {
        red(&format!("ERASE: this deletes everything on {} (iOS {}). You cannot undo this.", s.name, s.version));
        red("Back up your authenticator apps and keep your recovery codes before you continue.");
        println!("Then it restores {}.", backup_dir.display());
    } else {
        println!("{} is already erased. This restores {} onto it.", s.name, backup_dir.display());
    }
    println!("Keep {} connected and unlocked until it reboots at the end.", s.name);
    print!("Type the device name to continue: ");
    std::io::stdout().flush()?;
    let mut typed = String::new();
    std::io::stdin().read_line(&mut typed)?;
    ensure!(typed.trim() == s.name, "name did not match; nothing changed");

    let provider = if erase {
        let mut mb = MobileBackup2Client::connect(&provider).await.context("start backup service")?;
        // The device drops the connection when it reboots to erase, so an I/O error here is normal.
        if let Err(e) = mb.erase_device_from_path(root, &Progress::new()).await {
            eprintln!("(erase request ended with: {e}; normal when the device reboots)");
        }
        println!("erasing {}; this takes a few minutes", s.name);
        wait_erased(&provider.udid).await?
    } else {
        provider
    };

    let opts = RestoreOptions::new()
        .with_system_files(true) // ManagedPreferences, SystemConfiguration, etc.
        .with_preserve_settings(false) // take settings from the backup, not the device
        .with_remove_items_not_restored(true) // so files we removed from the backup go away
        .with_reboot(true)
        .with_password(password);
    let delegate = Progress::new();
    let mut mb = MobileBackup2Client::connect(&provider).await.context("start backup service")?;
    let res = mb.restore_from_path(root, Some(source), Some(opts), &delegate).await?;
    check(res)?;
    println!("\nrestore sent; the device reboots and finishes on its own. Keep it plugged in.");
    println!("Then sign in to Settings > [your name] > Media & Purchases, or apps do not download.");
    Ok(())
}

/// Wait for the device to reboot after an erase and reach Setup Assistant, pair with it
/// again (the erase deletes its pairing), and return a provider for it.
async fn wait_erased(udid: &str) -> Result<UsbmuxdProvider> {
    let start = Instant::now();
    let mut last = String::from("no answer");
    // Errors are normal while the device reboots. Only SetupDone == false ends the wait, and
    // the device reported true (or nothing) before the erase, so the old boot can't match.
    while start.elapsed() < Duration::from_secs(30 * 60) {
        tokio::time::sleep(Duration::from_secs(5)).await;
        match async { ready(provider(Some(udid), false).await?.0).await }.await {
            Ok(Some(p)) => return Ok(p),
            Ok(None) => {}
            Err(e) => last = format!("{e:#}"),
        }
    }
    bail!("device did not come back in Setup Assistant within 30 minutes (last: {last})")
}

/// A fresh pairing host ID: uppercase UUID text from 16 random bytes, version 4.
fn new_host_id() -> String {
    let mut b = [0u8; 16];
    // SAFETY: b is a valid 16-byte buffer.
    unsafe { libc::arc4random_buf(b.as_mut_ptr().cast(), b.len()) };
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// Why pairing failed, in words the user can act on. None: not a user-fixable case.
fn pair_error(e: &IdeviceError) -> Option<&'static str> {
    match e {
        IdeviceError::UserDeniedPairing => {
            Some("you tapped Don't Trust. Unplug and plug in the device, then run ibt backup again.")
        }
        IdeviceError::PasswordProtected => Some("unlock the device first"),
        _ => None,
    }
}

/// Every pairing-step error says what to do next; unmapped ones keep their detail.
fn pair_failed(e: IdeviceError, usb: bool) -> anyhow::Error {
    match pair_error(&e) {
        Some(m) => anyhow::anyhow!(m),
        // Pairing needs a cable. Over Wi-Fi there is nothing to unplug.
        None if usb => anyhow::anyhow!("{e}. Unplug and plug in the device, then run ibt backup again."),
        None => anyhow::anyhow!("{e}. Pair over USB first: connect the cable, then run ibt backup."),
    }
}

/// Save the record in usbmuxd, so Finder and later runs use it too.
async fn save_record(p: &UsbmuxdProvider, rec: idevice::pairing_file::PairingFile) -> Result<()> {
    let mut mux = UsbmuxdConnection::default().await?;
    mux.save_pair_record(&p.udid, rec.serialize()?).await?;
    Ok(())
}

/// Make sure the device trusts this Mac. Pairs and waits for the Trust tap if it does not.
async fn ensure_paired(p: &UsbmuxdProvider, usb: bool) -> Result<()> {
    // A usbmuxd failure looks like "no record"; get_buid fails next anyway. A corrupt record
    // re-pairs, which is the right recovery.
    let old = p.get_pairing_file().await.ok();
    if let Some(rec) = &old {
        let mut ld = LockdownClient::connect(p).await.map_err(|e| pair_failed(e, usb))?;
        match ld.start_session(rec).await {
            Ok(_) => return Ok(()),
            Err(IdeviceError::InvalidHostID) => {} // device forgot us: pair again below
            Err(e) => return Err(pair_failed(e, usb)),
        }
    }
    let mut mux = UsbmuxdConnection::default().await.map_err(|e| pair_failed(e, usb))?;
    let buid = mux.get_buid().await.map_err(|e| pair_failed(e, usb))?;
    // Reuse the old host ID so Finder's record stays valid too.
    let host_id = old.map_or_else(new_host_id, |r| r.host_id);
    println!("Unlock the device and tap Trust. Enter the passcode if it asks.");
    let mut ld = LockdownClient::connect(p).await.map_err(|e| pair_failed(e, usb))?;
    let rec = ld.pair(host_id, buid, Some("ibt")).await.map_err(|e| pair_failed(e, usb))?;
    save_record(p, rec).await
}

/// The provider, once the device is paired with us and waits in Setup Assistant.
async fn ready(p: UsbmuxdProvider) -> Result<Option<UsbmuxdProvider>> {
    let pairing = p.get_pairing_file().await?;
    let mut ld = LockdownClient::connect(&p).await?;
    match ld.start_session(&pairing).await {
        Ok(_) => {}
        Err(IdeviceError::InvalidHostID) => {
            // The device forgot us. Pair again with the same host ID, so Finder's record
            // stays valid too, then save the new record in usbmuxd for everyone.
            let mut ld = LockdownClient::connect(&p).await?;
            let new = ld.pair_once(pairing.host_id.clone(), pairing.system_buid.clone(), Some("ibt")).await?;
            save_record(&p, new).await?;
            return Ok(None); // next poll starts a session with the new record
        }
        Err(e) => return Err(e.into()),
    }
    let done = ld.get_value(Some("SetupDone"), Some("com.apple.purplebuddy")).await.ok().and_then(|v| v.as_boolean());
    Ok((done == Some(false)).then_some(p))
}

/// usbmuxd DeviceID -> USB link speed in bits/s.
/// ponytail: idevice parses ListDevices but drops ConnectionSpeed and keeps its socket I/O
/// private, so we send the one request ourselves. Upgrade path: upstream a field.
fn link_speeds() -> Result<std::collections::HashMap<u32, u64>> {
    use std::{io::Read, os::unix::net::UnixStream};
    let mut req = Vec::new();
    plist::to_writer_xml(
        &mut req,
        &plist::Value::Dictionary(plist::Dictionary::from_iter([
            ("MessageType".to_string(), Value::from("ListDevices")),
            ("ClientVersionString".to_string(), Value::from("ibt")),
            ("ProgName".to_string(), Value::from("ibt")),
            ("kLibUSBMuxVersion".to_string(), Value::from(3)),
        ])),
    )?;
    // Header: total length, version 1, message type 8 (plist), tag. All u32 little-endian.
    let mut sock = UnixStream::connect("/var/run/usbmuxd")?;
    for n in [16 + req.len() as u32, 1, 8, 1] {
        sock.write_all(&n.to_le_bytes())?;
    }
    sock.write_all(&req)?;
    let mut hdr = [0u8; 16];
    sock.read_exact(&mut hdr)?;
    let len = (u32::from_le_bytes(hdr[..4].try_into()?) as usize).checked_sub(16).context("bad usbmuxd header")?;
    let mut body = vec![0u8; len];
    sock.read_exact(&mut body)?;
    let v: Value = plist::from_bytes(&body)?;
    let list = v.as_dictionary().and_then(|d| d.get("DeviceList")?.as_array()).context("no DeviceList")?;
    Ok(list
        .iter()
        .filter_map(|d| {
            let d = d.as_dictionary()?;
            let id = d.get("DeviceID")?.as_unsigned_integer()? as u32;
            let bps = d.get("Properties")?.as_dictionary()?.get("ConnectionSpeed")?.as_unsigned_integer()?;
            Some((id, bps))
        })
        .collect())
}

fn speed_label(bps: u64) -> String {
    let usb = match bps {
        ..=12_000_000 => "USB 1.1",
        12_000_001..=480_000_000 => "USB 2",
        480_000_001..=5_000_000_000 => "USB 3 (5 Gb/s)",
        5_000_000_001..=10_000_000_000 => "USB 3 (10 Gb/s)",
        _ => "USB 3/4",
    };
    format!("{usb}, {} Mb/s", bps / 1_000_000)
}

/// A locked device sleeps and leaves Wi-Fi after some seconds.
const NO_DEVICE_HELP: &str = "Connect the cable, or unlock the device if you use Wi-Fi.";

const WIFI_HELP: &str = "Turn on Wi-Fi backups: run ibt backup once over USB and answer y. \
    Keep the device unlocked, on the same network as this Mac.";

/// Pick one device. A device on both USB and Wi-Fi is listed twice; USB wins unless `wifi`,
/// because it is usually several times faster.
fn choose(mut devs: Vec<UsbmuxdDevice>, udid: Option<&str>, wifi: bool) -> Result<UsbmuxdDevice> {
    use idevice::usbmuxd::Connection;
    if wifi {
        devs.retain(|d| matches!(d.connection_type, Connection::Network(_)));
    }
    devs.sort_by_key(|d| (d.udid.clone(), !matches!(d.connection_type, Connection::Usb)));
    devs.dedup_by(|a, b| a.udid == b.udid);
    match udid {
        Some(u) => devs.into_iter().find(|d| d.udid == u).with_context(|| {
            if wifi {
                format!("{u} is not on Wi-Fi. {WIFI_HELP}")
            } else {
                format!("device {u} not connected. {NO_DEVICE_HELP}")
            }
        }),
        None => match devs.len() {
            0 if wifi => bail!("no device is on Wi-Fi. {WIFI_HELP}"),
            0 => bail!("no device connected. {NO_DEVICE_HELP}"),
            1 => Ok(devs.into_iter().next().unwrap()),
            _ => {
                let ids: Vec<String> = devs.iter().map(|d| format!("  {} {:?}", d.udid, d.connection_type)).collect();
                bail!("several devices connected; pass --udid with one of:\n{}", ids.join("\n"))
            }
        },
    }
}

/// The provider, and whether the link is USB.
async fn provider(udid: Option<&str>, wifi: bool) -> Result<(UsbmuxdProvider, bool)> {
    let mut mux = UsbmuxdConnection::default().await.context("connect usbmuxd")?;
    let d = choose(mux.get_devices().await?, udid, wifi)?;
    let usb = matches!(d.connection_type, idevice::usbmuxd::Connection::Usb);
    Ok((d.to_provider(UsbmuxdAddr::default(), "ibt"), usb))
}

fn check(res: Option<plist::Dictionary>) -> Result<()> {
    if let Some(d) = res
        && let Some(code) = d.get("ErrorCode").and_then(Value::as_signed_integer)
        && code != 0
    {
        let desc = d.get("ErrorDescription").and_then(Value::as_string).unwrap_or("no description");
        // iOS refuses to open protected files, such as Health data, while the device is locked.
        let hint = if desc.contains("Operation not permitted") || desc.contains("Device locked") {
            "\nThe device was locked, or nobody entered the passcode in time. Unlock the device, try again \
             and enter the passcode when the device asks."
        } else {
            ""
        };
        bail!("device error {code}: {desc}{hint}");
    }
    Ok(())
}

struct State {
    name: String,
    version: String,
    will_encrypt: Option<bool>,
    find_my: Option<bool>,
    /// Locked with a passcode at this moment. It is false on an unlocked device that has one.
    locked: Option<bool>,
    /// False on an erased device that waits in Setup Assistant.
    setup_done: Option<bool>,
    /// Bytes of user data on the device: roughly what a full backup needs.
    used: Option<u64>,
    /// "Show this iPhone when on Wi-Fi" (EnableWifiConnections).
    wifi_sync: Option<bool>,
}

impl State {
    async fn read(p: &UsbmuxdProvider) -> Result<Self> {
        let mut ld = LockdownClient::connect(p).await?;
        ld.start_session(&p.get_pairing_file().await?).await?;
        let mut get = async |key: &str, domain: Option<&str>| ld.get_value(Some(key), domain).await.ok();
        let name = get("DeviceName", None).await.and_then(|v| v.into_string()).unwrap_or_default();
        let version = get("ProductVersion", None).await.and_then(|v| v.into_string()).unwrap_or_default();
        let will_encrypt = get("WillEncrypt", Some("com.apple.mobile.backup")).await.and_then(|v| v.as_boolean());
        // fmip IsAssociated = Find My (Activation Lock) is on.
        let find_my = get("IsAssociated", Some("com.apple.fmip")).await.and_then(|v| v.as_boolean());
        let locked = get("PasswordProtected", None).await.and_then(|v| v.as_boolean());
        let setup_done = get("SetupDone", Some("com.apple.purplebuddy")).await.and_then(|v| v.as_boolean());
        let cap = get("TotalDataCapacity", Some("com.apple.disk_usage")).await.and_then(|v| v.as_unsigned_integer());
        let free = get("TotalDataAvailable", Some("com.apple.disk_usage")).await.and_then(|v| v.as_unsigned_integer());
        let wifi_sync =
            get("EnableWifiConnections", Some("com.apple.mobile.wireless_lockdown")).await.and_then(|v| v.as_boolean());
        let used = cap.zip(free).map(|(c, f)| c.saturating_sub(f));
        Ok(State { name, version, will_encrypt, find_my, locked, setup_done, used, wifi_sync })
    }
}

/// One line about what the run did. `status` is the backup's Status.plist, if readable.
fn summary(status: Option<&plist::Dictionary>, bytes: u64) -> String {
    let kind = match status.and_then(|d| d.get("IsFullBackup")?.as_boolean()) {
        Some(true) => "full backup",
        Some(false) => "incremental backup",
        None => "backup",
    };
    let size = if bytes < 1_000_000_000 {
        format!("{} MB", bytes / 1_000_000)
    } else {
        format!("{:.1} GB", bytes as f64 / 1e9)
    };
    format!("{kind}, {size} received")
}

/// Filesystem delegate that prints progress about once a second.
struct Progress {
    fs: FsBackupDelegate,
    last: Mutex<Instant>,
    /// Last `session_bytes_done`, kept before the throttle so the final value survives.
    bytes: AtomicU64,
}

impl Progress {
    fn new() -> Self {
        Progress { fs: FsBackupDelegate, last: Mutex::new(Instant::now()), bytes: AtomicU64::new(0) }
    }
}

type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

impl BackupDelegate for Progress {
    fn get_free_disk_space(&self, path: &Path) -> u64 {
        self.fs.get_free_disk_space(path)
    }
    fn open_file_read<'a>(&'a self, path: &'a Path) -> Fut<'a, Result<Box<dyn Read + Send>, IdeviceError>> {
        self.fs.open_file_read(path)
    }
    fn create_file_write<'a>(&'a self, path: &'a Path) -> Fut<'a, Result<Box<dyn Write + Send>, IdeviceError>> {
        self.fs.create_file_write(path)
    }
    fn create_dir_all<'a>(&'a self, path: &'a Path) -> Fut<'a, Result<(), IdeviceError>> {
        self.fs.create_dir_all(path)
    }
    fn remove<'a>(&'a self, path: &'a Path) -> Fut<'a, Result<(), IdeviceError>> {
        self.fs.remove(path)
    }
    fn rename<'a>(&'a self, from: &'a Path, to: &'a Path) -> Fut<'a, Result<(), IdeviceError>> {
        self.fs.rename(from, to)
    }
    fn copy<'a>(&'a self, src: &'a Path, dst: &'a Path) -> Fut<'a, Result<(), IdeviceError>> {
        self.fs.copy(src, dst)
    }
    fn exists<'a>(&'a self, path: &'a Path) -> Fut<'a, bool> {
        self.fs.exists(path)
    }
    fn is_dir<'a>(&'a self, path: &'a Path) -> Fut<'a, bool> {
        self.fs.is_dir(path)
    }
    fn list_dir<'a>(&'a self, path: &'a Path) -> Fut<'a, Result<Vec<DirEntryInfo>, IdeviceError>> {
        self.fs.list_dir(path)
    }
    fn on_progress(&self, p: BackupProgress) {
        self.bytes.store(p.session_bytes_done, Ordering::Relaxed);
        let mut last = self.last.lock().unwrap();
        if last.elapsed() < Duration::from_secs(1) {
            return;
        }
        *last = Instant::now();
        let gb = p.session_bytes_done as f64 / 1e9;
        if p.overall_progress >= 0.0 {
            eprint!("\r{:5.1}%  {gb:.2} GB", p.overall_progress);
        } else {
            eprint!("\r{gb:.2} GB");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use idevice::usbmuxd::Connection;

    #[test]
    fn check_explains_a_locked_device() {
        let reply = |desc: &str| {
            let mut d = plist::Dictionary::new();
            d.insert("ErrorCode".into(), 24.into());
            d.insert("ErrorDescription".into(), desc.into());
            check(Some(d)).unwrap_err().to_string()
        };
        let locked = reply("open error: Operation not permitted (1)");
        assert!(locked.starts_with("device error 24: open error"), "{locked}");
        assert!(locked.contains("Unlock the device"), "{locked}");
        let refused = reply("Device locked (MBErrorDomain/208)");
        assert!(refused.contains("enter the passcode"), "{refused}");
        assert_eq!(reply("disk full"), "device error 24: disk full");
    }

    #[test]
    fn state_word_says_unknown() {
        assert_eq!([Some(true), Some(false), None].map(state_word), ["yes", "no", "unknown"]);
    }

    #[test]
    fn encrypt_step_decides() {
        use Encrypt::*;
        assert_eq!(encrypt_step(Some(true), false, false), Ready);
        assert_eq!(encrypt_step(Some(true), true, true), Ready);
        assert_eq!(encrypt_step(Some(false), false, true), SetUp);
        assert_eq!(encrypt_step(Some(false), false, false), Stop);
        assert_eq!(encrypt_step(Some(false), true, true), Unencrypted);
        assert_eq!(encrypt_step(Some(false), true, false), Unencrypted);
        assert_eq!(encrypt_step(None, false, true), SetUp);
    }

    #[test]
    fn wifi_offer_decides() {
        use WifiOffer::*;
        assert_eq!(wifi_offer(true, Some(false), true), Ask);
        assert_eq!(wifi_offer(true, Some(false), false), Hint);
        assert_eq!(wifi_offer(true, Some(true), true), Nothing);
        assert_eq!(wifi_offer(false, Some(false), true), Nothing);
        assert_eq!(wifi_offer(true, None, true), Nothing);
    }

    fn dev(udid: &str, usb: bool) -> UsbmuxdDevice {
        let connection_type = if usb { Connection::Usb } else { Connection::Network("10.0.0.2".parse().unwrap()) };
        UsbmuxdDevice { connection_type, udid: udid.into(), device_id: 1 }
    }

    #[test]
    fn choose_prefers_usb() {
        let d = choose(vec![dev("A", false), dev("A", true)], None, false).unwrap();
        assert!(matches!(d.connection_type, Connection::Usb));
    }

    #[test]
    fn choose_wifi_forces_network() {
        let d = choose(vec![dev("A", false), dev("A", true)], None, true).unwrap();
        assert!(matches!(d.connection_type, Connection::Network(_)));
    }

    #[test]
    fn choose_wifi_missing() {
        let e = format!("{:#}", choose(vec![dev("A", true)], Some("A"), true).unwrap_err());
        assert!(e.contains("not on Wi-Fi") && e.contains("ibt backup"), "{e}");
    }

    #[test]
    fn pair_error_messages() {
        assert!(pair_error(&IdeviceError::UserDeniedPairing).unwrap().contains("Don't Trust"));
        assert_eq!(pair_error(&IdeviceError::PasswordProtected), Some("unlock the device first"));
        assert_eq!(pair_error(&IdeviceError::InvalidHostID), None);
    }

    #[test]
    fn pair_failed_names_a_next_step() {
        assert_eq!(pair_failed(IdeviceError::PasswordProtected, true).to_string(), "unlock the device first");
        let m = pair_failed(IdeviceError::InvalidHostID, true).to_string();
        assert!(m.contains("Unplug") && m.len() > 60, "{m}");
        let m = pair_failed(IdeviceError::InvalidHostID, false).to_string();
        assert!(m.contains("over USB") && !m.contains("Unplug"), "{m}");
    }

    #[test]
    fn host_id_is_uuid_v4_upper() {
        let id = new_host_id();
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[14], b'4');
        assert_eq!(id, id.to_uppercase());
        assert_ne!(id, new_host_id());
    }

    #[test]
    fn summary_text() {
        let st = |full| plist::Dictionary::from_iter([("IsFullBackup".to_string(), Value::from(full))]);
        assert_eq!(summary(Some(&st(true)), 12_300_000_000), "full backup, 12.3 GB received");
        assert_eq!(summary(Some(&st(false)), 85_000_000), "incremental backup, 85 MB received");
        assert_eq!(summary(None, 0), "backup, 0 MB received");
    }

    #[test]
    fn choose_none_says_how() {
        let e = choose(vec![], None, false).unwrap_err().to_string();
        assert!(e.contains("cable") && e.contains("unlock"), "{e}");
    }

    #[test]
    fn choose_wifi_none_says_how() {
        let e = format!("{:#}", choose(vec![dev("A", true)], None, true).unwrap_err());
        assert!(e.contains("Wi-Fi") && e.contains("ibt backup"), "{e}");
    }

    #[test]
    fn choose_several() {
        let e = format!("{:#}", choose(vec![dev("A", true), dev("B", true)], None, false).unwrap_err());
        assert!(e.contains("--udid"), "{e}");
    }
}
