//! End-to-end tests: build a small fake encrypted backup the way iOS does, then run the
//! `ibt` binary on it, from decrypt to repack. No real backup data is in the repo.

use std::{
    fs,
    os::darwin::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use aes_kw::{KeyInit, KwAes256};
use crabapple::backup::crypto::aes_encrypt_cbc_with_padding;
use plist::{Dictionary, Uid, Value};
use sha1::{Digest, Sha1};

const PASSWORD: &str = "test-password";
const MTIME: u64 = 1_700_000_000;
const BIRTH: u64 = 1_600_000_000;

const SUPERVISION: &str = "SysSharedContainerDomain-systemgroup.com.apple.configurationprofiles/Library/ConfigurationProfiles/CloudConfigurationDetails.plist";
const MANAGED: &str = "ManagedPreferencesDomain/mobile/com.apple.SystemConfiguration.plist";
const TWEAK: &str = "HomeDomain/Library/Preferences/net.myxxdev.mybloxx.plist";
const PREFS: &str = "HomeDomain/Library/Preferences/com.example.plist";
const APP_DOC: &str = "AppDomain-com.example.app/Documents/a.txt";
const ODD_NAME: &str = "AppDomain-com.example.app/Documents/tab\there.txt";
const ICLOUD: &str = "HomeDomain/Library/Mobile Documents/evicted.pdf";
const ORPHAN: &str = "AppDomain-com.gone.app/Documents/left.txt";
const KEYCHAIN: &str = "KeychainDomain/keychain-backup.plist";

enum Item {
    Dir,
    /// Contents and protection class.
    File(Vec<u8>, u32),
    /// iCloud file evicted from the device: an empty blob with Size 0.
    Evicted,
}

/// A temporary folder, removed when the test ends.
struct Tmp(PathBuf);

impl Tmp {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("ibt-e2e-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Fixed bytes from a label, so each run builds the same backup.
fn bytes(label: &str, n: usize) -> Vec<u8> {
    (0..).flat_map(|i: u32| Sha1::digest(format!("{label}{i}"))).take(n).collect()
}

fn wrap(kek: &[u8], key: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; key.len() + 8];
    KwAes256::new(kek.try_into().unwrap()).wrap_key(key, &mut out).unwrap();
    out
}

fn encrypt(data: &[u8], key: &[u8]) -> Vec<u8> {
    aes_encrypt_cbc_with_padding(data, &key.to_vec().into()).unwrap()
}

fn plist_xml(v: &Value) -> Vec<u8> {
    let mut out = vec![];
    plist::to_writer_xml(&mut out, v).unwrap();
    out
}

fn plist_bin(v: &Value) -> Vec<u8> {
    let mut out = vec![];
    plist::to_writer_binary(&mut out, v).unwrap();
    out
}

fn dict(pairs: Vec<(&str, Value)>) -> Value {
    Value::Dictionary(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect::<Dictionary>())
}

/// The keybag is a list of TLV records: 4-byte tag, 4-byte big-endian length, value.
fn tlv(out: &mut Vec<u8>, tag: &[u8; 4], value: &[u8]) {
    out.extend(tag);
    out.extend((value.len() as u32).to_be_bytes());
    out.extend(value);
}

/// The MBFile record that Manifest.db keeps for each entry, as an NSKeyedArchiver plist.
fn mbfile(mode: u64, size: u64, class: u32, key: Option<Vec<u8>>) -> Vec<u8> {
    let mut root = vec![
        ("LastModified", Value::Integer(MTIME.into())),
        ("LastStatusChange", Value::Integer(MTIME.into())),
        ("Birth", Value::Integer(BIRTH.into())),
        ("Flags", Value::Integer(0.into())),
        ("GroupID", Value::Integer(501.into())),
        ("UserID", Value::Integer(501.into())),
        ("InodeNumber", Value::Integer(1.into())),
        ("Mode", Value::Integer(mode.into())),
        ("Size", Value::Integer(size.into())),
        ("ProtectionClass", Value::Integer(class.into())),
    ];
    let key_obj = key.map(|k| {
        root.push(("EncryptionKey", Value::Uid(Uid::new(2))));
        dict(vec![("NS.data", Value::Data(k))])
    });
    let objects: Vec<Value> = [Value::String("$null".into()), dict(root)].into_iter().chain(key_obj).collect();
    plist_bin(&dict(vec![
        ("$version", Value::Integer(100000.into())),
        ("$archiver", Value::String("NSKeyedArchiver".into())),
        ("$top", dict(vec![("root", Value::Uid(Uid::new(1)))])),
        ("$objects", Value::Array(objects)),
    ]))
}

/// A keychain item header: version, then protection class, both little-endian u32.
fn keychain_item(class: u32) -> Value {
    let mut data = 7u32.to_le_bytes().to_vec();
    data.extend(class.to_le_bytes());
    data.extend(bytes("item", 48));
    dict(vec![("v_Data", Value::Data(data))])
}

fn contents() -> Vec<(String, Item)> {
    let p = |s: &str| s.to_string();
    let file = |v: &Value| Item::File(plist_bin(v), 3);
    vec![
        (p("HomeDomain/Library"), Item::Dir),
        (p("HomeDomain/Library/Preferences"), Item::Dir),
        (p(PREFS), file(&dict(vec![("Keep", Value::Boolean(true))]))),
        (p(TWEAK), file(&dict(vec![("enabled", Value::Boolean(true))]))),
        (
            p(MANAGED),
            file(&dict(vec![(
                "Proxies",
                dict(vec![("ProxyAutoConfigURLString", Value::String("https://mybloxx.example/proxy.pac".into()))]),
            )])),
        ),
        (p(SUPERVISION), file(&dict(vec![("IsSupervised", Value::Boolean(true))]))),
        (
            p(KEYCHAIN),
            file(&dict(vec![
                ("genp", Value::Array(vec![keychain_item(7), keychain_item(9)])),
                ("inet", Value::Array(vec![keychain_item(10)])),
            ])),
        ),
        (p("AppDomain-com.example.app/Documents"), Item::Dir),
        (p("CameraRollDomain/Media"), Item::Dir),
        (p(APP_DOC), Item::File(b"hello from the app".to_vec(), 1)),
        (p(ODD_NAME), Item::File(b"odd".to_vec(), 4)),
        (p(ICLOUD), Item::Evicted),
        (p(ORPHAN), Item::File(b"no app owns this".to_vec(), 3)),
    ]
}

/// Write an encrypted backup to `dir`, the way iOS does.
fn make_backup(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    // One round of each PBKDF2 pass keeps the test fast. Real backups use millions.
    let (dpsl, salt) = (bytes("dpsl", 20), bytes("salt", 20));
    let mut pw = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(PASSWORD.as_bytes(), &dpsl, 1, &mut pw);
    let mut master = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha1>(&pw, &salt, 1, &mut master);

    let class_key = |c: u32| bytes(&format!("class{c}"), 32);
    let mut bag = vec![];
    tlv(&mut bag, b"VERS", &3u32.to_be_bytes());
    tlv(&mut bag, b"TYPE", &1u32.to_be_bytes());
    tlv(&mut bag, b"UUID", &bytes("bag", 16));
    tlv(&mut bag, b"WRAP", &0u32.to_be_bytes());
    tlv(&mut bag, b"SALT", &salt);
    tlv(&mut bag, b"ITER", &1u32.to_be_bytes());
    tlv(&mut bag, b"DPSL", &dpsl);
    tlv(&mut bag, b"DPIC", &1u32.to_be_bytes());
    for c in 1..=4u32 {
        tlv(&mut bag, b"UUID", &bytes(&format!("uuid{c}"), 16));
        tlv(&mut bag, b"CLAS", &c.to_be_bytes());
        // 2: wrapped with the password key only (no device key).
        tlv(&mut bag, b"WRAP", &2u32.to_be_bytes());
        tlv(&mut bag, b"KTYP", &0u32.to_be_bytes());
        tlv(&mut bag, b"WPKY", &wrap(&master, &class_key(c)));
    }

    let db_path = dir.join("plain-Manifest.db");
    let db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT, flags INTEGER, file BLOB);
         CREATE TABLE Properties (key TEXT PRIMARY KEY, value BLOB);",
    )
    .unwrap();
    for (name, item) in contents() {
        let (domain, path) = name.split_once('/').unwrap();
        let id = hex(&Sha1::digest(format!("{domain}-{path}")));
        let (flags, record) = match &item {
            Item::Dir => (2, mbfile(0o40755, 0, 0, None)),
            Item::Evicted => {
                write_blob(dir, &id, &[]);
                (1, mbfile(0o100644, 0, 3, Some(file_key(3, &wrap(&class_key(3), &bytes(&id, 32))))))
            }
            Item::File(data, class) => {
                let key = bytes(&id, 32);
                write_blob(dir, &id, &encrypt(data, &key));
                let wrapped = file_key(*class, &wrap(&class_key(*class), &key));
                (1, mbfile(0o100644, data.len() as u64, *class, Some(wrapped)))
            }
        };
        db.execute("INSERT INTO Files VALUES (?1, ?2, ?3, ?4, ?5)", rusqlite::params![id, domain, path, flags, record])
            .unwrap();
    }
    drop(db);
    let manifest_key = bytes("manifest", 32);
    fs::write(dir.join("Manifest.db"), encrypt(&fs::read(&db_path).unwrap(), &manifest_key)).unwrap();
    fs::remove_file(&db_path).unwrap();

    let s = |v: &str| Value::String(v.into());
    let manifest = dict(vec![
        ("IsEncrypted", Value::Boolean(true)),
        ("Version", s("10.0")),
        ("BackupKeyBag", Value::Data(bag)),
        ("ManifestKey", Value::Data(file_key(4, &wrap(&class_key(4), &manifest_key)))),
        (
            "Lockdown",
            dict(vec![
                ("BuildVersion", s("22A1")),
                ("DeviceName", s("Test Phone")),
                ("ProductType", s("iPhone1,1")),
                ("ProductVersion", s("18.0")),
                ("SerialNumber", s("TEST")),
                ("UniqueDeviceID", s("0000-TEST")),
            ]),
        ),
        ("Applications", dict(vec![("com.example.app", dict(vec![("ContainerContentClass", s("Data/Application"))]))])),
    ]);
    fs::write(dir.join("Manifest.plist"), plist_xml(&manifest)).unwrap();
    fs::write(dir.join("Info.plist"), plist_xml(&dict(vec![("Device Name", s("Test Phone"))]))).unwrap();
    fs::write(dir.join("Status.plist"), plist_xml(&dict(vec![("SnapshotState", s("finished"))]))).unwrap();
}

/// Protection class as little-endian u32, then the wrapped key.
fn file_key(class: u32, wrapped: &[u8]) -> Vec<u8> {
    let mut k = class.to_le_bytes().to_vec();
    k.extend(wrapped);
    k
}

fn write_blob(dir: &Path, id: &str, data: &[u8]) {
    fs::create_dir_all(dir.join(&id[..2])).unwrap();
    fs::write(dir.join(&id[..2]).join(id), data).unwrap();
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn ibt(backup: &Path, args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_ibt"))
        .arg("-b")
        .arg(backup)
        .args(args)
        .env("IBT_PASSWORD", PASSWORD)
        .env_remove("IBT_PASSWORD_FILE")
        .env_remove("IBT_TMPDIR")
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    eprintln!("$ ibt {args:?}\n{}{}", text(&out.stdout), text(&out.stderr));
    out
}

/// Run ibt with no password and no stdin: a prompt would fail the test.
fn ibt_nopw(dir: &Path, args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_ibt"))
        .arg("-b")
        .arg(dir)
        .args(args)
        .env_remove("IBT_PASSWORD")
        .env_remove("IBT_PASSWORD_FILE")
        .env_remove("IBT_TMPDIR")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    eprintln!("$ ibt {args:?}\n{}{}", text(&out.stdout), text(&out.stderr));
    out
}

fn ok_nopw(dir: &Path, args: &[&str]) -> String {
    let out = ibt_nopw(dir, args);
    assert!(out.status.success(), "ibt {args:?} failed");
    String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
}

/// Run ibt, require failure, and require `msg` on stderr.
fn assert_fails(backup: &Path, args: &[&str], msg: &str) {
    let out = ibt(backup, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "ibt {args:?} must fail");
    assert!(err.contains(msg), "stderr of {args:?} lacks {msg:?}: {err}");
}

/// Run ibt, require success, return stdout and stderr together.
fn ok(backup: &Path, args: &[&str]) -> String {
    let out = ibt(backup, args);
    assert!(out.status.success(), "ibt {args:?} failed");
    String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
}

fn fixture(t: &Tmp) -> PathBuf {
    let b = t.0.join("backup");
    make_backup(&b);
    b
}

#[test]
fn open_and_list() {
    let t = Tmp::new("open");
    let b = fixture(&t);
    let info = ok(&b, &["info"]);
    assert!(info.contains("Test Phone") && info.contains("encrypted: true"), "{info}");
    // -b also works after the command, and a wrong folder fails before any password is read.
    let ls = String::from_utf8_lossy(
        &Command::new(env!("CARGO_BIN_EXE_ibt"))
            .args(["ls", "-b"])
            .arg(&b)
            .env("IBT_PASSWORD", PASSWORD)
            .output()
            .unwrap()
            .stdout,
    )
    .into_owned();
    let not = Command::new(env!("CARGO_BIN_EXE_ibt"))
        .args(["info", "-b"])
        .arg(&t.0)
        .env_remove("IBT_PASSWORD")
        .env("IBT_PASSWORD_FILE", "/nonexistent")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&not.stderr).contains("is not a backup folder"), "{not:?}");
    assert!(ls.contains(APP_DOC) && ls.contains(KEYCHAIN));

    let wrong =
        Command::new(env!("CARGO_BIN_EXE_ibt")).arg("-b").arg(&b).arg("info").env("IBT_PASSWORD", "nope").output();
    assert!(!wrong.unwrap().status.success(), "a wrong password must fail");

    // restore opens the backup before it looks for a device, so a wrong password stops it before the erase.
    let r =
        Command::new(env!("CARGO_BIN_EXE_ibt")).arg("restore").arg(&b).env("IBT_PASSWORD", "nope").output().unwrap();
    assert!(!r.status.success() && String::from_utf8_lossy(&r.stderr).contains("open backup"));
}

#[test]
fn scan_needs_a_pattern() {
    let t = Tmp::new("scan");
    let b = fixture(&t);
    // No pattern, or an empty one, would decrypt every file for nothing.
    for args in [&["scan"][..], &["scan", ""]] {
        assert!(!ibt(&b, args).status.success(), "{args:?} must fail");
    }
    assert!(ok(&b, &["scan", "mybloxx"]).contains(MANAGED));
}

#[test]
fn verify_finds_missing_and_extra() {
    let t = Tmp::new("verify");
    let b = fixture(&t);
    let out = ok(&b, &["verify"]);
    assert!(out.contains("0 missing, 0 extra"), "{out}");
    assert!(out.contains("1 iCloud-only"), "{out}");
    assert!(out.contains("encrypted: yes") && out.contains("byte-identical"), "{out}");

    let id = hex(&Sha1::digest(APP_DOC.replacen('/', "-", 1)));
    fs::write(b.join(&id[..2]).join("stray"), b"x").unwrap();
    let out = ok(&b, &["verify"]);
    assert!(out.contains(&format!("extra    {}/stray", &id[..2])), "{out}");

    fs::remove_file(b.join(&id[..2]).join(&id)).unwrap();
    let out = ibt(&b, &["verify"]);
    assert!(!out.status.success(), "verify must fail when a file is missing");
    assert!(String::from_utf8_lossy(&out.stdout).contains(&format!("missing  {id}")));
}

#[test]
fn extract_keeps_data_names_and_dates() {
    let t = Tmp::new("extract");
    let b = fixture(&t);
    let out = t.0.join("out");
    ok(&b, &["extract", out.to_str().unwrap()]);
    let files = out.join("files");

    assert_eq!(fs::read(files.join(APP_DOC)).unwrap(), b"hello from the app");
    assert_eq!(fs::read(files.join(ODD_NAME)).unwrap(), b"odd");
    assert!(!files.join(ICLOUD).exists(), "an evicted iCloud file has no data");
    for f in ["Manifest.plist", "Info.plist", "Status.plist", "Manifest.db", "index.tsv"] {
        assert!(out.join(f).exists(), "{f} missing from the export");
    }
    // The export's Manifest.db is the decrypted one: SQLite can open it.
    let db = rusqlite::Connection::open(out.join("Manifest.db")).unwrap();
    let n: i64 = db.query_row("SELECT count(*) FROM Files", [], |r| r.get(0)).unwrap();
    assert_eq!(n as usize, contents().len());

    let m = fs::metadata(files.join(APP_DOC)).unwrap();
    assert_eq!(m.st_mtime() as u64, MTIME);
    assert_eq!(m.st_birthtime() as u64, BIRTH);
    assert_eq!(fs::metadata(files.join("HomeDomain/Library")).unwrap().st_mtime() as u64, MTIME);

    let index = fs::read_to_string(out.join("index.tsv")).unwrap();
    assert_eq!(index.lines().count(), contents().len() + 1);
    assert!(index.contains("tab\\there.txt"), "a tab in a name must be escaped");
    assert!(index.lines().any(|l| l.starts_with("not-local\t") && l.ends_with("evicted.pdf")));
}

#[test]
fn backup_commands_refuse_extract_folder() {
    let t = Tmp::new("refuse");
    let b = fixture(&t);
    let out = t.0.join("out");
    ok(&b, &["extract", out.to_str().unwrap()]);
    let r = ibt(&out, &["verify"]);
    let err = String::from_utf8_lossy(&r.stderr);
    assert!(!r.status.success());
    assert!(err.contains("is an extract folder") && err.contains("verify needs a backup folder"), "{err}");
}

#[test]
fn read_only_commands_take_extract_folder() {
    let t = Tmp::new("readonly");
    let b = fixture(&t);
    let ex = t.0.join("ex");
    ok(&b, &["extract", ex.to_str().unwrap()]);
    assert_eq!(ok_nopw(&ex, &["ls"]), ok(&b, &["ls"]));
    let d = ["ls", "--domain", "AppDomain-*"];
    assert_eq!(ok_nopw(&ex, &d), ok(&b, &d));
    assert!(ok_nopw(&ex, &["scan", "mybloxx"]).contains(MANAGED));
    let info = ok_nopw(&ex, &["info"]);
    assert!(info.contains("Test Phone") && info.contains("encrypted: no (extract folder)"), "{info}");
    let line = |t: &str| t.lines().find(|l| l.starts_with("domain types:")).map(String::from);
    let want = line(&ok(&b, &["info"]));
    // Counted by hand: Home, ManagedPreferences, SysSharedContainer, Keychain, App, CameraRoll.
    assert_eq!(want.as_deref(), Some("domain types: 6"));
    assert_eq!(line(&info), want, "{info}");
    // index.tsv does not record the protection class.
    let long = ok_nopw(&ex, &["ls", "-l", "--kind", "file"]);
    assert!(!long.is_empty() && long.lines().all(|l| l.contains(" p- ")), "{long}");
}

#[test]
fn empty_selection_fails_fast() {
    let t = Tmp::new("empty");
    let b = fixture(&t);
    let o = t.0.join("o");
    let o = o.to_str().unwrap();
    assert_fails(&b, &["ls", "nomatch-xyz"], "no entries match");
    assert_fails(&b, &["extract", o, "nomatch-xyz"], "no entries match");
    assert!(!Path::new(o).exists(), "nothing is written");
    assert_fails(&b, &["scan", "x", "--domain", "NoSuchDomain"], "--domain NoSuchDomain matches no files");
    assert_fails(&b, &["scan", "x", "--max-size", "1"], "none under --max-size 1");
    // A domain that holds only folders has no files to scan: not the size filter's fault.
    assert_fails(&b, &["scan", "x", "--domain", "CameraRollDomain"], "--domain CameraRollDomain matches no files");
    // An OUT that already exists is not ours to remove.
    let pre = t.0.join("pre");
    fs::create_dir(&pre).unwrap();
    assert_fails(&b, &["extract", pre.to_str().unwrap(), "nomatch-xyz"], "no entries match");
    assert!(pre.is_dir() && fs::read_dir(&pre).unwrap().next().is_none(), "pre-existing OUT must stay, empty");
    // A real search with no hit is a result, not an error.
    assert!(ok(&b, &["scan", "nomatch-xyz"]).contains("0 files matched"));
}

#[test]
fn audit_backup_and_export() {
    let t = Tmp::new("audit");
    let b = fixture(&t);
    let out = t.0.join("out");
    ok(&b, &["extract", out.to_str().unwrap()]);
    for dir in [&b, &out] {
        let a = ok(dir, &["audit", "--all"]);
        assert!(a.contains("3 items. 2 are \"this device only\""), "{a}");
        assert!(a.contains(MANAGED), "{a}");
        assert!(a.contains("com.gone.app"), "orphan app data: {a}");
        assert!(a.contains("IsSupervised"), "{a}");
    }
}

#[test]
fn repack_with_detect_then_reread() {
    let t = Tmp::new("repack");
    let b = fixture(&t);
    let clean = t.0.join("clean");
    // TWEAK is also on the mybloxx rule's list: an overlap must not fail.
    let out =
        ok(&b, &["repack", clean.to_str().unwrap(), "--detect", "mybloxx", "--delete", ORPHAN, "--delete", TWEAK]);
    assert!(out.contains("verified:"), "{out}");

    // The output is a complete backup in its own right.
    assert!(ok(&clean, &["verify"]).contains("0 missing, 0 extra"));
    let ex = t.0.join("ex");
    ok(&clean, &["extract", ex.to_str().unwrap()]);
    let files = ex.join("files");
    for gone in [TWEAK, MANAGED, ORPHAN] {
        assert!(!files.join(gone).exists(), "{gone} should be deleted");
    }
    let sup: Value = plist::from_file(files.join(SUPERVISION)).unwrap();
    assert_eq!(sup.as_dictionary().unwrap()["IsSupervised"], Value::Boolean(false));
    assert_eq!(fs::read(files.join(APP_DOC)).unwrap(), b"hello from the app");

    // The source is unchanged.
    assert!(ok(&b, &["ls"]).contains(TWEAK));
}

#[test]
fn repack_edit_and_refusals() {
    let t = Tmp::new("edit");
    let b = fixture(&t);
    let out = t.0.join("out");
    ok(
        &b,
        &["repack", out.to_str().unwrap(), "--edit", &format!("{PREFS}:Added=42"), "--edit", &format!("{PREFS}:Keep")],
    );
    let ex = t.0.join("ex");
    ok(&out, &["extract", ex.to_str().unwrap()]);
    let v: Value = plist::from_file(ex.join("files").join(PREFS)).unwrap();
    assert_eq!(v.as_dictionary().unwrap().get("Added"), Some(&Value::Integer(42.into())));
    assert!(v.as_dictionary().unwrap().get("Keep").is_none());

    // Never overwrite, and leave nothing behind on a bad plan.
    assert!(!ibt(&b, &["repack", out.to_str().unwrap(), "--delete", ORPHAN]).status.success());
    let bad = t.0.join("bad");
    assert!(!ibt(&b, &["repack", bad.to_str().unwrap(), "--delete", "NoSuchDomain/x"]).status.success());
    assert!(!bad.exists(), "a failed repack must remove its output");
}

/// Structure facts of an extracted backup, by category. Names and types only, never values,
/// so the test output holds no private data.
fn shape(ex: &Path) -> std::collections::BTreeMap<&'static str, std::collections::BTreeSet<String>> {
    use std::collections::{BTreeMap, BTreeSet};
    let kind = |v: &Value| format!("{v:?}").split('(').next().unwrap().to_string();
    let keys = |v: &Value| -> BTreeSet<String> {
        v.as_dictionary().map(|d| d.iter().map(|(k, v)| format!("{k}: {}", kind(v))).collect()).unwrap_or_default()
    };
    let mut s: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();

    let m: Value = plist::from_file(ex.join("Manifest.plist")).unwrap();
    let md = m.as_dictionary().unwrap();
    s.insert("Manifest.plist keys", keys(&m));
    s.insert("Lockdown keys", keys(&md["Lockdown"]));
    let mk = md["ManifestKey"].as_data().unwrap();
    s.insert(
        "ManifestKey",
        [format!("class {}, {} bytes", u32::from_le_bytes(mk[..4].try_into().unwrap()), mk.len())].into(),
    );

    // Keybag: header tags, then for each class record its tags and WRAP value.
    let bag = md["BackupKeyBag"].as_data().unwrap();
    let (mut i, mut class_seen, mut rec) = (0, false, vec![]);
    let (mut head, mut classes) = (BTreeSet::new(), BTreeSet::new());
    while i + 8 <= bag.len() {
        let tag = String::from_utf8_lossy(&bag[i..i + 4]).into_owned();
        let len = u32::from_be_bytes(bag[i + 4..i + 8].try_into().unwrap()) as usize;
        let val = &bag[i + 8..i + 8 + len];
        i += 8 + len;
        // The first UUID belongs to the bag. Each later UUID starts a class record.
        if tag == "UUID" && head.iter().any(|h: &String| h.starts_with("UUID")) {
            class_seen = true;
        }
        if !class_seen {
            head.insert(format!("{tag} ({len} bytes)"));
            continue;
        }
        rec.push(match tag.as_str() {
            "CLAS" | "WRAP" | "KTYP" => format!("{tag}={}", u32::from_be_bytes(val.try_into().unwrap())),
            _ => format!("{tag} ({len} bytes)"),
        });
        if tag == "WPKY" || tag == "PBKY" {
            // Only the classes the fake backup has: 1-4.
            if rec.iter().any(|r| ["CLAS=1", "CLAS=2", "CLAS=3", "CLAS=4"].contains(&r.as_str())) {
                classes.insert(rec.join(" "));
            }
            rec.clear();
        }
    }
    s.insert("keybag header", head);
    s.insert("keybag classes 1-4", classes);

    let db = rusqlite::Connection::open(ex.join("Manifest.db")).unwrap();
    let cols = |t: &str| -> BTreeSet<String> {
        let mut q = db.prepare(&format!("PRAGMA table_info({t})")).unwrap();
        q.query_map([], |r| Ok(format!("{t}.{} {}", r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    s.insert("Manifest.db columns", cols("Files").union(&cols("Properties")).cloned().collect());

    // MBFile records: the keys of the root object, for one file and one folder.
    for (flags, name) in [(1, "MBFile keys (file)"), (2, "MBFile keys (folder)")] {
        let blob: Vec<u8> =
            db.query_row("SELECT file FROM Files WHERE flags = ?1 LIMIT 1", [flags], |r| r.get(0)).unwrap();
        let v: Value = plist::from_bytes(&blob).unwrap();
        let mut k = keys(&v);
        let objs = v.as_dictionary().unwrap()["$objects"].as_array().unwrap();
        k.extend(keys(&objs[1]).into_iter().map(|x| format!("root.{x}")));
        if let Some(Value::Uid(u)) = objs[1].as_dictionary().unwrap().get("EncryptionKey") {
            let data = objs[u.get() as usize].as_dictionary().unwrap()["NS.data"].as_data().unwrap();
            k.insert(format!("EncryptionKey.NS.data ({} bytes)", data.len()));
        }
        s.insert(name, k);
    }

    // Keychain: table names, item keys, and header version numbers.
    let kc: Value = plist::from_file(ex.join("files").join(KEYCHAIN)).unwrap();
    let mut items = BTreeSet::new();
    for (t, arr) in kc.as_dictionary().unwrap() {
        items.insert(format!("table {t}"));
        for it in arr.as_array().into_iter().flatten() {
            let d = it.as_dictionary().unwrap();
            if let Some(v) = d.get("v_Data").and_then(Value::as_data) {
                items.insert(format!("version {}", u32::from_le_bytes(v[..4].try_into().unwrap())));
            }
        }
    }
    s.insert("keychain", items);
    s
}

/// The fake backup must look like a real one. Point IBT_REAL_BACKUP at a real backup
/// (and set IBT_PASSWORD or IBT_PASSWORD_FILE) to run it. The decrypted Manifest.db and
/// keychain go to IBT_TMPDIR if set, else the system temp folder, and are deleted after.
#[test]
fn generator_matches_real_backup() {
    let Some(real) = std::env::var_os("IBT_REAL_BACKUP") else {
        eprintln!("skipped: set IBT_REAL_BACKUP to compare the fake backup with a real one");
        return;
    };
    let base = std::env::var_os("IBT_TMPDIR").map_or_else(std::env::temp_dir, PathBuf::from);
    let t = Tmp(base.join(format!("ibt-e2e-{}-real", std::process::id())));
    fs::create_dir_all(&t.0).unwrap();
    let real_ex = t.0.join("real");
    let out = Command::new(env!("CARGO_BIN_EXE_ibt"))
        .arg("-b")
        .arg(&real)
        .args(["extract", real_ex.to_str().unwrap(), KEYCHAIN])
        .output()
        .unwrap();
    assert!(out.status.success(), "extract of the real backup failed: {}", String::from_utf8_lossy(&out.stderr));

    let b = fixture(&t);
    let fake_ex = t.0.join("fake");
    ok(&b, &["extract", fake_ex.to_str().unwrap(), KEYCHAIN]);

    let (real, fake) = (shape(&real_ex), shape(&fake_ex));
    let mut bad = vec![];
    for (cat, facts) in &fake {
        for f in facts.difference(&real[cat]) {
            bad.push(format!("{cat}: fake has \"{f}\", real does not"));
        }
        for f in real[cat].difference(facts) {
            eprintln!("note  {cat}: real has \"{f}\", fake does not");
        }
    }
    assert!(bad.is_empty(), "the fake backup differs from the real one:\n{}", bad.join("\n"));
}
