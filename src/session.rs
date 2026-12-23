//! What a Mac does around a mobilebackup2 run: Info.plist, the sync lock and the notifications.
//! The device sends the backup but none of these. The steps follow idevicebackup2.

use std::{
    io::IsTerminal,
    path::Path,
    time::{Duration, SystemTime},
};

use anyhow::{Result, bail};
use idevice::{
    IdeviceError, IdeviceService,
    afc::{
        AfcClient,
        errors::AfcError,
        file::OwnedFileDescriptor,
        opcode::{AfcFopenMode, AfcLockOp},
    },
    installation_proxy::InstallationProxyClient,
    lockdown::LockdownClient,
    notification_proxy::NotificationProxyClient,
    provider::{IdeviceProvider, UsbmuxdProvider},
};
use plist::{Dictionary, Value};

/// Take the lock that Finder takes for a sync, so the two never work on the device together. The
/// open file goes into `held` at once, so `unlock` can close it wherever the run stops. `held` stays
/// empty when the device has no lock to give.
pub async fn lock(p: &UsbmuxdProvider, afc: AfcClient, held: &mut Option<OwnedFileDescriptor>) -> Result<()> {
    post(p, "com.apple.itunes-mobdev.syncWillStart").await;
    let Ok(file) = afc.open_owned("/com.apple.itunes.lock_sync", AfcFopenMode::Rw).await else { return Ok(()) };
    let file = held.insert(file);
    post(p, "com.apple.itunes-mobdev.syncLockRequest").await;
    // 10 seconds, as idevicebackup2.
    for _ in 0..50 {
        match file.lock(AfcLockOp::ExclusiveLock).await {
            Ok(()) => {
                post(p, "com.apple.itunes-mobdev.syncDidStart").await;
                return Ok(());
            }
            Err(IdeviceError::Afc(AfcError::OpWouldBlock)) => tokio::time::sleep(Duration::from_millis(200)).await,
            Err(e) => bail!("could not get the sync lock: {e} (unlock the device and retry)"),
        }
    }
    bail!("device is busy with another sync or backup (check Finder)")
}

/// Release the lock and tell the device that the sync is over.
pub async fn unlock(p: &UsbmuxdProvider, held: Option<OwnedFileDescriptor>) {
    const WAIT: Duration = Duration::from_secs(5);
    if let Some(mut file) = held {
        match tokio::time::timeout(WAIT, file.lock(AfcLockOp::Unlock)).await {
            // An AFC error (no lock was taken) still leaves a file to close.
            Ok(Ok(()) | Err(IdeviceError::Afc(_))) => {
                let _ = tokio::time::timeout(WAIT, file.close()).await;
            }
            // The connection is gone (a restore ends with a reboot), and the lock with it. A drop
            // would print an error.
            _ => std::mem::forget(file),
        }
    }
    post(p, "com.apple.itunes-mobdev.syncDidFinish").await;
}

/// The notifications are a courtesy to the device: a failure or a device that left must not stop
/// or hang the run.
async fn post(p: &UsbmuxdProvider, name: &str) {
    let send = async { NotificationProxyClient::connect(p).await?.post_notification(name).await };
    let _ = tokio::time::timeout(Duration::from_secs(5), send).await;
}

/// Report the passcode question. Returns only when the user cancels on the device.
pub async fn watch(p: &UsbmuxdProvider) {
    const CANCEL: &str = "com.apple.itunes-client.syncCancelRequest";
    const ASKS: &str = "com.apple.LocalAuthentication.ui.presented";
    const ASKED: &str = "com.apple.LocalAuthentication.ui.dismissed";
    // Over the progress line. A log has none.
    let clear = if std::io::stderr().is_terminal() { "\r\x1b[K" } else { "" };
    let watch = async {
        let mut np = NotificationProxyClient::connect(p).await?;
        np.observe_notifications(&[CANCEL, ASKS, ASKED]).await?;
        loop {
            match np.receive_notification().await?.as_str() {
                CANCEL => return Ok::<_, IdeviceError>(()),
                ASKS => eprintln!("{clear}enter passcode on device"),
                ASKED => eprintln!("{clear}waiting for device..."),
                _ => {}
            }
        }
    };
    if watch.await.is_err() {
        // Without notifications the backup still works.
        std::future::pending::<()>().await;
    }
}

/// Info.plist for the backup folder. Finder lists backups by it, and a restore tool reads the apps
/// to install again from it.
pub async fn info_plist(p: &UsbmuxdProvider, afc: &mut AfcClient, guid: String) -> Result<Dictionary, IdeviceError> {
    let mut ld = LockdownClient::connect(p).await?;
    ld.start_session(&p.get_pairing_file().await?).await?;
    let mut f = Facts {
        root: ld.get_value(None, None).await?.into_dictionary().unwrap_or_default(),
        itunes_settings: ld.get_value(None, Some("com.apple.iTunes")).await.ok(),
        min_itunes: ld.get_value(Some("MinITunesVersion"), Some("com.apple.mobile.iTunes")).await.ok(),
        ..Default::default()
    };
    // ponytail: no PlaceholderIcon. It needs one more service and a request for each app, and is
    // only the picture on a waiting app.
    let mut opts = Dictionary::new();
    opts.insert("ApplicationType".into(), "User".into());
    let attrs = ["CFBundleIdentifier", "ApplicationSINF", "iTunesMetadata"];
    opts.insert("ReturnAttributes".into(), Value::Array(attrs.map(Value::from).to_vec()));
    f.apps = InstallationProxyClient::connect(p).await?.browse(Some(Value::Dictionary(opts))).await?;
    f.books = read(afc, "/Books/iBooksData2.plist").await;
    for name in ITUNES_FILES {
        if let Some(data) = read(afc, &format!("/iTunes_Control/iTunes/{name}")).await {
            f.itunes_files.push((name, data));
        }
    }
    Ok(build_info(&p.udid, guid, SystemTime::now(), f))
}

/// The app list of a backup, as the file that iOS installs apps from after a restore. `None` when
/// the backup has no list.
pub fn restore_apps(backup_dir: &Path) -> Option<Vec<u8>> {
    let info: Dictionary = plist::from_file(backup_dir.join("Info.plist")).ok()?;
    let apps = info.get("Applications")?.as_dictionary().filter(|a| !a.is_empty())?;
    let mut xml = vec![];
    plist::to_writer_xml(&mut xml, apps).ok()?;
    Some(xml)
}

const APPS_DIR: &str = "/iTunesRestore";
const APPS_FILE: &str = "/iTunesRestore/RestoreApplications.plist";

/// Send the app list. It must be there before the restore starts.
pub async fn send_apps(p: &UsbmuxdProvider, xml: &[u8]) -> Result<(), IdeviceError> {
    let mut afc = AfcClient::connect(p).await?;
    afc.mk_dir(APPS_DIR).await?;
    let mut file = afc.open(APPS_FILE, AfcFopenMode::Wr).await?;
    file.write_entire(xml).await?;
    file.close().await
}

/// After a failed restore, a list that stays would install apps with no data.
pub async fn remove_apps(p: &UsbmuxdProvider) {
    if let Ok(mut afc) = AfcClient::connect(p).await {
        let _ = afc.remove(APPS_FILE).await;
        let _ = afc.remove(APPS_DIR).await;
    }
}

const ITUNES_FILES: [&str; 11] = [
    "ApertureAlbumPrefs",
    "IC-Info.sidb",
    "IC-Info.sidv",
    "PhotosFolderAlbums",
    "PhotosFolderName",
    "PhotosFolderPrefs",
    "VoiceMemos.plist",
    "iPhotoAlbumPrefs",
    "iTunesApplicationIDs",
    "iTunesPrefs",
    "iTunesPrefs.plist",
];

/// Most devices have only some of these files.
async fn read(afc: &mut AfcClient, path: &str) -> Option<Vec<u8>> {
    let mut file = afc.open(path, AfcFopenMode::RdOnly).await.ok()?;
    let data = file.read_entire().await.ok();
    let _ = file.close().await;
    data
}

/// What the device told us for Info.plist.
#[derive(Default)]
struct Facts {
    /// Every lockdown value of the default domain.
    root: Dictionary,
    itunes_settings: Option<Value>,
    min_itunes: Option<Value>,
    apps: Vec<Value>,
    books: Option<Vec<u8>>,
    itunes_files: Vec<(&'static str, Vec<u8>)>,
}

fn build_info(udid: &str, guid: String, now: SystemTime, f: Facts) -> Dictionary {
    let mut out = Dictionary::new();
    for (key, from) in [
        ("Build Version", "BuildVersion"),
        ("Device Name", "DeviceName"),
        ("Display Name", "DeviceName"),
        ("ICCID", "IntegratedCircuitCardIdentity"),
        ("IMEI", "InternationalMobileEquipmentIdentity"),
        ("MEID", "MobileEquipmentIdentifier"),
        ("Phone Number", "PhoneNumber"),
        ("Product Type", "ProductType"),
        ("Product Version", "ProductVersion"),
        ("Serial Number", "SerialNumber"),
    ] {
        if let Some(v) = f.root.get(from) {
            out.insert(key.into(), v.clone());
        }
    }
    let (mut ids, mut apps) = (vec![], Dictionary::new());
    for app in f.apps.into_iter().filter_map(Value::into_dictionary) {
        let Some(id) = app.get("CFBundleIdentifier").and_then(Value::as_string) else { continue };
        ids.push(Value::from(id));
        // Only an app with its store data can be installed again.
        if let (Some(sinf), Some(meta)) = (app.get("ApplicationSINF"), app.get("iTunesMetadata")) {
            let entry = [("ApplicationSINF", sinf), ("iTunesMetadata", meta)];
            let entry: Dictionary = entry.into_iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
            apps.insert(id.into(), Value::Dictionary(entry));
        }
    }
    out.insert("Applications".into(), Value::Dictionary(apps));
    out.insert("Installed Applications".into(), Value::Array(ids));
    out.insert("GUID".into(), guid.into());
    // Whole seconds: Apple's parser refuses the file when a date has a fraction.
    let secs = now.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
    out.insert("Last Backup Date".into(), Value::Date((SystemTime::UNIX_EPOCH + Duration::from_secs(secs)).into()));
    out.insert("Target Identifier".into(), udid.into());
    out.insert("Target Type".into(), "Device".into());
    out.insert("Unique Identifier".into(), udid.to_uppercase().into());
    if let Some(b) = f.books {
        out.insert("iBooks Data 2".into(), Value::Data(b));
    }
    let files: Dictionary = f.itunes_files.into_iter().map(|(k, v)| (k.to_string(), Value::Data(v))).collect();
    out.insert("iTunes Files".into(), Value::Dictionary(files));
    out.insert("iTunes Settings".into(), f.itunes_settings.unwrap_or_else(|| Value::Dictionary(Dictionary::new())));
    out.insert("iTunes Version".into(), f.min_itunes.unwrap_or_else(|| "10.0.1".into()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict(items: &[(&str, &str)]) -> Dictionary {
        items.iter().map(|(k, v)| (k.to_string(), Value::from(*v))).collect()
    }

    #[test]
    fn restore_apps_is_the_applications_dictionary() {
        let dir = std::env::temp_dir().join(format!("ibt-apps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(restore_apps(&dir), None, "no Info.plist");
        let write = |apps: Dictionary| {
            let info = Dictionary::from_iter([("Applications".to_string(), Value::Dictionary(apps))]);
            plist::to_file_xml(dir.join("Info.plist"), &info).unwrap();
        };
        write(Dictionary::new());
        assert_eq!(restore_apps(&dir), None, "empty list");
        let apps = Dictionary::from_iter([("com.example.a".to_string(), Value::Dictionary(dict(&[("k", "v")])))]);
        write(apps.clone());
        assert_eq!(plist::from_bytes::<Dictionary>(&restore_apps(&dir).unwrap()).unwrap(), apps);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn info_plist_has_what_finder_and_restore_read() {
        let mut full = dict(&[("CFBundleIdentifier", "com.example.a")]);
        full.insert("ApplicationSINF".into(), Value::Data(vec![1]));
        full.insert("iTunesMetadata".into(), Value::Data(vec![2]));
        let facts = Facts {
            root: dict(&[
                ("DeviceName", "Test"),
                ("ProductVersion", "27.0"),
                ("BuildVersion", "1A1"),
                ("ProductType", "iPhone1,1"),
                ("SerialNumber", "S1"),
            ]),
            // The second app has no store data, as a developer build does.
            apps: vec![Value::Dictionary(full), Value::Dictionary(dict(&[("CFBundleIdentifier", "com.example.b")]))],
            itunes_files: vec![("iTunesPrefs", vec![3])],
            ..Default::default()
        };
        // Apple's parser refuses the whole file when a date has a fraction of a second.
        let now = SystemTime::UNIX_EPOCH + Duration::from_millis(1500);
        let i = build_info("00001234-00ab", "G".into(), now, facts);
        let text = |k: &str| i.get(k).and_then(Value::as_string);
        assert_eq!((text("Device Name"), text("Display Name")), (Some("Test"), Some("Test")));
        assert_eq!((text("Product Version"), text("Build Version")), (Some("27.0"), Some("1A1")));
        assert_eq!((text("Product Type"), text("Serial Number")), (Some("iPhone1,1"), Some("S1")));
        assert_eq!(
            (text("Target Identifier"), text("Unique Identifier")),
            (Some("00001234-00ab"), Some("00001234-00AB"))
        );
        assert_eq!((text("Target Type"), text("GUID")), (Some("Device"), Some("G")));
        assert_eq!(text("iTunes Version"), Some("10.0.1"));
        assert_eq!(i["Last Backup Date"].as_date().unwrap().to_xml_format(), "1970-01-01T00:00:01Z");
        assert_eq!(i["Installed Applications"].as_array().unwrap().len(), 2);
        let apps = i["Applications"].as_dictionary().unwrap();
        assert_eq!(apps.keys().collect::<Vec<_>>(), ["com.example.a"]);
        assert!(apps["com.example.a"].as_dictionary().unwrap().contains_key("ApplicationSINF"));
        assert_eq!(i["iTunes Files"].as_dictionary().unwrap()["iTunesPrefs"].as_data(), Some(&[3u8][..]));
        assert!(!i.contains_key("Phone Number"), "no value, no key");
    }
}
