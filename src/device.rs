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

use anyhow::{Context, Result, anyhow, bail, ensure};
use idevice::{
    IdeviceError, IdeviceService,
    afc::AfcClient,
    lockdown::LockdownClient,
    mobilebackup2::{
        BackupDelegate, BackupProgress, DirEntryInfo, FsBackupDelegate, MobileBackup2Client, RestoreOptions,
    },
    provider::{IdeviceProvider, UsbmuxdProvider},
    usbmuxd::{UsbmuxdAddr, UsbmuxdConnection, UsbmuxdDevice},
};
use plist::Value;
use tokio::signal::unix::{SignalKind, signal};

/// List devices. With `query`, also read backup-relevant state over lockdown.
pub async fn devices(query: bool) -> Result<()> {
    let mut mux = UsbmuxdConnection::default().await.context("connect usbmuxd")?;
    let devs = mux.get_devices().await?;
    if devs.is_empty() {
        println!("no devices");
    }
    for d in devs {
        let provider = d.to_provider(UsbmuxdAddr::default(), "ibt");
        let usb = matches!(d.connection_type, idevice::usbmuxd::Connection::Usb);
        let speed = usb.then(|| crate::iokit::link_speed(&d.udid)).flatten();
        let speed = speed.map_or(String::new(), |bps| format!(" {}", speed_label(bps)));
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
        match (usb, crate::iokit::link_speed(&d.udid)) {
            (false, _) => println!("warn  {n}: connected over Wi-Fi only; plug in a cable"),
            (true, Some(bps)) if bps <= 480_000_000 => {
                println!("warn  {n}: slow link, {}; a USB 3 cable can be several times faster", speed_label(bps))
            }
            (true, Some(bps)) => println!("ok    {n}: {}", speed_label(bps)),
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
        let speed = crate::iokit::link_speed(&provider.udid);
        println!("link: {}", speed.map_or_else(|| "USB".to_string(), speed_label));
    } else {
        println!("link: Wi-Fi (slower than USB)");
    }
    println!("previous backup: {}", if snapshot { "yes (incremental if the device agrees)" } else { "none (full)" });
    // Before the clone: from here on, a stopped run must put the previous backup back.
    let (mut int, mut term, mut hup) =
        (signal(SignalKind::interrupt())?, signal(SignalKind::terminate())?, signal(SignalKind::hangup())?);
    if snapshot {
        crate::apfs::clone(&dir, &prev)?;
    }

    // iOS 16.1 and later ask before every backup, and refuse it after about a minute.
    println!("Look at the device: enter the passcode when it asks. iOS asks before each backup.");
    println!("Then the device prepares the backup. That can take some minutes.");
    let delegate = Progress::new();
    let run = async {
        let mut afc = AfcClient::connect(&provider).await.context("open the device's files")?;
        std::fs::create_dir_all(&dir)?;
        match crate::session::info_plist(&provider, &mut afc, new_host_id()).await {
            Ok(info) => plist::to_file_xml(dir.join("Info.plist"), &info)?,
            Err(e) => eprintln!("warning: no Info.plist ({:#}). Finder may not list this backup.", anyhow!(e)),
        }
        // Held until the end of the run.
        let _lock = crate::session::lock(&provider, &mut afc).await?;
        let mut mb = backup_service(&provider).await.context("start backup service")?;
        check(mb.backup_from_path(root, None, None, &delegate).await?)
    };
    let res = tokio::select! {
        r = run => r,
        _ = crate::session::watch(&provider) => Err(anyhow!("backup canceled on the device")),
        _ = int.recv() => Err(anyhow!("backup stopped")),
        _ = term.recv() => Err(anyhow!("backup stopped")),
        _ = hup.recv() => Err(anyhow!("backup stopped")),
    };
    // End the progress line.
    eprintln!();
    crate::session::unlocked(&provider).await;
    settle(&dir, &prev, snapshot, res, delete)?;
    // tokio keeps its handlers for good, and Ctrl-C must work again in the prompts below.
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: restores the default action; no handler of ours runs after it.
        unsafe { libc::signal(sig, libc::SIG_DFL) };
    }
    let status: Option<plist::Dictionary> = plist::from_file(dir.join("Status.plist")).ok();
    println!("{}", summary(snapshot, status.as_ref(), delegate.bytes.load(Ordering::Relaxed)));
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

/// The state that the device wrote in Status.plist: "finished" for a complete backup.
fn snapshot_state(dir: &Path) -> String {
    let status: Option<plist::Dictionary> = plist::from_file(dir.join("Status.plist")).ok();
    status.and_then(|s| s.get("SnapshotState")?.as_string().map(String::from)).unwrap_or_else(|| "unknown".into())
}

/// Give a backup folder that is to be deleted another name. The delete takes minutes and can fail
/// or be stopped halfway, and the old name must never hold half a backup.
fn set_aside(dir: &Path) -> Result<PathBuf> {
    let mut name = dir.as_os_str().to_owned();
    name.push(format!(".delete-{}", std::process::id()));
    let trash = PathBuf::from(name);
    std::fs::rename(dir, &trash).with_context(|| format!("rename {}", dir.display()))?;
    Ok(trash)
}

/// Finder can write a .DS_Store during the delete, and that stops it. So try twice.
fn delete(trash: &Path) {
    if std::fs::remove_dir_all(trash).or_else(|_| std::fs::remove_dir_all(trash)).is_err() {
        eprintln!("warning: could not delete {}. ibt does not need it. Delete it yourself.", trash.display());
    }
}

/// Keep or undo a run. Only a backup that the device calls finished replaces the previous one.
fn settle(dir: &Path, prev: &Path, snapshot: bool, res: Result<()>, delete: impl Fn(&Path)) -> Result<()> {
    // The library also returns Ok when the device just disconnects.
    let res = res.and_then(|()| {
        let state = snapshot_state(dir);
        ensure!(
            state == "finished",
            "the device did not finish the backup (state: {state}). Unlock the device, then run ibt backup again."
        );
        Ok(())
    });
    match (&res, snapshot) {
        (Ok(()), true) => delete(&set_aside(prev)?),
        (Ok(()), false) => {}
        (Err(_), true) => {
            // Put the last good backup back.
            let trash = if dir.exists() { Some(set_aside(dir)) } else { None }.transpose();
            let back = trash.and_then(|t| Ok(std::fs::rename(prev, dir).map(|()| t)?));
            match back {
                Ok(trash) => {
                    eprintln!("backup failed; restored the previous backup in {}", dir.display());
                    if let Some(t) = trash {
                        delete(&t);
                    }
                }
                Err(e) => eprintln!(
                    "warning: your last good backup is in {}. Could not move it back ({e:#}).",
                    prev.display()
                ),
            }
        }
        // An incomplete first backup is useless and could be mistaken for a real one.
        (Err(_), false) => {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
    res
}

/// " about 4 min left", or nothing while there is too little to go on.
fn time_left(elapsed: Duration, from: f64, now: f64) -> String {
    // The speed jumps around at the start.
    if elapsed < Duration::from_secs(30) || now <= from {
        return String::new();
    }
    let secs = elapsed.as_secs_f64() * (100.0 - now) / (now - from);
    match (secs / 60.0).ceil() as u64 {
        _ if secs < 60.0 => "  less than 1 min left".into(),
        m @ ..60 => format!("  about {m} min left"),
        m => format!("  about {} h {} min left", m / 60, m % 60),
    }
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
    let state = snapshot_state(backup_dir);
    ensure!(state == "finished", "this backup is not complete (state: {state}). Nothing changed. Use another backup.");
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
    let apps = crate::session::restore_apps(backup_dir);
    if apps.is_none() {
        // Said before the erase, while the device still has its apps.
        println!("This backup has no app list (Finder backups have none). Apps may not come back by themselves.");
        println!("Then install them from the App Store. To get a list, stop here and run ibt backup first.");
    }
    println!("Keep {} connected and unlocked until it reboots at the end.", s.name);
    print!("Type the device name to continue: ");
    std::io::stdout().flush()?;
    let mut typed = String::new();
    std::io::stdin().read_line(&mut typed)?;
    ensure!(typed.trim() == s.name, "name did not match; nothing changed");

    let provider = if erase {
        let mut mb = backup_service(&provider).await.context("start backup service")?;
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
    let mut mb = backup_service(&provider).await.context("start backup service")?;
    // The device is erased by now, so from here on only the restore itself may fail the run.
    let mut afc = AfcClient::connect(&provider).await.ok();
    let _lock = match &mut afc {
        Some(afc) => crate::session::lock(&provider, afc).await.ok().flatten(),
        None => None,
    };
    let sent = match &apps {
        Some(xml) => crate::session::send_apps(&provider, xml)
            .await
            .inspect_err(|e| {
                eprintln!("warning: could not send the app list ({e}). Install the apps from the App Store.")
            })
            .is_ok(),
        None => false,
    };
    let res = mb.restore_from_path(root, Some(source), Some(opts), &delegate).await;
    let confirmed = matches!(&res, Ok(Some(_)));
    if let Err(e) = res.map_err(anyhow::Error::from).and_then(check) {
        if sent {
            crate::session::remove_apps(&provider).await;
        }
        return Err(e);
    }
    crate::session::unlocked(&provider).await;
    if !confirmed {
        // It can also disconnect because it reboots, so this is no proof of a failure.
        eprintln!(
            "\nwarning: the device disconnected and did not confirm the restore. Check its data after it starts."
        );
    }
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
fn summary(had_previous: bool, status: Option<&plist::Dictionary>, bytes: u64) -> String {
    let kind = match status.and_then(|d| d.get("IsFullBackup")?.as_boolean()) {
        // The device can write false for a first backup too.
        _ if !had_previous => "full backup",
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
    /// Time and percentage of the first data. The device first prepares for minutes, and that
    /// time says nothing about the speed.
    first: Mutex<Option<(Instant, f64)>>,
    /// The last 10% step shown, when stderr is not a terminal. `None` on a terminal.
    step: Option<Mutex<i64>>,
}

/// True when the run reached the next 10%. In a log, a line each second hides everything else.
fn next_step(last: &mut i64, percent: f64) -> bool {
    let step = (percent / 10.0) as i64;
    let new = step > *last;
    *last = step.max(*last);
    new
}

impl Progress {
    fn new() -> Self {
        Progress {
            fs: FsBackupDelegate,
            last: Mutex::new(Instant::now()),
            bytes: AtomicU64::new(0),
            first: Mutex::new(None),
            step: (!std::io::stderr().is_terminal()).then(|| Mutex::new(-1)),
        }
    }
}

/// Copy what is in `src` into `dst`, and keep what else is in `dst`.
fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let to = dst.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &to)?;
        } else {
            // On APFS, this clones.
            std::fs::copy(e.path(), to)?;
        }
    }
    Ok(())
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
        Box::pin(async move {
            // rename(2) refuses a folder that is not empty, and the device means "replace".
            if from != to && to.is_dir() && from.exists() {
                self.fs.remove(to).await?;
            }
            self.fs.rename(from, to).await
        })
    }
    fn copy<'a>(&'a self, src: &'a Path, dst: &'a Path) -> Fut<'a, Result<(), IdeviceError>> {
        Box::pin(async move {
            if !src.is_dir() {
                return self.fs.copy(src, dst).await;
            }
            // FsBackupDelegate makes only the empty folder.
            copy_dir(src, dst).map_err(|e| IdeviceError::InternalError(format!("{e:#}")))
        })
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
        if p.session_bytes_done == 0 {
            return;
        }
        let (since, from) = *self.first.lock().unwrap().get_or_insert((Instant::now(), p.overall_progress.max(0.0)));
        if let Some(step) = &self.step {
            if p.overall_progress >= 0.0 && next_step(&mut step.lock().unwrap(), p.overall_progress) {
                let left = time_left(since.elapsed(), from, p.overall_progress);
                eprintln!("{:5.1}%  {:.2} GB{left}", p.overall_progress, p.session_bytes_done as f64 / 1e9);
            }
            return;
        }
        let mut last = self.last.lock().unwrap();
        if last.elapsed() < Duration::from_secs(1) {
            return;
        }
        *last = Instant::now();
        let gb = p.session_bytes_done as f64 / 1e9;
        if p.overall_progress >= 0.0 {
            let left = time_left(since.elapsed(), from, p.overall_progress);
            // A shorter line must not leave the end of the longer one.
            eprint!("\r{:5.1}%  {gb:.2} GB{left}\x1b[K", p.overall_progress);
        } else {
            eprint!("\r{gb:.2} GB");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use idevice::usbmuxd::Connection;

    /// ROOT with a new backup in the given state, and the previous one if `prev`.
    fn run_dirs(name: &str, state: &str, prev: bool) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("ibt-settle-{name}-{}", std::process::id()));
        let (dir, old) = (root.join("U"), root.join("U.prev"));
        std::fs::create_dir_all(&dir).unwrap();
        let status = plist::Dictionary::from_iter([("SnapshotState".to_string(), Value::from(state))]);
        plist::to_file_xml(dir.join("Status.plist"), &status).unwrap();
        if prev {
            std::fs::create_dir_all(&old).unwrap();
            std::fs::write(old.join("good"), "").unwrap();
        }
        (root, dir, old)
    }

    #[test]
    fn settle_keeps_a_finished_backup() {
        let (root, dir, prev) = run_dirs("finished", "finished", true);
        settle(&dir, &prev, true, Ok(()), delete).unwrap();
        assert!(dir.join("Status.plist").exists() && !prev.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn settle_restores_the_previous_backup_when_the_device_quit_early() {
        // The library returns Ok when the device disconnects in the middle.
        let (root, dir, prev) = run_dirs("quit", "uploading", true);
        let e = settle(&dir, &prev, true, Ok(()), delete).unwrap_err().to_string();
        assert!(e.contains("did not finish"), "{e}");
        assert!(dir.join("good").exists() && !prev.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn settle_restores_the_previous_backup_after_an_error() {
        let (root, dir, prev) = run_dirs("error", "uploading", true);
        assert_eq!(
            settle(&dir, &prev, true, Err(anyhow::anyhow!("stopped")), delete).unwrap_err().to_string(),
            "stopped"
        );
        assert!(dir.join("good").exists() && !prev.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn settle_restores_the_previous_backup_when_the_failed_one_cannot_be_deleted() {
        use std::os::unix::fs::PermissionsExt;
        let (root, dir, prev) = run_dirs("stuck", "uploading", true);
        // Nothing can be deleted from a read-only folder. On a real disk, Finder can write a
        // .DS_Store during the delete, and that also stops it.
        let stuck = dir.join("ab");
        std::fs::create_dir(&stuck).unwrap();
        std::fs::write(stuck.join("f"), "").unwrap();
        std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o555)).unwrap();
        let e = settle(&dir, &prev, true, Err(anyhow::anyhow!("stopped")), delete).unwrap_err().to_string();
        assert_eq!(e, "stopped", "the real error must show");
        assert!(dir.join("good").exists() && !prev.exists());
        for d in std::fs::read_dir(&root).unwrap() {
            let ab = d.unwrap().path().join("ab");
            if ab.exists() {
                std::fs::set_permissions(ab, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn settle_restores_before_the_slow_delete() {
        let (root, dir, prev) = run_dirs("order", "uploading", true);
        let deleted = std::cell::Cell::new(false);
        let _ = settle(&dir, &prev, true, Err(anyhow::anyhow!("stopped")), |t| {
            assert!(t.exists() && dir.join("good").exists() && !prev.exists(), "a stop here must cost nothing");
            deleted.set(true);
        });
        assert!(deleted.get());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_log_gets_one_line_for_each_10_percent() {
        let mut last = -1;
        let shown: Vec<f64> =
            [0.2, 0.9, 9.9, 10.1, 15.0, 34.0, 39.0, 100.0].into_iter().filter(|p| next_step(&mut last, *p)).collect();
        assert_eq!(shown, [0.2, 10.1, 34.0, 100.0]);
    }

    #[tokio::test]
    async fn delegate_moves_and_copies_folders() {
        let root = std::env::temp_dir().join(format!("ibt-delegate-{}", std::process::id()));
        let file = |p: &str| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "").unwrap();
        };
        let has = |p: &str| root.join(p).exists();
        let d = Progress::new();

        file("new/a");
        file("old/b");
        d.rename(&root.join("new"), &root.join("old")).await.unwrap();
        assert!(has("old/a") && !has("old/b") && !has("new"));
        // A bad request must not cost the folder that is there.
        d.rename(&root.join("missing"), &root.join("old")).await.unwrap_err();
        assert!(has("old/a"));

        file("src/sub/c");
        file("dst/keep");
        d.copy(&root.join("src"), &root.join("dst")).await.unwrap();
        assert!(has("dst/sub/c") && has("dst/keep") && has("src/sub/c"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn time_left_estimates() {
        let s = Duration::from_secs;
        assert_eq!(time_left(s(60), 0.0, 20.0), "  about 4 min left");
        assert_eq!(time_left(s(3600), 0.0, 25.0), "  about 3 h 0 min left");
        assert_eq!(time_left(s(60), 0.0, 90.0), "  less than 1 min left");
        // A resumed or incremental run can start above 0%.
        assert_eq!(time_left(s(60), 50.0, 60.0), "  about 4 min left");
        assert_eq!(time_left(s(10), 0.0, 20.0), "", "too early");
        assert_eq!(time_left(s(60), 5.0, 5.0), "", "no progress yet");
    }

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
        assert_eq!(summary(true, Some(&st(true)), 12_300_000_000), "full backup, 12.3 GB received");
        assert_eq!(summary(true, Some(&st(false)), 85_000_000), "incremental backup, 85 MB received");
        assert_eq!(summary(true, None, 0), "backup, 0 MB received");
        // A first backup of a real device said IsFullBackup = false.
        assert_eq!(summary(false, Some(&st(false)), 12_300_000_000), "full backup, 12.3 GB received");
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
