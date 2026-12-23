//! End-to-end tests: build a small fake encrypted backup the way iOS does, then run the
//! `ibt` binary on it, from decrypt to repack. No real backup data is in the repo.

use std::{
    fs,
    os::darwin::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, UNIX_EPOCH},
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

/// DER: tag, length (short or long form), body.
fn der(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match body.len() {
        n if n < 128 => out.push(n as u8),
        n => {
            let len: Vec<u8> = (n as u32).to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
            out.push(0x80 | len.len() as u8);
            out.extend(len);
        }
    }
    out.extend(body);
    out
}

/// A DER INTEGER, shortest two's complement form.
fn der_int(n: u32) -> Vec<u8> {
    let b = [0].into_iter().chain(n.to_be_bytes()).collect::<Vec<_>>();
    let i = (0..4).find(|&i| !(b[i] == 0 && b[i + 1] < 0x80)).unwrap_or(4);
    der(0x02, &b[i..])
}

/// A keychain item as iOS writes it to keychain-backup.plist (version 3): version, class and
/// wrapped key length (u32 LE), the item key wrapped with the class key, then the attributes
/// (a DER SET of SEQUENCE {UTF8String key, value}) in AES-256-GCM with no IV and the tag at the end.
fn keychain_item(class: u32, attrs: &[(&str, Vec<u8>)]) -> Value {
    use aes_gcm::aead::{Aead, consts::U0};
    let plain = der(
        0x31,
        &attrs.iter().flat_map(|(k, v)| der(0x30, &[der(0x0c, k.as_bytes()), v.clone()].concat())).collect::<Vec<_>>(),
    );
    let key = bytes(&format!("item{class}{}", attrs.len()), 32);
    let gcm = <aes_gcm::AesGcm<aes_gcm::aes::Aes256, U0> as aes_gcm::KeyInit>::new(key.as_slice().try_into().unwrap());
    let wrapped = wrap(&class_key(class), &key);
    let mut data = 3u32.to_le_bytes().to_vec();
    data.extend(class.to_le_bytes());
    data.extend((wrapped.len() as u32).to_le_bytes());
    data.extend(wrapped);
    data.extend(gcm.encrypt(&Default::default(), plain.as_slice()).unwrap());
    dict(vec![("v_Data", Value::Data(data)), ("v_PersistentRef", Value::Data(bytes("ref", 12)))])
}

/// The keychain item with another version number in its header.
fn version(v: u32, mut item: Value) -> Value {
    let Some(Value::Data(d)) = item.as_dictionary_mut().and_then(|d| d.get_mut("v_Data")) else { unreachable!() };
    d[..4].copy_from_slice(&v.to_le_bytes());
    item
}

/// A website password (`inet`) saved in the Passwords app, with fake values only.
fn inet(class: u32, host: &str, user: &str, pass: &str, ptcl: &[u8; 4], port: u32, path: &str) -> Value {
    inet_in("com.apple.password-manager", class, host, user, pass, ptcl, port, path)
}

/// An `inet` item in the access group `agrp`.
#[allow(clippy::too_many_arguments)]
fn inet_in(agrp: &str, class: u32, host: &str, user: &str, pass: &str, ptcl: &[u8; 4], port: u32, path: &str) -> Value {
    let s = |v: &str| der(0x0c, v.as_bytes());
    keychain_item(
        class,
        &[
            ("agrp", s(agrp)),
            ("cdat", der(0x18, b"20240301100000.000Z")),
            ("srvr", s(host)),
            ("acct", s(user)),
            ("ptcl", der_int(u32::from_be_bytes(*ptcl))),
            ("port", der_int(port)),
            ("path", s(path)),
            ("v_Data", der(0x04, pass.as_bytes())),
        ],
    )
}

/// Each class key, the same in the keybag and in the items it protects.
fn class_key(c: u32) -> Vec<u8> {
    bytes(&format!("class{c}"), 32)
}

/// A SQLite database built from `sql`, as bytes.
fn sqlite_bytes(sql: &str) -> Vec<u8> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("ibt-e2e-{}-{n}.db", std::process::id()));
    let _ = fs::remove_file(&path);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(sql).unwrap();
    drop(db);
    let data = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    data
}

const ADDRESS_BOOK: &str = "HomeDomain/Library/AddressBook/AddressBook.sqlitedb";
const ADDRESS_IMAGES: &str = "HomeDomain/Library/AddressBook/AddressBookImages.sqlitedb";

/// Alice has a phone, an email, a URL, an address and a full-size photo. Bob has only an email, a
/// comma in his name and a thumbnail.
fn address_book() -> Vec<u8> {
    sqlite_bytes(
        "CREATE TABLE ABPerson (ROWID INTEGER PRIMARY KEY, First TEXT, Last TEXT, Middle TEXT, Prefix TEXT,
             Suffix TEXT, Organization TEXT, Department TEXT, Nickname TEXT, Note TEXT, Birthday TEXT, JobTitle TEXT);
         CREATE TABLE ABMultiValue (UID INTEGER PRIMARY KEY, record_id INTEGER, property INTEGER,
             identifier INTEGER, label INTEGER, value TEXT);
         CREATE TABLE ABMultiValueLabel (value TEXT);
         CREATE TABLE ABMultiValueEntry (parent_id INTEGER, key INTEGER, value TEXT);
         CREATE TABLE ABMultiValueEntryKey (value TEXT);
         INSERT INTO ABPerson VALUES (1, 'Alice', 'Smith', NULL, NULL, NULL, 'Acme', 'R&D', 'Al',
             'line1' || char(10) || 'line2, ok', '31536000', 'Engineer');
         INSERT INTO ABPerson VALUES (2, 'Bob, Jr.', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
         INSERT INTO ABMultiValueLabel VALUES ('_$!<Mobile>!$_'), ('_$!<Home>!$_');
         INSERT INTO ABMultiValueEntryKey VALUES ('Street'), ('City'), ('State'), ('ZIP'), ('Country');
         INSERT INTO ABMultiValue VALUES (1, 1, 3, 0, 1, '+1 (555) 010-1234');
         INSERT INTO ABMultiValue VALUES (2, 1, 4, 0, 2, 'alice@example.com');
         INSERT INTO ABMultiValue VALUES (3, 1, 22, 0, NULL, 'https://example.com/alice');
         INSERT INTO ABMultiValue VALUES (4, 1, 5, 0, 2, NULL);
         INSERT INTO ABMultiValue VALUES (5, 2, 4, 0, NULL, 'Bob@Example.com');
         INSERT INTO ABMultiValueEntry VALUES (4, 1, '1 Main St'), (4, 2, 'Springfield'), (4, 4, '12345'), (4, 5, 'US');",
    )
}

fn address_images() -> Vec<u8> {
    sqlite_bytes(
        "CREATE TABLE ABFullSizeImage (record_id INTEGER PRIMARY KEY, format INTEGER, data BLOB);
         CREATE TABLE ABThumbnailImage (record_id INTEGER PRIMARY KEY, format INTEGER, data BLOB);
         INSERT INTO ABFullSizeImage VALUES (1, 0, x'01020304');
         INSERT INTO ABThumbnailImage VALUES (1, 0, x'05050505'), (2, 0, x'09090909');",
    )
}

/// A SQLite database built from `sql`, plus a WAL that holds the rows of `wal_sql`: the bytes
/// of the database and of its -wal, read while the writer is still open.
fn sqlite_with_wal(sql: &str, wal_sql: &str) -> (Vec<u8>, Vec<u8>) {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("ibt-e2e-{}-wal-{n}.db", std::process::id()));
    let wal = PathBuf::from(format!("{}-wal", path.display()));
    let _ = fs::remove_file(&path);
    fs::write(&path, sqlite_bytes(sql)).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).unwrap();
    db.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    db.execute_batch(wal_sql).unwrap();
    let out = (fs::read(&path).unwrap(), fs::read(&wal).unwrap());
    drop(db);
    let _ = fs::remove_file(&path);
    out
}

const CALENDAR_DB: &str = "HomeDomain/Library/Calendar/Calendar.sqlitedb";
const SMS_DB: &str = "HomeDomain/Library/SMS/sms.db";
const SMS_IMAGE: &str = "MediaDomain/Library/SMS/Attachments/ab/12/IMG_0001.JPG";
const SMS_EVICTED: &str = "MediaDomain/Library/SMS/Attachments/cd/34/IMG_0002.HEIC";
const SMS_AUDIO: &str = "MediaDomain/Library/SMS/Attachments/ef/56/Audio Message.caf";
const IMAGE_BYTES: &[u8] = b"\xff\xd8\xff\xe0 not really a jpeg";
const AUDIO_BYTES: &[u8] = b"caff not really audio";

/// Messages fixture. Chat 1 (iMessage) and chat 2 (SMS) are Alice under two handle rows with the
/// same id: one conversation. Message 6 is joined to both. Chat 3 is "Book club" with Bob, the
/// newest conversation. Message 10 is only in sms.db-wal. Message 11 is in no chat. Message 12
/// points to a chat row that does not exist.
fn sms_db() -> (Vec<u8>, Vec<u8>) {
    // Messages epoch: 2001-01-01 UTC, in nanoseconds. 730994700 s is 2024-03-01 14:05 UTC.
    let at = |secs: i64| (730_994_700 + secs) * 1_000_000_000;
    let guid = |n: u32| format!("00000000-0000-0000-0000-{n:012}");
    // Fully unsent: one body part, listed in `rp`.
    let unsent = plist_bin(&dict(vec![
        ("otr", dict(vec![("0", dict(vec![("le", Value::Integer(5.into()))]))])),
        ("rp", Value::Array(vec![Value::Integer(0.into())])),
    ]));
    let msg = |id: u32, text: &str, handle: u32, me: u32, date: i64, extra: &str| {
        format!(
            "INSERT INTO message (ROWID, guid, text, service, handle_id, date, is_from_me, item_type,
                 associated_message_guid, associated_message_type, date_edited, message_summary_info)
             VALUES ({id}, '{}', {text}, 'iMessage', {handle}, {}, {me}, 0, {extra});",
            guid(id),
            at(date)
        )
    };
    let plain = "NULL, 0, 0, NULL";
    let schema = "
        CREATE TABLE message (ROWID INTEGER PRIMARY KEY, guid TEXT, text TEXT, service TEXT, handle_id INTEGER,
            destination_caller_id TEXT, subject TEXT, date INTEGER, date_read INTEGER, date_delivered INTEGER,
            is_from_me INTEGER, is_read INTEGER, item_type INTEGER, other_handle INTEGER, share_status INTEGER,
            share_direction INTEGER, group_title TEXT, group_action_type INTEGER, associated_message_guid TEXT,
            associated_message_type INTEGER, balloon_bundle_id TEXT, expressive_send_style_id TEXT,
            thread_originator_guid TEXT, thread_originator_part TEXT, date_edited INTEGER,
            associated_message_emoji TEXT, attributedBody BLOB, message_summary_info BLOB, payload_data BLOB);
        CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT, service TEXT, person_centric_id TEXT);
        CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, guid TEXT, chat_identifier TEXT, service_name TEXT,
            display_name TEXT);
        CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
        CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER);
        CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY, guid TEXT, filename TEXT, uti TEXT, mime_type TEXT,
            transfer_name TEXT, total_bytes INTEGER, is_sticker INTEGER, hide_attachment INTEGER);
        CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
        INSERT INTO handle VALUES (1, '+15550101234', 'iMessage', NULL), (2, 'bob@example.com', 'iMessage', NULL),
            (3, '+15550101234', 'SMS', NULL);
        INSERT INTO chat VALUES (1, 'c1', '+15550101234', 'iMessage', NULL), (2, 'c2', '+15550101234', 'SMS', ''),
            (3, 'c3', 'chat33', 'iMessage', 'Book club');
        INSERT INTO chat_handle_join VALUES (1, 1), (2, 3), (3, 2);
        INSERT INTO attachment VALUES
            (1, 'a1', '~/Library/SMS/Attachments/ab/12/IMG_0001.JPG', 'public.jpeg', 'image/jpeg', 'IMG_0001.JPG', 30, 0, 0),
            (2, 'a2', '~/Library/SMS/Attachments/cd/34/IMG_0002.HEIC', 'public.heic', 'image/heic', 'IMG_0002.HEIC', 0, 0, 0),
            (3, 'a3', '/var/mobile/Library/SMS/Attachments/ef/56/Audio Message.caf', 'com.apple.coreaudio-format',
                NULL, NULL, 21, 0, 0);
        INSERT INTO message_attachment_join VALUES (2, 1), (3, 2), (6, 3);
        INSERT INTO chat_message_join VALUES (1, 1), (1, 2), (1, 3), (1, 4), (1, 5), (2, 6), (1, 6), (1, 7), (1, 8), (3, 9), (77, 12);
    ";
    let mut sql = schema.to_string();
    sql += &msg(1, "'hi <b>'", 1, 0, 0, plain);
    sql += &msg(2, "'hello'", 0, 1, 60, plain);
    sql += &msg(3, "char(65532)", 1, 0, 120, plain);
    sql += &msg(4, "NULL", 1, 0, 180, &format!("'p:0/{}', 2000, 0, NULL", guid(2)));
    sql += &msg(5, "NULL", 0, 1, 240, &format!("NULL, 0, {}, x'{}'", at(250), hex(&unsent)));
    sql += &msg(6, "'via sms'", 3, 0, 300, plain);
    // A like from me on message 1, then taken back: it must not show.
    sql += &msg(7, "NULL", 0, 1, 360, &format!("'p:0/{}', 2001, 0, NULL", guid(1)));
    sql += &msg(8, "NULL", 0, 1, 420, &format!("'p:0/{}', 3001, 0, NULL", guid(1)));
    // 2024-03-03 10:00 UTC.
    sql += &msg(9, "'book time'", 2, 0, 158_100, plain);
    // No chat_message_join row. 2024-02-01 14:05 UTC.
    sql += &msg(11, "'lost one'", 1, 0, -2_505_600, plain);
    // Joined to chat 77, which has no chat row. 2024-02-01 14:06 UTC.
    sql += &msg(12, "'dangling chat'", 1, 0, -2_505_540, plain);
    // 2024-03-02 09:00 UTC.
    let wal = msg(10, "'in-wal message'", 1, 0, 68_100, plain) + "INSERT INTO chat_message_join VALUES (1, 10);";
    sqlite_with_wal(&sql, &wal)
}

const WA_DB: &str = "AppDomainGroup-group.net.whatsapp.WhatsApp.shared/ChatStorage.sqlite";
const WA_IMAGE: &str =
    "AppDomainGroup-group.net.whatsapp.WhatsApp.shared/Message/Media/15550101234@s.whatsapp.net/a/b/photo.jpg";

/// WhatsApp fixture. Chat 1 is Alice (a contact) 1:1. Chat 2 is the group "Hiking": Alice, Carol
/// (named only in the group member row) and a member known only by a push name. Chat 3 has no
/// messages. Chat 4 is removed. Chat 5 is a status feed: not exported. Chat 6 is the group "Duo"
/// with one member row (Dave, first name only), a sender known only by the message push name and
/// one with no name at all. Message 9 has no text and no media: skipped.
fn whatsapp_db() -> Vec<u8> {
    let alice = "'15550101234@s.whatsapp.net'";
    let msg = |id: u32, chat: u32, me: u32, secs: i64, text: &str, kind: u32, member: &str, media: &str| {
        // 730994700 is 2024-03-01 14:05 UTC in Cocoa seconds. Real data stores the date as REAL.
        format!(
            "INSERT INTO ZWAMESSAGE VALUES ({id}, {chat}, {me}, {}.5, {text}, {kind}, {}, {member}, NULL, {media});",
            730_994_700 + secs,
            if chat == 1 { alice } else { "'1203630001@g.us'" }
        )
    };
    let mut sql = format!(
        "CREATE TABLE ZWACHATSESSION (Z_PK INTEGER PRIMARY KEY, ZPARTNERNAME TEXT, ZCONTACTJID TEXT,
             ZSESSIONTYPE INTEGER, ZREMOVED INTEGER, ZHIDDEN INTEGER);
         CREATE TABLE ZWAMESSAGE (Z_PK INTEGER PRIMARY KEY, ZCHATSESSION INTEGER, ZISFROMME INTEGER,
             ZMESSAGEDATE TIMESTAMP, ZTEXT VARCHAR, ZMESSAGETYPE INTEGER, ZFROMJID VARCHAR, ZGROUPMEMBER INTEGER,
             ZPUSHNAME VARCHAR, ZMEDIAITEM INTEGER);
         CREATE TABLE ZWAGROUPMEMBER (Z_PK INTEGER PRIMARY KEY, ZCHATSESSION INTEGER, ZMEMBERJID TEXT,
             ZCONTACTNAME TEXT, ZFIRSTNAME TEXT);
         CREATE TABLE ZWAPROFILEPUSHNAME (Z_PK INTEGER PRIMARY KEY, ZJID TEXT, ZPUSHNAME TEXT);
         CREATE TABLE ZWAMEDIAITEM (Z_PK INTEGER PRIMARY KEY, ZMEDIALOCALPATH TEXT, ZTITLE TEXT, ZLATITUDE REAL,
             ZLONGITUDE REAL, ZVCARDNAME TEXT);
         INSERT INTO ZWACHATSESSION VALUES (1, 'Ally on WA', {alice}, 0, 0, 0),
             (2, 'Hiking', '1203630001@g.us', 1, 0, 0), (3, 'Nobody', '15550109999@s.whatsapp.net', 0, 0, 0),
             (4, 'Gone', '15550108888@s.whatsapp.net', 0, 1, 0), (5, 'Status', '15550105555@status', 3, 0, 0),
             (6, 'Duo', '1203630002@g.us', 1, 0, 0);
         INSERT INTO ZWAGROUPMEMBER VALUES (1, 2, {alice}, NULL, NULL),
             (2, 2, '15550107777@s.whatsapp.net', NULL, NULL), (3, 2, '15550106666@s.whatsapp.net', 'Carol C', 'Carol'),
             (4, 6, '15550104444@s.whatsapp.net', NULL, 'Dave');
         INSERT INTO ZWAPROFILEPUSHNAME VALUES (1, '15550107777@s.whatsapp.net', 'Pushy');
         INSERT INTO ZWAMEDIAITEM VALUES
             (1, '/Media/15550101234@s.whatsapp.net/a/b/photo.jpg', 'At the tower', 48.858370, 2.294481, 'internal-1'),
             (2, NULL, NULL, NULL, NULL, NULL),
             (3, NULL, NULL, NULL, NULL, 'internal-3'),
             (4, NULL, 'Ferry Building', 37.5, -122.419416, NULL),
             (5, NULL, NULL, NULL, NULL, 'Dan D');
         INSERT INTO ZWAMESSAGE VALUES (20, 4, 0, 730994700, 'removed chat', 0, '15550108888@s.whatsapp.net', NULL, NULL, NULL),
             (21, 5, 0, 730994700, 'my status', 0, '15550105555@status', NULL, NULL, NULL),
             (22, 6, 0, 730994400, 'yo', 0, '1203630002@g.us', 4, NULL, NULL),
             (23, 6, 0, 730994460, 'hello', 0, '15550103333@s.whatsapp.net', NULL, 'Eve', NULL),
             (24, 6, 0, 730994520, 'who', 0, '1203630002@g.us', NULL, NULL, NULL);
        "
    );
    sql += &msg(1, 1, 0, 0, "'hi <b>'", 0, "NULL", "NULL");
    // A link preview: a media item row with no file.
    sql += &msg(2, 1, 1, 60, "'hello'", 0, "NULL", "3");
    sql += &msg(3, 1, 0, 120, "NULL", 1, "NULL", "1");
    // An image whose file is not on the phone.
    sql += &msg(4, 1, 0, 180, "NULL", 1, "NULL", "2");
    sql += &msg(5, 1, 0, 240, "NULL", 5, "NULL", "4");
    sql += &msg(6, 1, 1, 300, "NULL", 4, "NULL", "5");
    sql += &msg(7, 1, 0, 360, "NULL", 14, "NULL", "NULL");
    sql += &msg(9, 1, 0, 400, "NULL", 7, "NULL", "NULL");
    // The group is the newest chat.
    sql += &msg(10, 2, 0, 600, "'morning'", 0, "1", "NULL");
    sql += &msg(11, 2, 0, 660, "'hey all'", 0, "2", "NULL");
    sql += &msg(12, 2, 0, 720, "NULL", 6, "NULL", "NULL");
    sql += &msg(13, 2, 0, 780, "'carol here'", 0, "3", "NULL");
    sql += &msg(14, 2, 1, 840, "'me too'", 0, "NULL", "NULL");
    sqlite_bytes(&sql)
}

/// Cocoa seconds for a Unix time.
fn cocoa_secs(unix: i64) -> i64 {
    unix - 978_307_200
}

const CALENDAR_SCHEMA: &str = "CREATE TABLE Calendar (ROWID INTEGER PRIMARY KEY, title TEXT);
    CREATE TABLE Location (ROWID INTEGER PRIMARY KEY, title TEXT, address TEXT);
    CREATE TABLE CalendarItem (ROWID INTEGER PRIMARY KEY, summary TEXT, description TEXT, location_id INTEGER,
        start_date REAL, end_date REAL, all_day INTEGER, calendar_id INTEGER, unique_identifier TEXT, url TEXT,
        orig_item_id INTEGER, orig_date REAL, hidden INTEGER);
    CREATE TABLE Recurrence (owner_id INTEGER, frequency INTEGER, interval INTEGER, count INTEGER, end_date REAL);";

/// Calendar "Work" holds a weekly dentist visit (one occurrence moved), an all-day event, a hidden
/// event and an event whose start date no calendar can hold. "Empty" has no events.
fn calendar_db() -> Vec<u8> {
    let (start, end, all_day_end) = (1_709_301_600, 1_709_305_200, 1_709_337_599);
    let (all_day, moved, moved_from) = (1_709_251_200, 1_710_514_800, 1_710_511_200);
    sqlite_bytes(&format!(
        "{CALENDAR_SCHEMA}
         INSERT INTO Calendar VALUES (1, 'Work'), (2, 'Empty');
         INSERT INTO Location VALUES (1, 'Clinic', '1 Main St');
         INSERT INTO CalendarItem VALUES
           (1, 'Dentist, 2pm', 'Bring forms', NULL, {s}, {e}, 0, 1, 'dentist-uid', 'https://example.com/d', 0, NULL, 0),
           (2, 'Holiday', NULL, NULL, {a}, {ae}, 1, 1, 'holiday-uid', NULL, 0, NULL, 0),
           (3, 'Dentist, 2pm', NULL, 1, {m}, {m} + 3600, 0, 1, 'moved-uid', NULL, 1, {mf}, 0),
           (4, 'Secret', NULL, NULL, {s}, {e}, 0, 1, 'secret-uid', NULL, 0, NULL, 1),
           (5, 'Far future', NULL, NULL, 1e15, 1e15, 0, 1, 'far-uid', NULL, 0, NULL, 0),
           (6, 'Lost', NULL, NULL, {s}, {e}, 0, 99, 'lost-uid', NULL, 0, NULL, 0),
           (7, 'Plain', NULL, NULL, {p}, {p}, 0, 1, 'plain-uid', NULL, 0, 0, 0);
         INSERT INTO Recurrence VALUES (1, 2, 1, 4, {u}), (2, 1, 2, 0, {u});",
        s = cocoa_secs(start),
        e = cocoa_secs(end),
        a = cocoa_secs(all_day),
        ae = cocoa_secs(all_day_end),
        m = cocoa_secs(moved),
        mf = cocoa_secs(moved_from),
        u = cocoa_secs(1_710_028_800),
        p = cocoa_secs(1_709_388_000),
    ))
}

const CALLS_DB: &str = "HomeDomain/Library/CallHistoryDB/CallHistory.storedata";

/// Six calls, inserted out of date order: an answered outgoing phone call to Alice, a missed FaceTime
/// audio call from Bob, a number that needs CSV quoting, a FaceTime video call whose address is a
/// blob, an unknown type, and a call whose date no calendar can hold.
fn calls_db() -> Vec<u8> {
    let t = cocoa_secs(1_709_301_600);
    sqlite_bytes(&format!(
        "CREATE TABLE ZCALLRECORD (Z_PK INTEGER PRIMARY KEY, ZDATE REAL, ZDURATION REAL, ZORIGINATED INTEGER,
            ZANSWERED INTEGER, ZCALLTYPE INTEGER, ZADDRESS BLOB);
         INSERT INTO ZCALLRECORD VALUES
           (1, {t} + 400, 3.7, 1, 1, 99, '+15550100099'),
           (2, 1e15, 4, 0, 1, 1, '+15550100098'),
           (3, {t} + 100, 61.4, 1, 1, 1, '+15550101234'),
           (4, {t}, 0, 0, 0, 16, 'bob@example.com'),
           (5, {t} + 300, 9, 0, 1, 8, X'2b3135353530313030303030'),
           (6, {t} + 200, 5, 0, 1, 1, '+1 555 \"x\", y');"
    ))
}

const VOICEMAIL_DB: &str = "HomeDomain/Library/Voicemail/voicemail.db";
const VOICEMAIL_AUDIO: &str = "HomeDomain/Library/Voicemail/1.amr";
const VOICEMAIL_BYTES: &[u8] = b"#!AMR\nvoicemail audio";

/// Two voicemails from Alice. Row 1 has audio. Row 2 is in the trash and its audio is gone.
/// Dates are Unix seconds, and row 2 is inserted first.
fn voicemail_db() -> Vec<u8> {
    voicemail_db_with(
        "(2, 1709301700, '+15550101234', 12.9, 1709400000),
         (1, 1709301600, '+15550101234', 31, 0)",
    )
}

fn voicemail_db_with(rows: &str) -> Vec<u8> {
    sqlite_bytes(&format!(
        "CREATE TABLE voicemail (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, date INTEGER, sender TEXT,
            duration INTEGER, trashed_date INTEGER);
         {}",
        if rows.is_empty() { String::new() } else { format!("INSERT INTO voicemail VALUES {rows};") }
    ))
}

const VM_DIR: &str = "AppDomainGroup-group.com.apple.VoiceMemos.shared/Recordings";
const VM_DB: &str = "AppDomainGroup-group.com.apple.VoiceMemos.shared/Recordings/CloudRecordings.db";

/// Voice memo fixture: an m4a, a qta whose title holds a `/`, and one whose ZPATH climbs out of
/// Recordings/ (no file). Rows are out of date order on purpose.
fn voice_memos_db() -> Vec<u8> {
    sqlite_bytes(
        "CREATE TABLE ZCLOUDRECORDING (Z_PK INTEGER PRIMARY KEY, ZDATE REAL, ZDURATION REAL,
            ZCUSTOMLABEL TEXT, ZPATH TEXT, ZEVICTIONDATE REAL);
         INSERT INTO ZCLOUDRECORDING VALUES
            (3, 730994520, 3, 'Gone', '../a.m4a', NULL),
            (2, 730994460.5, 5, 'Idea/2', 'b.qta', NULL),
            (1, 730994400, 12.7, 'Standup, daily', 'a.m4a', NULL);",
    )
}

const PHOTOS_DB: &str = "CameraRollDomain/Media/PhotoData/Photos.sqlite";
const DCIM: &str = "CameraRollDomain/Media/DCIM/100APPLE";

/// Photos fixture. 1: a photo with an unsafe original name, a +1 h offset, a place and two albums
/// (a third album is trashed). 2: a video with no offset. 3: trashed. 4: hidden, file not in the
/// backup, no extra attributes. 5: ZDIRECTORY climbs out of DCIM (no file). 6: same name and time
/// as 1. 7: same name as 1 but for case. 10: its name is the one 11 would get after `-11`, so 11
/// clashes twice. The album join is Z_27ASSETS; Z_26ASSETS is a decoy that links assets to
/// something else. Album 5 is a smart album (kind 1505), not a user album.
fn photos_db() -> Vec<u8> {
    sqlite_bytes(
        "CREATE TABLE ZASSET (Z_PK INTEGER PRIMARY KEY, ZKIND INTEGER, ZDIRECTORY TEXT, ZFILENAME TEXT,
            ZDATECREATED TIMESTAMP, ZLATITUDE FLOAT, ZLONGITUDE FLOAT, ZTRASHEDSTATE INTEGER, ZHIDDEN INTEGER);
         CREATE TABLE ZADDITIONALASSETATTRIBUTES (Z_PK INTEGER PRIMARY KEY, ZASSET INTEGER,
            ZORIGINALFILENAME VARCHAR, ZTIMEZONEOFFSET INTEGER);
         CREATE TABLE ZGENERICALBUM (Z_PK INTEGER PRIMARY KEY, ZTITLE VARCHAR, ZKIND INTEGER, ZTRASHEDSTATE INTEGER);
         CREATE TABLE Z_26ASSETS (Z_26MEMORIES INTEGER, Z_3ASSETS INTEGER);
         CREATE TABLE Z_27ASSETS (Z_27ALBUMS INTEGER, Z_3ASSETS INTEGER);
         INSERT INTO ZASSET VALUES
            (1, 0, 'DCIM/100APPLE', 'IMG_0001.HEIC', 730994400, 51.5, -0.12, 0, 0),
            (2, 1, 'DCIM/100APPLE', 'IMG_0002.MOV', 725758200, -180, -180, 0, 0),
            (3, 0, 'DCIM/100APPLE', 'IMG_0003.HEIC', 730994500, -180, -180, 1, 0),
            (4, 0, 'PhotoData/CPLAssets/group1', 'IMG_0004.JPG', 736214400, -180, -180, 0, 1),
            (5, 0, 'DCIM/..', 'x.JPG', 733622400, -180, -180, 0, 0),
            (6, 0, 'DCIM/100APPLE', 'IMG_0006.HEIC', 730994400, -180, -180, 0, 0),
            (7, 0, 'DCIM/100APPLE', 'IMG_0007.HEIC', 730994400, -180, -180, 0, 0),
            (10, 0, 'DCIM/100APPLE', 'IMG_0010.HEIC', 730994400, -180, -180, 0, 0),
            (11, 0, 'DCIM/100APPLE', 'IMG_0011.HEIC', 730994400, -180, -180, 0, 0);
         INSERT INTO ZADDITIONALASSETATTRIBUTES VALUES
            (11, 1, 'Beach/day.HEIC', 3600),
            (12, 2, 'IMG_0002.MOV', NULL),
            (13, 3, 'IMG_0003.HEIC', 0),
            (16, 6, 'Beach/day.HEIC', 3600),
            (17, 7, 'beach/DAY.heic', 3600),
            (20, 10, 'Beach_day-11.HEIC', 3600),
            (21, 11, 'Beach/day.HEIC', 3600);
         INSERT INTO ZGENERICALBUM VALUES (1, 'Zoo', 2, 0), (2, 'Trip', 2, 0), (3, 'Old', 2, 1), (4, NULL, 3999, 0), (5, 'Smart', 1505, 0);
         INSERT INTO Z_26ASSETS VALUES (1, 2), (2, 4);
         INSERT INTO Z_27ASSETS VALUES (1, 1), (2, 1), (3, 1), (4, 1), (5, 1), (2, 6);",
    )
}

const SAFARI_DB: &str = "HomeDomain/Library/Safari/Bookmarks.db";

/// Safari fixture: Favorites (two bookmarks, one in a subfolder), a menu with a title that needs
/// escaping, a deleted bookmark, a javascript: bookmark, a hidden folder, an empty special folder
/// and a Reading List with one unread and one read item.
fn safari_db() -> Vec<u8> {
    sqlite_bytes(
        "CREATE TABLE bookmarks (id INTEGER PRIMARY KEY, special_id INTEGER, parent INTEGER, type INTEGER,
            title TEXT, url TEXT, order_index INTEGER, deleted INTEGER, hidden INTEGER, read INTEGER, added REAL);
         INSERT INTO bookmarks VALUES
            (0, 0, NULL, 1, 'Root', NULL, 0, 0, 0, 0, NULL),
            (1, 1, 0, 1, 'BookmarksBar', NULL, 0, 0, 0, 0, NULL),
            (2, 2, 0, 1, 'BookmarksMenu', NULL, 1, 0, 0, 0, NULL),
            (3, 3, 0, 1, 'com.apple.ReadingList', NULL, 2, 0, 0, 0, NULL),
            (6, 6, 0, 1, 'Empty special', NULL, 3, 0, 0, 0, NULL),
            (7, 0, 0, 1, 'Hidden folder', NULL, 4, 0, 1, 0, NULL),
            (11, 0, 1, 1, 'Sub', NULL, 1, 0, 0, 0, NULL),
            (12, 0, 11, 0, 'Second', 'https://sub.example/', 0, 0, 0, 0, NULL),
            (10, 0, 1, 0, 'First', 'https://a.example/', 0, 0, 0, 0, NULL),
            (13, 0, 2, 0, 'Fish <&> \"Chips\" it''s', 'https://b.example/?x=1&y=2', 0, 0, 0, 0, NULL),
            (14, 0, 2, 0, 'Deleted one', 'https://gone.example/', 1, 1, 0, 0, NULL),
            (15, 0, 2, 0, 'Bad', 'javascript:alert(1)', 2, 0, 0, 0, NULL),
            (16, 0, 2, 0, 'No url', NULL, 3, 0, 0, 0, NULL),
            (22, 0, 3, 0, 'Empty url', '', 2, 0, 0, 0, NULL),
            (21, 0, 3, 0, 'Read item', 'https://r.example/read', 1, 0, 0, 1, NULL),
            (20, 0, 3, 0, 'Unread item', 'https://r.example/unread', 0, 0, 0, 0, NULL);",
    )
}

const SAFARI_HISTORY_DB: &str = "HomeDomain/Library/Safari/History.db";

/// History fixture: three visits of two pages, listed out of date order. One did not load and one
/// title needs CSV quoting.
fn safari_history_db() -> Vec<u8> {
    sqlite_bytes(
        "CREATE TABLE history_items (id INTEGER PRIMARY KEY, url TEXT, visit_count INTEGER);
         CREATE TABLE history_visits (id INTEGER PRIMARY KEY, history_item INTEGER, visit_time REAL, title TEXT,
            load_successful INTEGER, redirect_source INTEGER, redirect_destination INTEGER, origin INTEGER);
         INSERT INTO history_items VALUES (1, 'https://h1.example/a', 2), (2, 'https://h2.example/b', 1);
         INSERT INTO history_visits VALUES
            (1, 1, 730944060, 'Alpha, \"one\"', 1, NULL, NULL, 0),
            (2, 2, 730944000, 'Beta', 1, NULL, NULL, 0),
            (3, 1, 730947600, NULL, 0, NULL, NULL, 0);",
    )
}

const HEALTH_DB: &str = "HealthDomain/Health/healthdb_secure.sqlite";
const HEALTH_SOURCES_DB: &str = "HealthDomain/Health/healthdb.sqlite";

/// Health fixture, from 2024-03-01 00:00 UTC. Steps from two sources on day 1 (phone 100, watch
/// 120 + 30) and the phone on day 2. Heart rate 1.2 count/s, body mass, two sleep stages, two
/// resting heart rates, a type the table does not know (9999). A running workout (data 20) with
/// energy and distance statistics and a route of three points, stored out of time order. An
/// indoor walk (data 22) with no route, whose distance is only in `total_distance` (km). One route
/// point has no longitude.
fn health_db() -> Vec<u8> {
    health_db_with("")
}

/// The health fixture, then `extra` SQL: a variant such as an older schema.
fn health_db_with(extra: &str) -> Vec<u8> {
    sqlite_bytes(&format!(
        "CREATE TABLE samples (data_id INTEGER PRIMARY KEY, data_type INTEGER, start_date REAL, end_date REAL);
         CREATE TABLE quantity_samples (data_id INTEGER PRIMARY KEY, quantity REAL, original_quantity REAL, original_unit INTEGER);
         CREATE TABLE category_samples (data_id INTEGER PRIMARY KEY, value INTEGER);
         CREATE TABLE objects (data_id INTEGER PRIMARY KEY, provenance INTEGER);
         CREATE TABLE data_provenances (ROWID INTEGER PRIMARY KEY, source_id INTEGER);
         CREATE TABLE workouts (data_id INTEGER PRIMARY KEY, total_distance REAL);
         CREATE TABLE workout_activities (ROWID INTEGER PRIMARY KEY, owner_id INTEGER, is_primary_activity INTEGER,
            activity_type INTEGER, location_type INTEGER, duration REAL);
         CREATE TABLE workout_statistics (ROWID INTEGER PRIMARY KEY, workout_activity_id INTEGER, data_type INTEGER, quantity REAL);
         CREATE TABLE associations (ROWID INTEGER PRIMARY KEY, destination_object_id INTEGER, source_object_id INTEGER);
         CREATE TABLE data_series (data_id INTEGER PRIMARY KEY, hfd_key INTEGER);
         CREATE TABLE location_series_data (series_identifier INTEGER, timestamp REAL, longitude REAL, latitude REAL, altitude REAL);
         INSERT INTO data_provenances VALUES (1, 1), (2, 2);
         INSERT INTO samples VALUES
            (1, 7, 730947600, 730947660), (2, 7, 730947600, 730947660), (3, 7, 730951200, 730951260),
            (4, 7, 731034000, 731034060), (5, 5, 730947600, 730947600), (6, 3, 730947600, 730947600),
            (7, 63, 730947600, 730949400), (8, 63, 730949400, 730951200), (9, 9999, 730947600, 730947600),
            (10, 118, 730947600, 730947600), (11, 118, 730951200, 730951200),
            (20, 79, 730980000, 730981800), (21, 102, 730980000, 730981800), (22, 79, 731070000, 731071800);
         INSERT INTO quantity_samples VALUES
            (1, 100, NULL, NULL), (2, 120, NULL, NULL), (3, 30, NULL, NULL), (4, 50, NULL, NULL), (5, 1.2, 72, 1),
            (6, 70.5, NULL, NULL), (9, 1, NULL, NULL), (10, 60, NULL, NULL), (11, 62, NULL, NULL);
         INSERT INTO category_samples VALUES (7, 4), (8, 5);
         INSERT INTO objects VALUES (1, 1), (2, 2), (3, 2), (4, 1), (5, 2), (6, 1), (7, 2), (8, 2), (9, 1), (10, 2),
            (11, 2), (20, 2), (21, 2), (22, 1);
         INSERT INTO workouts VALUES (20, NULL), (22, 1.2);
         INSERT INTO workout_activities VALUES (1, 20, 1, 37, 3, 1700), (2, 22, 1, 52, 2, 1800);
         INSERT INTO workout_statistics VALUES (1, 1, 10, 250.5), (2, 1, 8, 5000), (3, 2, 10, 100);
         INSERT INTO associations VALUES (1, 20, 21);
         INSERT INTO data_series VALUES (21, 777);
         INSERT INTO location_series_data VALUES
            (777, 730980060, -0.1, 51.51, 12.5), (777, 730980000, -0.12, 51.5, 10), (777, 730980120, -0.08, 51.52, 15),
            (777, 730980090, NULL, 51.515, 13);
         {extra}"
    ))
}

/// The source names. The watch name needs CSV quoting.
fn health_sources_db() -> Vec<u8> {
    sqlite_bytes(
        "CREATE TABLE sources (ROWID INTEGER PRIMARY KEY, name TEXT);
         INSERT INTO sources VALUES (1, 'Phone'), (2, 'Watch, \"A\"');",
    )
}

const REM_DB: &str = "AppDomainGroup-group.com.apple.reminders/Container_v1/Stores/Data-AAAA.sqlite";
const REM_EMPTY_DB: &str = "AppDomainGroup-group.com.apple.reminders/Container_v1/Stores/Data-BBBB.sqlite";

const REM_SCHEMA: &str = "CREATE TABLE Z_PRIMARYKEY (Z_ENT INTEGER PRIMARY KEY, Z_NAME VARCHAR);
    INSERT INTO Z_PRIMARYKEY VALUES (5, 'REMCDList'), (6, 'REMCDSmartList'), (40, 'REMCDReminder');
    CREATE TABLE ZREMCDBASELIST (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, ZMARKEDFORDELETION INTEGER, ZNAME VARCHAR);
    CREATE TABLE ZREMCDREMINDER (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, ZLIST INTEGER, ZMARKEDFORDELETION INTEGER,
        ZTITLE VARCHAR, ZNOTES VARCHAR, ZDUEDATE REAL, ZALLDAY INTEGER, ZSTARTDATE REAL, ZCOMPLETED INTEGER,
        ZCOMPLETIONDATE REAL, ZCREATIONDATE REAL, ZPRIORITY INTEGER, ZFLAGGED INTEGER, ZPARENTREMINDER INTEGER,
        ZTIMEZONE VARCHAR, ZCKIDENTIFIER VARCHAR);";

/// Reminders fixture: lists Groceries and Work, a deleted list, a smart list. Reminders: an open one
/// with an all-day due date, a completed one (priority 1) with a subtask that has a completion date but is open, a title with `,;\` and a
/// newline, a deleted reminder, and one in the deleted list. Entity numbers differ from a real store.
fn reminders_db() -> Vec<u8> {
    sqlite_bytes(&format!(
        "{REM_SCHEMA}
         INSERT INTO ZREMCDBASELIST VALUES (1, 5, 0, 'Groceries'), (2, 5, 0, 'Work'), (3, 5, 1, 'Old list'), (4, 6, 0, 'Smart');
         INSERT INTO ZREMCDREMINDER VALUES
            (1, 40, 1, 0, 'Buy milk', '2 litres', 730944000, 1, 730980000, 0, NULL, 730976400, 0, 1, NULL, NULL, 'uid-milk'),
            (2, 40, 2, 0, 'Pay bill', NULL, NULL, 0, NULL, 1, 731062800, 730976400, 1, 0, NULL, NULL, 'uid-pay'),
            (3, 40, 2, 0, 'Find invoice', NULL, 731149200, 0, NULL, 0, 731062800, 730976400, 5, 0, 2, NULL, NULL),
            (4, 40, 2, 0, 'A, b; c\\ d' || char(10) || 'line two', NULL, NULL, 0, NULL, 0, NULL, 730976400, 9, 0, NULL, NULL, 'uid-odd'),
            (5, 40, 1, 1, 'Deleted reminder', NULL, NULL, 0, NULL, 0, NULL, 730976400, 0, 0, NULL, NULL, 'uid-del'),
            (6, 40, 3, 0, 'In deleted list', NULL, NULL, 0, NULL, 0, NULL, 730976400, 0, 0, NULL, NULL, 'uid-old');"
    ))
}

const NOTES_DB: &str = "AppDomainGroup-group.com.apple.notes/NoteStore.sqlite";
const NOTE_MTIME: u64 = 1_709_301_600;

/// A protobuf length-delimited field. Bodies here stay under 16 KiB.
fn pb(field: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![field << 3 | 2];
    let mut n = body.len();
    while n >= 128 {
        v.push(n as u8 & 0x7f | 0x80);
        n >>= 7;
    }
    v.push(n as u8);
    v.extend(body);
    v
}

fn gzip(raw: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(raw).unwrap();
    e.finish().unwrap()
}

/// The `ZICNOTEDATA.ZDATA` bytes for a note: gzip of document { note { text } }.
fn note_blob(text: &str) -> Vec<u8> {
    gzip(&pb(2, &pb(3, &pb(2, text.as_bytes()))))
}

/// A protobuf varint field.
fn pbv(field: u8, mut v: u64) -> Vec<u8> {
    let mut out = vec![field << 3];
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
    out
}

/// An AttributeRun of `len` UTF-16 units with the given extra fields.
fn note_run(len: u64, fields: &[Vec<u8>]) -> Vec<u8> {
    pb(5, &[pbv(1, len), fields.concat()].concat())
}

/// AttachmentInfo: identifier and UTI.
fn note_attach(id: &str, uti: &str) -> Vec<u8> {
    pb(12, &[pb(1, id.as_bytes()), pb(2, uti.as_bytes())].concat())
}

/// Gzipped table CRDT for ZMERGEABLEDATA1, `cells` by row. Keys: crRows, crColumns, cellColumns, UUIDIndex.
fn table_blob(cells: &[&[&str]]) -> Vec<u8> {
    let (nr, nc) = (cells.len(), cells[0].len());
    let uuid = |i: usize| vec![i as u8; 16];
    let el = |k: usize, v: usize| pb(1, &[pb(1, &pbv(6, k as u64)), pb(2, &pbv(6, v as u64))].concat());
    let set = |from: usize, n: usize| {
        let atts: Vec<u8> = (0..n).flat_map(|i| pb(2, &[pbv(1, i as u64), pb(2, &uuid(from + i))].concat())).collect();
        let mut x = pb(1, &[pb(1, &[pb(1, &[pb(1, &[]), atts].concat()), pb(2, &[])].concat()), pb(2, &[])].concat());
        // Field 16 needs a two-byte tag.
        x.splice(0..1, [16 << 3 | 2, 1]);
        x
    };
    // Entries: the row set, the column set, one UUID entry per row then column, the cell notes,
    // one dictionary per column, cellColumns, the root.
    let (uref, note) = (2, 2 + nr + nc);
    let (cols_at, cell_cols) = (note + nr * nc, note + nr * nc + nc);
    let mut e = vec![set(0, nr), set(nr, nc)];
    e.extend(
        (0..nr + nc).map(|u| pb(13, &[pbv(1, 1), pb(3, &[pbv(1, 3), pb(2, &pbv(2, u as u64))].concat())].concat())),
    );
    e.extend(cells.iter().flat_map(|row| row.iter().map(|t| pb(10, &pb(2, t.as_bytes())))));
    e.extend((0..nc).map(|c| pb(6, &(0..nr).flat_map(|r| el(uref + r, note + r * nc + c)).collect::<Vec<u8>>())));
    e.push(pb(6, &(0..nc).flat_map(|c| el(uref + nr + c, cols_at + c)).collect::<Vec<u8>>()));
    let map = |k: u64, v: usize| pb(3, &[pbv(1, k), pb(2, &pbv(6, v as u64))].concat());
    e.push(pb(13, &[pbv(1, 0), map(0, 0), map(1, 1), map(2, cell_cols)].concat()));
    let data = [
        e.iter().flat_map(|x| pb(3, x)).collect::<Vec<u8>>(),
        ["crRows", "crColumns", "cellColumns", "UUIDIndex"].iter().flat_map(|k| pb(4, k.as_bytes())).collect(),
        ["com.apple.notes.ICTable", "com.apple.CRDT.NSUUID"].iter().flat_map(|t| pb(5, t.as_bytes())).collect(),
        (0..nr + nc).flat_map(|i| pb(6, &uuid(i))).collect(),
    ]
    .concat();
    gzip(&pb(2, &[pbv(2, 1), pb(3, &data)].concat()))
}

const NOTES_MEDIA: &str = "AppDomainGroup-group.com.apple.notes/Accounts/LocalAccount/Media/M-IMG/1_GEN/photo.jpg";
const NOTES_DRAWING: &str =
    "AppDomainGroup-group.com.apple.notes/Accounts/LocalAccount/FallbackImages/A-DRAW/GEN/FallbackImage.png";
const NOTES_SCAN: &str =
    "AppDomainGroup-group.com.apple.notes/Accounts/LocalAccount/FallbackPDFs/A-SCAN/GEN/FallbackPDF.pdf";
const NOTES_MEDIA_DIR: &str = "AppDomainGroup-group.com.apple.notes/Accounts/LocalAccount/Media";
const NOTE_IMAGE: &[u8] = b"\xff\xd8note image";
const NOTE_DRAWING: &[u8] = b"\x89PNG drawing";

/// A formatted note: title, bold, a link, a done checklist item, then attachments:
/// image, drawing, URL, hashtag, table, image whose file is gone, one with no row,
/// then a scan, audio, video, another file and a table whose data is garbage.
fn rich_note_blob() -> Vec<u8> {
    let o = '\u{FFFC}';
    let text = format!("Rich\nBold https\nItem\n{}\n", o.to_string().repeat(12));
    let style = |t: u64, extra: Vec<u8>| pb(2, &[pbv(1, t), extra].concat());
    let runs = [
        note_run(5, &[style(0, vec![])]),
        note_run(4, &[pbv(5, 1)]),
        note_run(1, &[]),
        note_run(5, &[pb(9, b"https://example.com/a?b=1&c=2")]),
        note_run(1, &[]),
        note_run(5, &[style(103, pb(5, &[pb(1, b"C-1"), pbv(2, 1)].concat()))]),
        note_run(1, &[note_attach("A-IMG", "public.jpeg")]),
        note_run(1, &[note_attach("A-DRAW", "com.apple.drawing.2")]),
        note_run(1, &[note_attach("A-URL", "public.url")]),
        note_run(1, &[note_attach("A-TAG", "com.apple.notes.inlinetextattachment.hashtag")]),
        note_run(1, &[note_attach("A-TBL", "com.apple.notes.table")]),
        note_run(1, &[note_attach("A-GONE", "public.png")]),
        note_run(1, &[note_attach("A-NOROW", "com.adobe.pdf")]),
        note_run(1, &[note_attach("A-SCAN", "com.apple.paper.doc.scan")]),
        note_run(1, &[note_attach("A-AUD", "com.apple.m4a-audio")]),
        note_run(1, &[note_attach("A-VID", "com.apple.quicktime-movie")]),
        note_run(1, &[note_attach("A-DOC", "org.openxmlformats.wordprocessingml.document")]),
        note_run(1, &[note_attach("A-TBL2", "com.apple.notes.table")]),
        note_run(1, &[]),
    ];
    gzip(&pb(2, &pb(3, &[pb(2, text.as_bytes()), runs.concat()].concat())))
}

/// Attachment and media rows for `rich_note_blob`. The image row's UTI is only in ZTYPEUTI;
/// the drawing's ZTYPEUTI1 wins over a wrong ZTYPEUTI.
const RICH_ROWS: &str = "INSERT INTO ZICCLOUDSYNCINGOBJECT
        (Z_PK, ZIDENTIFIER, ZTYPEUTI, ZTYPEUTI1, ZMEDIA, ZFILENAME, ZURLSTRING, ZALTTEXT) VALUES
    (20, 'A-IMG', 'public.jpeg', NULL, 30, NULL, NULL, NULL),
    (21, 'A-DRAW', 'public.jpeg', 'com.apple.drawing.2', NULL, NULL, NULL, NULL),
    (22, 'A-URL', 'public.url', NULL, NULL, NULL, 'https://example.org/', NULL),
    (23, 'A-TAG', 'com.apple.notes.inlinetextattachment.hashtag', NULL, NULL, NULL, NULL, '#trip'),
    (24, 'A-TBL', 'com.apple.notes.table', NULL, NULL, NULL, NULL, NULL),
    (35, 'A-TBL2', 'com.apple.notes.table', NULL, NULL, NULL, NULL, NULL),
    (25, 'A-GONE', 'public.png', NULL, 31, NULL, NULL, NULL),
    (26, 'A-SCAN', 'com.apple.paper.doc.scan', NULL, NULL, NULL, NULL, NULL),
    (27, 'A-AUD', 'com.apple.m4a-audio', NULL, 32, NULL, NULL, NULL),
    (28, 'A-VID', 'com.apple.quicktime-movie', NULL, 33, NULL, NULL, NULL),
    (29, 'A-DOC', 'org.openxmlformats.wordprocessingml.document', NULL, 34, NULL, NULL, NULL),
    (32, 'M-AUD', NULL, NULL, NULL, 'memo.m4a', NULL, NULL),
    (33, 'M-VID', NULL, NULL, NULL, 'clip.mov', NULL, NULL),
    (34, 'M-DOC', NULL, NULL, NULL, 'list.docx', NULL, NULL),
    (30, 'M-IMG', NULL, NULL, NULL, 'photo.jpg', NULL, NULL),
    (31, 'M-GONE', NULL, NULL, NULL, 'gone.png', NULL, NULL);";

/// A NoteStore with the given title and modified-date column names. `rows` are
/// (Z_PK, title, created, modified, folder title, ZFOLDER, ZNOTEDATA, locked) as SQL values,
/// `blobs` are the ZICNOTEDATA rows, `extra` is more SQL.
fn notes_db_full(title: &str, modified: &str, rows: &[&str], blobs: &[(i64, Vec<u8>)], extra: &str) -> Vec<u8> {
    let hex: String = blobs.iter().map(|(pk, b)| format!("({pk}, X'{}'),", self::hex(b))).collect();
    sqlite_bytes(&format!(
        "CREATE TABLE ZICCLOUDSYNCINGOBJECT (Z_PK INTEGER PRIMARY KEY, {title} TEXT, ZCREATIONDATE3 REAL,
            {modified} REAL, ZTITLE2 TEXT, ZFOLDER INTEGER, ZNOTEDATA INTEGER, ZISPASSWORDPROTECTED INTEGER,
            ZIDENTIFIER TEXT, ZTYPEUTI TEXT, ZTYPEUTI1 TEXT, ZMEDIA INTEGER, ZFILENAME TEXT, ZURLSTRING TEXT,
            ZALTTEXT TEXT, ZMERGEABLEDATA1 BLOB);
         CREATE TABLE ZICNOTEDATA (Z_PK INTEGER PRIMARY KEY, ZDATA BLOB);
         INSERT INTO ZICCLOUDSYNCINGOBJECT (Z_PK, {title}, ZCREATIONDATE3, {modified}, ZTITLE2, ZFOLDER, ZNOTEDATA,
            ZISPASSWORDPROTECTED) VALUES {};
         INSERT INTO ZICNOTEDATA VALUES {}(99, NULL);
         {extra}",
        rows.join(","),
        hex
    ))
}

fn notes_db_with(title: &str, modified: &str, rows: &[&str], blobs: &[(i64, Vec<u8>)]) -> Vec<u8> {
    notes_db_full(title, modified, rows, blobs, "")
}

/// Folder "Work" (Z_PK 1), a plain note "Plan", a locked note and the formatted note "Rich".
fn notes_db() -> Vec<u8> {
    let m = cocoa_secs(NOTE_MTIME as i64);
    notes_db_full(
        "ZTITLE1",
        "ZMODIFICATIONDATE1",
        &[
            "(1, NULL, NULL, NULL, 'Work', NULL, NULL, 0)",
            &format!("(2, 'Plan', {m} - 100, {m}, NULL, 1, 1, 0)"),
            &format!("(3, 'Hidden', {m}, {m}, NULL, 1, 2, 1)"),
            &format!("(4, 'Rich', {m} - 100, {m} - 50, NULL, 1, 3, 0)"),
        ],
        &[(1, note_blob("Plan\nstep 1")), (2, b"encrypted".to_vec()), (3, rich_note_blob())],
        &format!(
            "{RICH_ROWS} UPDATE ZICCLOUDSYNCINGOBJECT SET ZMERGEABLEDATA1 = X'{}' WHERE Z_PK = 24;
             UPDATE ZICCLOUDSYNCINGOBJECT SET ZMERGEABLEDATA1 = X'0102' WHERE Z_PK = 35;",
            hex(&table_blob(&[&["Day", "<Plan>"], &["Mon", "gym\nrun"]]))
        ),
    )
}

fn contents() -> Vec<(String, Item)> {
    let p = |s: &str| s.to_string();
    let file = |v: &Value| Item::File(plist_bin(v), 3);
    let sms = sms_db();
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
                (
                    "genp",
                    Value::Array(vec![keychain_item(
                        9,
                        &[("svce", der(0x0c, b"fake-service")), ("v_Data", der(0x04, b"fake-genp-secret"))],
                    )]),
                ),
                (
                    "inet",
                    Value::Array(vec![
                        inet(7, "shop.example.invalid", "fake-user-2", "fake-pass-two", b"http", 8080, "/signin"),
                        inet(6, "login.example.test", "fake-user-1", "fake-pass,one", b"htps", 443, ""),
                        // This device only: its class key needs the device key, so it cannot be read.
                        inet(10, "device.example.test", "fake-user-3", "fake-pass-three", b"htps", 0, ""),
                        // Version 4: a layout ibt does not know, so it cannot be read.
                        version(4, inet(6, "new.example.test", "fake-user-4", "fake-pass-four", b"htps", 0, "")),
                        // A token, not a password: its secret is binary (here a plist header and control bytes).
                        inet(7, "token.example.test", "fake-user-5", "bplist00\u{0}\u{1}fake-token", b"htps", 0, ""),
                        // Another app's login: exported only with --app-logins.
                        inet_in(
                            "ABCDE12345.com.example.app",
                            6,
                            "app.example.test",
                            "fake-user-6",
                            "fake-pass-six",
                            b"htps",
                            0,
                            "",
                        ),
                        // Older iOS saves Safari passwords in this group.
                        inet_in(
                            "com.apple.cfnetwork",
                            6,
                            "auth.example.test",
                            "fake-user-7",
                            "fake-pass-seven",
                            b"htps",
                            0,
                            "",
                        ),
                        // Apple system data, never a password a person saved.
                        inet_in(
                            "com.apple.sbd",
                            6,
                            "sys.example.test",
                            "fake-user-8",
                            "fake-pass-eight",
                            b"htps",
                            0,
                            "",
                        ),
                    ]),
                ),
            ])),
        ),
        (p("AppDomain-com.example.app/Documents"), Item::Dir),
        (p("CameraRollDomain/Media"), Item::Dir),
        (p(APP_DOC), Item::File(b"hello from the app".to_vec(), 1)),
        (p(ODD_NAME), Item::File(b"odd".to_vec(), 4)),
        (p(ICLOUD), Item::Evicted),
        (p(ORPHAN), Item::File(b"no app owns this".to_vec(), 3)),
        (p("HomeDomain/Library/AddressBook"), Item::Dir),
        (p(ADDRESS_BOOK), Item::File(address_book(), 3)),
        (p(ADDRESS_IMAGES), Item::File(address_images(), 3)),
        (p("HomeDomain/Library/Calendar"), Item::Dir),
        (p(CALENDAR_DB), Item::File(calendar_db(), 3)),
        (p("HomeDomain/Library/CallHistoryDB"), Item::Dir),
        (p(CALLS_DB), Item::File(calls_db(), 3)),
        (p(SMS_DB), Item::File(sms.0, 3)),
        (format!("{SMS_DB}-wal"), Item::File(sms.1, 3)),
        (p(SMS_IMAGE), Item::File(IMAGE_BYTES.to_vec(), 3)),
        (p(SMS_EVICTED), Item::Evicted),
        (p(SMS_AUDIO), Item::File(AUDIO_BYTES.to_vec(), 3)),
        (p("HomeDomain/Library/Voicemail"), Item::Dir),
        (p(VOICEMAIL_DB), Item::File(voicemail_db(), 3)),
        (p(VOICEMAIL_AUDIO), Item::File(VOICEMAIL_BYTES.to_vec(), 3)),
        (p(NOTES_DB), Item::File(notes_db(), 3)),
        (p(NOTES_MEDIA), Item::File(NOTE_IMAGE.to_vec(), 3)),
        (p(NOTES_DRAWING), Item::File(NOTE_DRAWING.to_vec(), 3)),
        (p(NOTES_SCAN), Item::File(b"%PDF scan".to_vec(), 3)),
        (format!("{NOTES_MEDIA_DIR}/M-AUD/memo.m4a"), Item::File(b"audio".to_vec(), 3)),
        (format!("{NOTES_MEDIA_DIR}/M-VID/clip.mov"), Item::File(b"video".to_vec(), 3)),
        (format!("{NOTES_MEDIA_DIR}/M-DOC/list.docx"), Item::File(b"doc".to_vec(), 3)),
        (p(WA_DB), Item::File(whatsapp_db(), 3)),
        (p(WA_IMAGE), Item::File(IMAGE_BYTES.to_vec(), 3)),
        (p(VM_DB), Item::File(voice_memos_db(), 3)),
        (format!("{VM_DIR}/a.m4a"), Item::File(b"m4a audio".to_vec(), 3)),
        (format!("{VM_DIR}/b.qta"), Item::File(b"qta audio".to_vec(), 3)),
        (format!("{VM_DIR}/../a.m4a"), Item::File(b"outside".to_vec(), 3)),
        (p("HomeDomain/Library/Safari"), Item::Dir),
        (p(SAFARI_DB), Item::File(safari_db(), 3)),
        (p(SAFARI_HISTORY_DB), Item::File(safari_history_db(), 3)),
        (p(REM_DB), Item::File(reminders_db(), 3)),
        (p(REM_EMPTY_DB), Item::File(sqlite_bytes(REM_SCHEMA), 3)),
        (p("HealthDomain/Health"), Item::Dir),
        (p(HEALTH_DB), Item::File(health_db(), 3)),
        (p(HEALTH_SOURCES_DB), Item::File(health_sources_db(), 3)),
        (p("CameraRollDomain/Media/DCIM"), Item::Dir),
        (p(DCIM), Item::Dir),
        (p("CameraRollDomain/Media/PhotoData"), Item::Dir),
        (p(PHOTOS_DB), Item::File(photos_db(), 3)),
        (format!("{DCIM}/IMG_0001.HEIC"), Item::File(b"heic one".to_vec(), 3)),
        (format!("{DCIM}/IMG_0002.MOV"), Item::File(b"mov two".to_vec(), 3)),
        (format!("{DCIM}/IMG_0003.HEIC"), Item::File(b"heic trashed".to_vec(), 3)),
        (format!("{DCIM}/IMG_0006.HEIC"), Item::File(b"heic six".to_vec(), 3)),
        (format!("{DCIM}/IMG_0007.HEIC"), Item::File(b"heic seven".to_vec(), 3)),
        (format!("{DCIM}/IMG_0010.HEIC"), Item::File(b"heic ten".to_vec(), 3)),
        (format!("{DCIM}/IMG_0011.HEIC"), Item::File(b"heic eleven".to_vec(), 3)),
        (p("CameraRollDomain/Media/DCIM/../x.JPG"), Item::File(b"outside".to_vec(), 3)),
    ]
}

/// Write an encrypted backup to `dir`, the way iOS does.
fn make_backup(dir: &Path) {
    make_backup_with(dir, contents());
}

/// Like `make_backup`, with the given entries instead of the standard ones.
fn make_backup_with(dir: &Path, contents: Vec<(String, Item)>) {
    fs::create_dir_all(dir).unwrap();
    // One round of each PBKDF2 pass keeps the test fast. Real backups use millions.
    let (dpsl, salt) = (bytes("dpsl", 20), bytes("salt", 20));
    let mut pw = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(PASSWORD.as_bytes(), &dpsl, 1, &mut pw);
    let mut master = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha1>(&pw, &salt, 1, &mut master);

    let mut bag = vec![];
    tlv(&mut bag, b"VERS", &3u32.to_be_bytes());
    tlv(&mut bag, b"TYPE", &1u32.to_be_bytes());
    tlv(&mut bag, b"UUID", &bytes("bag", 16));
    tlv(&mut bag, b"WRAP", &0u32.to_be_bytes());
    tlv(&mut bag, b"SALT", &salt);
    tlv(&mut bag, b"ITER", &1u32.to_be_bytes());
    tlv(&mut bag, b"DPSL", &dpsl);
    tlv(&mut bag, b"DPIC", &1u32.to_be_bytes());
    // Classes 1-4 protect files, 6-11 keychain items. 9-11 are this device only.
    for c in (1..=4u32).chain(6..=11) {
        tlv(&mut bag, b"UUID", &bytes(&format!("uuid{c}"), 16));
        tlv(&mut bag, b"CLAS", &c.to_be_bytes());
        // 2: wrapped with the password key only. 3: the key is first encrypted with the device key,
        // which no backup holds, then wrapped with the password key. Any bytes stand in for that.
        let (w, key) = if c < 9 { (2u32, class_key(c)) } else { (3, bytes(&format!("device{c}"), 32)) };
        tlv(&mut bag, b"WRAP", &w.to_be_bytes());
        tlv(&mut bag, b"KTYP", &0u32.to_be_bytes());
        tlv(&mut bag, b"WPKY", &wrap(&master, &key));
    }

    let db_path = dir.join("plain-Manifest.db");
    let db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT, flags INTEGER, file BLOB);
         CREATE TABLE Properties (key TEXT PRIMARY KEY, value BLOB);",
    )
    .unwrap();
    for (name, item) in contents {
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

/// Run ibt on `-b backup`. `None` runs it with no password and no stdin: a prompt would fail the test.
fn ibt_with(backup: &Path, args: &[&str], password: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ibt"));
    // TZ=UTC fixes the local times that exporters print.
    cmd.arg("-b").arg(backup).args(args).env_remove("IBT_PASSWORD_FILE").env_remove("IBT_TMPDIR").env("TZ", "UTC");
    match password {
        Some(p) => cmd.env("IBT_PASSWORD", p),
        None => cmd.env_remove("IBT_PASSWORD"),
    };
    let out = cmd.stdin(std::process::Stdio::null()).output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    eprintln!("$ ibt {args:?}\n{}{}", text(&out.stdout), text(&out.stderr));
    out
}

fn ibt(backup: &Path, args: &[&str]) -> Output {
    ibt_with(backup, args, Some(PASSWORD))
}

fn ibt_nopw(dir: &Path, args: &[&str]) -> Output {
    ibt_with(dir, args, None)
}

fn ok_nopw(dir: &Path, args: &[&str]) -> String {
    ok_text(ibt_nopw(dir, args), args)
}

fn ok_text(out: Output, args: &[&str]) -> String {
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
    ok_text(ibt(backup, args), args)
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

/// A developer's IBT_* environment must not leak into these runs.
fn bare(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ibt"))
        .args(args)
        .env_remove("IBT_PASSWORD")
        .env_remove("IBT_PASSWORD_FILE")
        .env_remove("IBT_TMPDIR")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn device_commands_refuse_options_they_do_not_use() {
    let t = Tmp::new("unused-opts");
    let b = fixture(&t);
    let bs = b.to_str().unwrap();
    // The refusal must come before any device or password access, so these run without either.
    for (args, opt) in [
        (vec!["-b", bs, "devices"], "-b"),
        (vec!["doctor", "-b", bs], "-b"),
        (vec!["backup", bs, "-b", bs], "-b"),
        (vec!["-b", bs, "restore", bs], "-b"),
        (vec!["devices", "--tmp", bs], "--tmp"),
        (vec!["doctor", "--tmp", bs], "--tmp"),
    ] {
        let out = bare(&args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && err.contains(&format!("does not take {opt}")), "{args:?}: {err}");
    }
    // The environment is not a request: IBT_BACKUP set for other commands must not break doctor.
    let env = Command::new(env!("CARGO_BIN_EXE_ibt")).arg("doctor").env("IBT_BACKUP", &b).output().unwrap();
    assert!(!String::from_utf8_lossy(&env.stderr).contains("does not take"), "{env:?}");

    let help = |c: &str| String::from_utf8_lossy(&bare(&[c, "--help"]).stdout).into_owned();
    for c in ["devices", "doctor"] {
        let h = help(c);
        assert!(!h.contains("--backup") && !h.contains("--tmp"), "{c}: {h}");
    }
    for c in ["backup", "restore"] {
        let h = help(c);
        assert!(!h.contains("--backup") && h.contains("--tmp"), "{c}: {h}");
    }
    for (c, arg) in [("backup", "<ROOT>  "), ("restore", "<DIR>  "), ("doctor", "[PATH]  "), ("extract", "<OUT>  ")] {
        let h = help(c);
        let line = h.lines().find(|l| l.trim_start().starts_with(arg.trim())).unwrap_or_default();
        assert!(line.trim().len() > arg.trim().len(), "{c}: {arg} has no description: {h}");
    }
    for (c, opt) in [("backup", "--udid"), ("restore", "--udid"), ("devices", "--query")] {
        let h = help(c);
        let line = h.lines().find(|l| l.contains(opt)).unwrap_or_default();
        assert!(line.trim().len() > opt.len() + 10, "{c}: {opt} has no description: {h}");
    }
    assert!(String::from_utf8_lossy(&bare(&["--help"]).stdout).contains("roundtrip"));
}

#[test]
fn du_rolls_up_sizes() {
    let t = Tmp::new("du");
    let b = t.0.join("backup");
    let file = |n: usize| Item::File(vec![b'x'; n], 3);
    make_backup_with(
        &b,
        vec![
            ("HomeDomain/Library".into(), Item::Dir),
            ("HomeDomain/Library/Empty".into(), Item::Dir),
            ("HomeDomain/Library/SMS/sms.db".into(), file(300)),
            ("HomeDomain/Library/SMS2/x".into(), file(7)),
            ("HomeDomain/Library/Preferences/a.plist".into(), file(20)),
            ("CameraRollDomain/Media/DCIM/1.JPG".into(), file(1000)),
        ],
    );
    let rows = |args: &[&str]| -> Vec<String> {
        ok(&b, args)
            .lines()
            .filter(|l| !l.starts_with('$'))
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect()
    };
    assert_eq!(rows(&["du", "-d1", "--bytes"]), ["1000 CameraRollDomain", "327 HomeDomain", "1327 total"]);
    // A trailing / is the same folder, and SMS must not take in its sibling SMS2.
    assert_eq!(
        rows(&["du", "HomeDomain/Library/SMS/", "--bytes"]),
        ["300 HomeDomain/Library/SMS", "300 HomeDomain/Library/SMS/sms.db", "300 total"]
    );
    assert_eq!(
        rows(&["du", "HomeDomain/Library/SMS/sms.db", "-d0", "--bytes"]),
        ["300 HomeDomain/Library/SMS/sms.db", "300 total"]
    );
    assert!(ok(&b, &["du", "-d1"]).contains("1 kB  CameraRollDomain"));
    // A folder with no files still gets its own line, as in Unix du.
    assert_eq!(rows(&["du", "HomeDomain/Library/Empty", "--bytes"]), ["0 HomeDomain/Library/Empty", "0 total"]);
    assert_fails(&b, &["du", "NoSuchDomain"], "no entries match: NoSuchDomain");

    let x = t.0.join("extract");
    ok(&b, &["extract", x.to_str().unwrap()]);
    assert_eq!(ok_nopw(&x, &["du", "-d2", "--bytes"]), ok(&b, &["du", "-d2", "--bytes"]));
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
    assert!(out.contains("2 iCloud-only"), "{out}");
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
    // Refused before anything is written: no OUT, no temp base.
    let o = t.0.join("o");
    let r = ibt(&out, &["extract", o.to_str().unwrap()]);
    assert!(!r.status.success() && String::from_utf8_lossy(&r.stderr).contains("extract needs a backup folder"));
    assert!(!o.exists(), "OUT must not be created");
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
    // Counted by hand: Home, ManagedPreferences, SysSharedContainer, Keychain, App, CameraRoll, Media, AppDomainGroup, Health.
    assert_eq!(want.as_deref(), Some("domain types: 9"));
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
    let folders_only = t.0.join("folders-only");
    let mut c = contents();
    c.retain(|(n, i)| !n.starts_with("CameraRollDomain/") || matches!(i, Item::Dir));
    make_backup_with(&folders_only, c);
    assert_fails(
        &folders_only,
        &["scan", "x", "--domain", "CameraRollDomain"],
        "--domain CameraRollDomain matches no files",
    );
    // An OUT that already exists is not ours to remove.
    let pre = t.0.join("pre");
    fs::create_dir(&pre).unwrap();
    assert_fails(&b, &["extract", pre.to_str().unwrap(), "nomatch-xyz"], "no entries match");
    assert!(pre.is_dir() && fs::read_dir(&pre).unwrap().next().is_none(), "pre-existing OUT must stay, empty");
    // A real search with no hit is a result, not an error.
    assert!(ok(&b, &["scan", "nomatch-xyz"]).contains("0 files matched"));
}

#[test]
fn out_inside_a_backup_is_refused() {
    let t = Tmp::new("out-inside");
    let b = fixture(&t);
    let ex = t.0.join("ex");
    ok(&b, &["extract", ex.to_str().unwrap()]);
    let link = t.0.join("link");
    std::os::unix::fs::symlink(&b, &link).unwrap();
    let names = |d: &Path| fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>();
    let (before, top, ex_before) = (tree(&b), names(&b), tree(&ex));
    // OUT inside the backup, OUT not there yet two levels deep, OUT equal to the backup,
    // and OUT reached through a symlink to the backup. The source can be the backup or an
    // extract folder: OUT in any backup is refused.
    for out in [b.join("apps"), b.join("new/deep"), b.clone(), link.join("apps")] {
        for (src, cmd) in [(&b, "export"), (&b, "extract"), (&ex, "export")] {
            let mut args = vec![cmd, out.to_str().unwrap()];
            if cmd == "export" {
                args.push("--all");
            }
            let r = ibt(src, &args);
            let err = String::from_utf8_lossy(&r.stderr);
            assert!(!r.status.success(), "{cmd} into {out:?} must fail");
            assert!(err.contains("ibt never writes to a backup"), "{cmd} {out:?}: {err}");
        }
    }
    assert_eq!(tree(&b), before, "the backup must not change");
    assert_eq!(names(&b), top, "nothing new in the backup");
    assert!(!b.join(".ibt-tmp").exists(), "no temp base in the backup");
    // From an extract folder, OUT may be the folder itself, but not inside its files folder.
    for out in [ex.join("files"), ex.join("files/HomeDomain/new")] {
        let r = ibt_nopw(&ex, &["export", out.to_str().unwrap(), "--all"]);
        let err = String::from_utf8_lossy(&r.stderr);
        assert!(!r.status.success() && err.contains("files folder of the extract folder"), "{out:?}: {err}");
    }
    assert_eq!(tree(&ex), ex_before, "the extract folder must not change");
    assert!(!ex.join("files/.ibt-tmp").exists());
}

#[test]
fn no_write_into_any_files_folder_or_backup_temp() {
    let t = Tmp::new("any-files");
    let b = fixture(&t);
    let (x1, x2) = (t.0.join("x1"), t.0.join("x2"));
    ok(&b, &["extract", x1.to_str().unwrap()]);
    ok(&b, &["extract", x2.to_str().unwrap()]);
    let (b_before, x2_before) = (tree(&b), tree(&x2));
    // OUT in the files folder of an extract that is not the source.
    for out in [x2.join("files"), x2.join("files/new")] {
        for (src, cmd) in [(&b, "export"), (&b, "extract"), (&x1, "export")] {
            let mut args = vec![cmd, out.to_str().unwrap()];
            if cmd == "export" {
                args.push("--all");
            }
            let r = ibt(src, &args);
            let err = String::from_utf8_lossy(&r.stderr);
            assert!(!r.status.success() && err.contains("files folder of the extract folder"), "{cmd} {out:?}: {err}");
        }
    }
    // A temp folder in a backup or in an extract's files folder, for any command.
    for tmp in [b.join("t"), x2.join("files/t")] {
        for args in [vec!["ls"], vec!["export", t.0.join("o").to_str().unwrap(), "--all"]] {
            let mut a = vec!["--tmp", tmp.to_str().unwrap()];
            a.extend(args.iter().copied());
            let r = ibt(&b, &a);
            let err = String::from_utf8_lossy(&r.stderr);
            assert!(!r.status.success() && err.contains("--tmp"), "{a:?}: {err}");
        }
    }
    assert_eq!(tree(&b), b_before, "the backup must not change");
    assert_eq!(tree(&x2), x2_before, "the other extract must not change");
}

/// The files of an extract and of exports in one OUT. Exports are the folders named by a data
/// type, `exports/`, and the export index.
type Files = std::collections::BTreeMap<PathBuf, Vec<u8>>;
fn split(out: &Path) -> (Files, Files) {
    const DATA: [&str; 15] = [
        "contacts",
        "messages",
        "calendar",
        "reminders",
        "calls",
        "voicemail",
        "notes",
        "whatsapp",
        "voice-memos",
        "safari",
        "health",
        "photos",
        "exports",
        "index.html",
        "index.json",
    ];
    tree(out).into_iter().partition(|(p, _)| !DATA.iter().any(|d| p.starts_with(d)))
}

#[test]
fn extract_then_export_share_out() {
    let t = Tmp::new("share-extract-first");
    let b = fixture(&t);
    let x = t.0.join("x");
    let xs = x.to_str().unwrap();
    ok(&b, &["extract", xs]);
    // Another run's temp folder in the shared temp base.
    let other = x.join(".ibt-tmp/ibt-other");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("keep"), "x").unwrap();
    let (before, ls, info) = (tree(&x), ok_nopw(&x, &["ls", "-l"]), ok_nopw(&x, &["info"]));
    // The comparison covers every top-level file of the extract and all of files/.
    for f in ["index.tsv", "Manifest.db", "Manifest.plist", "Info.plist", "Status.plist"] {
        assert!(before.contains_key(Path::new(f)), "{f}");
    }
    assert!(before.keys().any(|k| k.starts_with("files")));
    // The usual way: exports in X/exports. X itself works too, and a backup can export into X.
    ok_nopw(&x, &["export", x.join("exports").to_str().unwrap(), "--all"]);
    ok_nopw(&x, &["export", xs, "calls"]);
    ok(&b, &["export", xs, "contacts"]);
    // A failed run cleans up only what it made.
    assert_fails(&b, &["extract", xs, "nomatch-xyz"], "no entries match");
    let (extract, exports) = split(&x);
    assert_eq!(
        subdirs(&x.join("exports")),
        [
            "calendar",
            "calls",
            "contacts",
            "messages",
            "notes",
            "reminders",
            "safari",
            "voice-memos",
            "voicemail",
            "whatsapp"
        ]
    );
    assert!(exports.keys().any(|k| k.starts_with("calls")) && exports.keys().any(|k| k.starts_with("contacts")));
    assert_eq!(extract, before, "export must not touch the extract");
    assert_eq!(ok_nopw(&x, &["ls", "-l"]), ls);
    assert_eq!(ok_nopw(&x, &["info"]), info);
    assert!(other.join("keep").exists(), "another run's temp folder must stay");
}

#[test]
fn export_then_extract_share_out() {
    let t = Tmp::new("share-export-first");
    let b = fixture(&t);
    let out = t.0.join("out");
    let o = out.to_str().unwrap();
    ok(&b, &["export", o, "--all"]);
    let (none, exports) = split(&out);
    assert!(none.is_empty() && !exports.is_empty());
    ok(&b, &["extract", o]);
    let (extract, after) = split(&out);
    assert!(extract.contains_key(Path::new("index.tsv")) && out.join("files").is_dir());
    assert_eq!(after, exports, "extract must not touch exports");
}

#[test]
fn audit_backup_and_export() {
    let t = Tmp::new("audit");
    let b = fixture(&t);
    let out = t.0.join("out");
    ok(&b, &["extract", out.to_str().unwrap()]);
    for dir in [&b, &out] {
        let a = ok(dir, &["audit", "--all"]);
        assert!(a.contains("9 items. 2 are \"this device only\""), "{a}");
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

/// Every file under `dir` with its bytes, by relative path, leaving out the temp base.
fn tree(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            match p.is_dir() {
                _ if p.file_name().unwrap() == ".ibt-tmp" => {}
                true => todo.push(p),
                false => {
                    out.insert(p.strip_prefix(dir).unwrap().to_path_buf(), fs::read(&p).unwrap());
                }
            }
        }
    }
    out
}

/// Export DATA from the backup and from an extract of it. Requires the same files and bytes
/// (ignoring `.ibt-tmp`), and no password for the extract folder, unless DATA has passwords.
/// Returns the backup's OUT.
fn export_both(t: &Tmp, data: &[&str]) -> PathBuf {
    let b = fixture(t);
    let (ex, from_backup, from_extract) = (t.0.join("ex"), t.0.join("out"), t.0.join("out-ex"));
    ok(&b, &["extract", ex.to_str().unwrap()]);
    let run = |src: &Path, out: &Path, pw: bool| {
        let mut args = vec!["export", out.to_str().unwrap()];
        args.extend(data);
        match pw {
            true => ok(src, &args),
            false => ok_nopw(src, &args),
        }
    };
    run(&b, &from_backup, true);
    run(&ex, &from_extract, data.contains(&"passwords"));
    let want = tree(&from_backup);
    assert!(!want.is_empty(), "the export wrote nothing");
    assert_eq!(want, tree(&from_extract), "a backup and its extract folder must export the same bytes");
    from_backup
}

/// Folders in `dir`, sorted, not counting the `.ibt-tmp` temp base.
fn subdirs(dir: &Path) -> Vec<String> {
    let mut v: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir() && p.file_name().unwrap() != ".ibt-tmp")
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// File names in `dir`, sorted.
fn list(dir: &Path) -> Vec<String> {
    let mut v: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// The standard entries without the address book.
fn without_contacts() -> Vec<(String, Item)> {
    let mut c = contents();
    c.retain(|(n, _)| !n.contains("AddressBook"));
    c
}

/// The standard entries without any app data that `export` reads.
fn without_app_data() -> Vec<(String, Item)> {
    let mut c = without_contacts();
    c.retain(|(n, _)| {
        !n.contains("/SMS/")
            && !n.contains("/Calendar")
            && !n.contains("/CallHistoryDB")
            && !n.contains("/Voicemail")
            && !n.contains("group.com.apple.notes")
            && !n.contains("WhatsApp")
            && !n.contains("VoiceMemos")
            && !n.contains("/Safari")
            && !n.contains("group.com.apple.reminders")
            && !n.contains("HealthDomain")
            && !n.contains("CameraRollDomain/Media/")
    });
    c
}

#[test]
fn export_contacts() {
    let t = Tmp::new("export-contacts");
    let out = export_both(&t, &["contacts"]);
    assert_eq!(list(&out.join("contacts")), ["contacts.json", "contacts.vcf"]);
    let v = fs::read_to_string(out.join("contacts/contacts.vcf")).unwrap();
    assert_eq!(v.matches("BEGIN:VCARD\r\n").count(), 2);
    assert_eq!(v.matches("END:VCARD\r\n").count(), 2);
    assert!(v.starts_with("BEGIN:VCARD\r\nVERSION:3.0\r\n"));
    assert!(v.contains("TEL;TYPE=Mobile:+1 (555) 010-1234\r\n"));
    assert!(v.contains("FN:Bob\\, Jr.\r\n"));
    assert!(v.contains("ADR;TYPE=Home:;;1 Main St;Springfield;;12345;US\r\n"));
    // Alice's other fields.
    assert!(v.contains("N:Smith;Alice;;;\r\n"));
    assert!(v.contains("FN:Alice Smith\r\n"));
    assert!(v.contains("ORG:Acme;R&D\r\n"));
    assert!(v.contains("TITLE:Engineer\r\n"));
    assert!(v.contains("NICKNAME:Al\r\n"));
    assert!(v.contains("NOTE:line1\\nline2\\, ok\r\n"));
    assert!(v.contains("BDAY:2002-01-01\r\n"));
    assert!(v.contains("EMAIL;TYPE=Home:alice@example.com\r\n"));
    assert!(v.contains("URL:https://example.com/alice\r\n"));
    // Bob has no label, so no TYPE.
    assert!(v.contains("EMAIL:Bob@Example.com\r\n"));
    assert!(v.contains("N:;Bob\\, Jr.;;;\r\n"));
    // The full-size photo wins over the thumbnail. A person with only a thumbnail gets that.
    assert!(v.contains("PHOTO;ENCODING=b;TYPE=JPEG:AQIDBA==\r\n"));
    assert!(!v.contains("BQUFBQ=="));
    assert!(v.contains("PHOTO;ENCODING=b;TYPE=JPEG:CQkJCQ==\r\n"));
    // Cards are sorted by ROWID.
    assert!(v.find("FN:Alice Smith").unwrap() < v.find("FN:Bob").unwrap());
}

#[test]
fn export_contacts_json() {
    let t = Tmp::new("export-contacts-json");
    let out = export_both(&t, &["contacts"]);
    let dir = out.join("contacts");
    let vcf = fs::read_to_string(dir.join("contacts.vcf")).unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("contacts.json")).unwrap()).unwrap();
    assert_eq!(json["version"], 1);
    let list = json["contacts"].as_array().unwrap();
    let cards: Vec<&str> = vcf.split("BEGIN:VCARD\r\n").skip(1).collect();
    assert_eq!(list.len(), vcf.matches("BEGIN:VCARD").count());
    assert_eq!(list.len(), cards.len());
    let unescape = |s: &str| s.replace("\\n", "\n").replace("\\,", ",").replace("\\;", ";").replace("\\\\", "\\");
    for (c, card) in list.iter().zip(&cards) {
        let fn_ = card.lines().find_map(|l| l.strip_prefix("FN:")).unwrap();
        assert_eq!(c["display_name"], unescape(fn_).as_str());
        for (key, tag) in [("phones", "TEL"), ("emails", "EMAIL")] {
            for m in c[key].as_array().unwrap() {
                let line = format!("{}:{}", tag, m["value"].as_str().unwrap().replace(',', "\\,"));
                assert!(card.lines().any(|l| l.starts_with(tag) && l.ends_with(&line[tag.len()..])), "{line}");
            }
        }
        assert_eq!(c["photo_jpeg_base64"].is_string(), card.contains("PHOTO;"));
    }
    let alice = &list[0];
    assert_eq!(alice["first"], "Alice");
    assert_eq!(alice["organization"], "Acme");
    assert_eq!(alice["note"], "line1\nline2, ok");
    assert_eq!(alice["birthday"], "2002-01-01");
    assert_eq!(alice["phones"][0]["label"], "Mobile");
    assert_eq!(alice["urls"][0]["value"], "https://example.com/alice");
    assert_eq!(alice["photo_jpeg_base64"], "AQIDBA==");
    let bob = &list[1];
    assert!(bob["birthday"].is_null());
    assert_eq!(bob["emails"][0]["label"], "");
    assert_eq!(alice["addresses"][0]["street"], "1 Main St");
    assert_eq!(alice["addresses"][0]["label"], "Home");
    assert_eq!(bob["photo_jpeg_base64"], "CQkJCQ==");
}

#[test]
fn export_calendar() {
    let t = Tmp::new("export-calendar");
    let out = export_both(&t, &["calendar"]);
    assert_eq!(list(&out.join("calendar")), ["Orphaned.ics", "Orphaned.json", "Work-1.ics", "Work-1.json"]);
    // An event whose calendar row is gone is kept, in its own file.
    let lost = fs::read_to_string(out.join("calendar/Orphaned.ics")).unwrap();
    assert!(lost.contains("UID:lost-uid\r\n") && lost.contains("SUMMARY:Lost\r\n"), "{lost}");
    assert!(!lost.contains("dentist-uid"));
    let ics = fs::read_to_string(out.join("calendar/Work-1.ics")).unwrap();
    assert!(!ics.contains("Lost"));
    assert!(ics.starts_with("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n"));
    assert!(ics.ends_with("END:VEVENT\r\nEND:VCALENDAR\r\n"));
    assert_eq!(ics.matches("BEGIN:VEVENT\r\n").count(), 4);
    // Only the moved occurrence has a RECURRENCE-ID, even though "Plain" stores orig_date 0.
    assert_eq!(ics.matches("RECURRENCE-ID").count(), 1);
    assert!(ics.contains("UID:plain-uid\r\nDTSTAMP:20240302T140000Z\r\n"), "{ics}");
    assert!(ics.contains("SUMMARY:Dentist\\, 2pm\r\n"));
    assert!(ics.contains("UID:dentist-uid\r\n"));
    assert!(ics.contains("DESCRIPTION:Bring forms\r\n"));
    assert!(ics.contains("URL:https://example.com/d\r\n"));
    assert!(ics.contains("DTSTART:20240301T140000Z\r\nDTEND:20240301T150000Z\r\n"));
    // The weekly rule stores COUNT and an end date too. RFC 5545 allows only one: COUNT wins.
    assert!(ics.contains("RRULE:FREQ=WEEKLY;INTERVAL=1;COUNT=4\r\n"), "{ics}");
    // No COUNT when it is 0. UNTIL has the type of DTSTART.
    assert!(ics.contains("RRULE:FREQ=DAILY;INTERVAL=2;UNTIL=20240310\r\n"), "{ics}");
    // All-day: iOS stores the last day, iCalendar wants the day after.
    assert!(ics.contains("DTSTART;VALUE=DATE:20240301\r\nDTEND;VALUE=DATE:20240302\r\n"));
    // A moved occurrence keeps the parent's UID and says which occurrence it replaces.
    assert!(ics.contains("UID:dentist-uid\r\nRECURRENCE-ID:20240315T140000Z\r\n"), "{ics}");
    assert!(!ics.contains("moved-uid"));
    assert!(ics.contains("LOCATION:Clinic\\, 1 Main St\r\n"));
    // DTSTAMP is the start, not the export time, and is a date-time even for an all-day event.
    assert!(ics.contains("DTSTAMP:20240301T140000Z\r\n"));
    assert!(ics.contains("DTSTAMP:20240301T000000Z\r\n"));
    assert!(!ics.contains("Secret"));
    assert!(!ics.contains("Far future") && !ics.contains("1970"));
    assert!(ics.find("DTSTART:20240301T140000Z") < ics.find("RECURRENCE-ID"));
    // Sorted by start: the all-day event (midnight) comes before the 2pm visit.
    assert!(ics.find("DTSTART;VALUE=DATE:20240301") < ics.find("DTSTART:20240301T140000Z"));
}

/// A backup whose only calendar "Work" holds `items` (CalendarItem rows) and `recurrences`.
fn with_calendar(t: &Tmp, items: &str, recurrences: &str) -> PathBuf {
    let db = sqlite_bytes(&format!(
        "{CALENDAR_SCHEMA}
         INSERT INTO Calendar VALUES (1, 'Work');
         INSERT INTO CalendarItem VALUES {items};
         INSERT INTO Recurrence VALUES {recurrences};"
    ));
    with_file(t, CALENDAR_DB, db)
}

#[test]
fn export_calendar_all_day_moved_occurrence() {
    let t = Tmp::new("export-calendar-allday-moved");
    let (day, moved, from) = (cocoa_secs(1_709_251_200), cocoa_secs(1_709_942_400), cocoa_secs(1_709_856_000));
    let b = with_calendar(
        &t,
        &format!(
            "(1, 'Gym', NULL, NULL, {day}, {day} + 86399, 1, 1, 'gym-uid', NULL, 0, NULL, 0),
             (2, 'Gym', NULL, NULL, {moved}, {moved} + 86399, 1, 1, 'gym-moved', NULL, 1, {from}, 0)"
        ),
        "(1, 2, 1, 4, NULL)",
    );
    let out = t.0.join("out");
    ok(&b, &["export", out.to_str().unwrap(), "calendar"]);
    let ics = fs::read_to_string(out.join("calendar/Work-1.ics")).unwrap();
    // RECURRENCE-ID has the type of DTSTART.
    assert!(ics.contains("RECURRENCE-ID;VALUE=DATE:20240308\r\n"), "{ics}");
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(out.join("calendar/Work-1.json")).unwrap()).unwrap();
    assert_eq!(json["events"][1]["recurrence_id"], "2024-03-08");
}

#[test]
fn export_calendar_json() {
    let t = Tmp::new("export-calendar-json");
    let out = export_both(&t, &["calendar"]);
    for stem in ["Orphaned", "Work-1"] {
        let ics = fs::read_to_string(out.join(format!("calendar/{stem}.ics"))).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(out.join(format!("calendar/{stem}.json"))).unwrap()).unwrap();
        assert_eq!(json["version"], 1);
        let events = json["events"].as_array().unwrap();
        assert_eq!(events.len(), ics.matches("BEGIN:VEVENT").count());
        for e in events {
            let uid = format!("UID:{}\r\n", e["uid"].as_str().unwrap());
            assert!(ics.contains(&uid), "{uid}");
        }
    }
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(out.join("calendar/Work-1.json")).unwrap()).unwrap();
    assert_eq!(json["calendar"], "Work");
    let events = json["events"].as_array().unwrap();
    let all_day = events.iter().find(|e| e["all_day"] == true).unwrap();
    assert_eq!(all_day["start"].as_str().unwrap().len(), 10);
    // The last day as iOS stores it, not the day after.
    assert_eq!(all_day["end"], all_day["start"]);
    let timed = events.iter().find(|e| e["uid"] == "dentist-uid" && e["recurrence_id"].is_null()).unwrap();
    assert_eq!(timed["start"], "2024-03-01T14:00:00+00:00");
    let moved = events.iter().find(|e| e["uid"] == "dentist-uid" && e["recurrence_id"].is_string()).unwrap();
    assert_eq!(moved["location"], "Clinic, 1 Main St");
    assert_eq!(moved["recurrence_id"], "2024-03-15T14:00:00+00:00");
    let weekly = events.iter().find(|e| e["recurrence"]["frequency"] == "weekly").unwrap();
    assert_eq!(weekly["recurrence"]["count"], 4);
    assert!(weekly["recurrence"]["until"].is_null());
}

#[test]
fn export_calendar_end_past_the_last_date_is_skipped() {
    let t = Tmp::new("export-calendar-max-end");
    let s = cocoa_secs(1_709_301_600);
    // 262142-12-31 23:59:59, the last second chrono can hold. An all-day DTEND is the day after: out of range.
    let last = cocoa_secs(8_210_266_876_799);
    let b = with_calendar(
        &t,
        &format!(
            "(1, 'Plain', NULL, NULL, {s}, {s} + 3600, 0, 1, 'plain-uid', NULL, 0, NULL, 0),
             (2, 'Edge', NULL, NULL, {s}, {last}, 1, 1, 'edge-uid', NULL, 0, NULL, 0)"
        ),
        "(9, 1, 1, 0, NULL)",
    );
    let out = t.0.join("out");
    let text = ok(&b, &["export", out.to_str().unwrap(), "calendar"]);
    assert!(text.contains("calendar: 1 calendars, 1 events, 1 skipped\n"), "{text}");
    let ics = fs::read_to_string(out.join("calendar/Work-1.ics")).unwrap();
    assert!(ics.contains("SUMMARY:Plain\r\n") && !ics.contains("Edge"), "{ics}");
    assert_eq!(ics.matches("BEGIN:VEVENT").count(), ics.matches("END:VEVENT").count(), "{ics}");
}

#[test]
fn export_calendar_summary() {
    let t = Tmp::new("export-calendar-summary");
    let out = t.0.join("out");
    let text = ok(&fixture(&t), &["export", out.to_str().unwrap(), "calendar"]);
    assert!(text.contains("calendar: 2 calendars, 5 events, 1 skipped\n"), "{text}");
}

#[test]
fn export_calls() {
    let t = Tmp::new("export-calls");
    let out = export_both(&t, &["calls"]);
    assert_eq!(list(&out.join("calls")), ["calls.csv", "calls.json"]);
    let csv = fs::read_to_string(out.join("calls/calls.csv")).unwrap();
    let rows: Vec<&str> = csv.lines().collect();
    assert_eq!(rows[0], "date,direction,answered,duration_s,type,number,name");
    assert_eq!(rows.len(), 7);
    // Sorted by date; the call with no date goes last, with an empty date field.
    assert!(rows[1..6].windows(2).all(|w| w[0] <= w[1]), "{csv}");
    assert!(rows[6].starts_with(",in,yes,4,phone,+15550100098,"), "{csv}");
    assert!(rows[1..6].iter().all(|r| r.starts_with("2024-")), "{csv}");
    assert!(csv.contains(",facetime-video,+15550100000,"), "{csv}");
    assert!(csv.contains(",out,yes,3,99,+15550100099,"), "{csv}");
    assert!(csv.contains(",out,yes,61,phone,+15550101234,Alice"), "{csv}");
    assert!(csv.contains(",in,no,0,facetime-audio,bob@example.com,\"Bob, Jr.\""), "{csv}");
    assert!(csv.contains("\"+1 555 \"\"x\"\", y\""), "{csv}");
}

#[test]
fn export_calls_json() {
    let t = Tmp::new("export-calls-json");
    let out = export_both(&t, &["calls"]);
    let csv = fs::read_to_string(out.join("calls/calls.csv")).unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(out.join("calls/calls.json")).unwrap()).unwrap();
    assert_eq!(json["version"], 1);
    let calls = json["calls"].as_array().unwrap();
    let rows: Vec<Vec<String>> = csv.lines().skip(1).map(parse_csv_line).collect();
    assert_eq!(calls.len(), rows.len());
    for (c, r) in calls.iter().zip(&rows) {
        assert_eq!(c["direction"], r[1].as_str());
        assert_eq!(c["answered"], r[2] == "yes");
        assert_eq!(c["duration_s"], r[3].parse::<i64>().unwrap());
        assert_eq!(c["type"], r[4].as_str());
        assert_eq!(c["number"], r[5].as_str());
        assert_eq!(c["name"], r[6].as_str());
        match c["date"].as_str() {
            None => assert_eq!(r[0], ""),
            Some(d) => assert_eq!(d.replace('T', " ").strip_suffix("+00:00").unwrap(), r[0]),
        }
    }
    assert!(calls.iter().any(|c| c["date"].is_null()));
}

/// Splits one CSV line with quoted fields (no line breaks inside).
fn parse_csv_line(l: &str) -> Vec<String> {
    let (mut out, mut cur, mut q) = (vec![], String::new(), false);
    let mut it = l.chars().peekable();
    while let Some(c) = it.next() {
        match (c, q) {
            ('"', true) if it.peek() == Some(&'"') => {
                cur.push('"');
                it.next();
            }
            ('"', _) => q = !q,
            (',', false) => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// The standard backup with the file `name` replaced by `data`.
fn with_file(t: &Tmp, name: &str, data: Vec<u8>) -> PathBuf {
    let mut c = contents();
    for (n, item) in c.iter_mut() {
        if n == name {
            *item = Item::File(data.clone(), 3);
        }
    }
    let b = t.0.join("backup");
    make_backup_with(&b, c);
    b
}

#[test]
fn export_calls_empty_table_writes_header() {
    let t = Tmp::new("export-calls-empty");
    let db = sqlite_bytes(
        "CREATE TABLE ZCALLRECORD (Z_PK INTEGER PRIMARY KEY, ZDATE REAL, ZDURATION REAL, ZORIGINATED INTEGER,
            ZANSWERED INTEGER, ZCALLTYPE INTEGER, ZADDRESS BLOB);",
    );
    let b = with_file(&t, CALLS_DB, db);
    let out = t.0.join("out");
    let text = ok(&b, &["export", out.to_str().unwrap(), "calls"]);
    assert!(text.contains("calls: 0 calls\n"), "{text}");
    let csv = fs::read_to_string(out.join("calls/calls.csv")).unwrap();
    assert_eq!(csv, "date,direction,answered,duration_s,type,number,name\n");
}

#[test]
fn export_voicemail_json() {
    let t = Tmp::new("export-voicemail-json");
    let out = export_both(&t, &["voicemail"]);
    let dir = out.join("voicemail");
    let csv = fs::read_to_string(dir.join("voicemail.csv")).unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("voicemail.json")).unwrap()).unwrap();
    assert_eq!(json["version"], 1);
    let list = json["voicemails"].as_array().unwrap();
    let rows: Vec<Vec<String>> = csv.lines().skip(1).map(parse_csv_line).collect();
    assert_eq!(list.len(), rows.len());
    for (v, r) in list.iter().zip(&rows) {
        assert_eq!(v["number"], r[1].as_str());
        assert_eq!(v["name"], r[2].as_str());
        assert_eq!(v["duration_s"], r[3].parse::<i64>().unwrap());
        assert_eq!(v["trashed"], r[4] == "yes");
        match v["date"].as_str() {
            None => assert_eq!(r[0], ""),
            Some(d) => assert_eq!(d.replace('T', " ").strip_suffix("+00:00").unwrap(), r[0]),
        }
        match v["file"].as_str() {
            None => assert_eq!(r[5], ""),
            Some(f) => {
                assert_eq!(f, r[5]);
                assert!(dir.join(f).exists());
            }
        }
    }
    assert!(list.iter().any(|v| v["file"].is_null()));
    assert!(list.iter().any(|v| v["file"].is_string()));
}

#[test]
fn export_voice_memos() {
    let t = Tmp::new("export-voice-memos");
    let out = export_both(&t, &["voice-memos"]);
    let dir = out.join("voice-memos");
    let (a, b) = ("2024-03-01_1400-Standup, daily-1.m4a", "2024-03-01_1401-Idea_2-2.qta");
    assert_eq!(list(&dir), [a, b, "voice-memos.csv", "voice-memos.json"]);
    assert_eq!(fs::read(dir.join(a)).unwrap(), b"m4a audio");
    assert_eq!(fs::read(dir.join(b)).unwrap(), b"qta audio");
    let csv = fs::read_to_string(dir.join("voice-memos.csv")).unwrap();
    let rows: Vec<&str> = csv.lines().collect();
    assert_eq!(rows[0], "date,title,duration_s,file");
    assert_eq!(rows[1], format!("2024-03-01 14:00:00,\"Standup, daily\",12,\"{a}\""));
    assert_eq!(rows[2], format!("2024-03-01 14:01:00,Idea/2,5,{b}"));
    assert_eq!(rows[3], "2024-03-01 14:02:00,Gone,3,");
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("voice-memos.json")).unwrap()).unwrap();
    assert_eq!(json["version"], 1);
    let l = json["voice_memos"].as_array().unwrap();
    assert_eq!(l.len(), 3);
    assert_eq!(l[0]["date"], "2024-03-01T14:00:00+00:00");
    assert_eq!(l[0]["title"], "Standup, daily");
    assert_eq!(l[0]["duration_s"], 12);
    assert_eq!(l[0]["file"], a);
    assert_eq!(l[1]["file"], b);
    assert!(l[2]["file"].is_null());
    let text = ok(&t.0.join("backup"), &["export", t.0.join("out2").to_str().unwrap(), "voice-memos"]);
    assert!(text.contains("voice-memos: 3 voice memos (1 missing, 0 failed)\n"), "{text}");
}

#[test]
fn export_safari() {
    let t = Tmp::new("export-safari");
    let out = export_both(&t, &["safari"]);
    let dir = out.join("safari");
    assert_eq!(list(&dir), ["bookmarks.html", "bookmarks.json", "history.csv", "history.json"]);
    assert_eq!(
        fs::read_to_string(dir.join("history.csv")).unwrap(),
        "date,title,url,loaded\n2024-03-01 00:00:00,Beta,https://h2.example/b,yes\n\
         2024-03-01 00:01:00,\"Alpha, \"\"one\"\"\",https://h1.example/a,yes\n\
         2024-03-01 01:00:00,,https://h1.example/a,no\n"
    );
    let h: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("history.json")).unwrap()).unwrap();
    assert_eq!(h["version"], 1);
    assert_eq!(h["visits"].as_array().unwrap().len(), 3);
    assert_eq!(
        h["visits"][1],
        serde_json::json!({"date": "2024-03-01T00:01:00+00:00", "title": "Alpha, \"one\"", "url": "https://h1.example/a", "loaded": true})
    );
    assert_eq!(h["visits"][2]["title"], "");
    assert_eq!(h["visits"][2]["loaded"], false);
    let html = fs::read_to_string(dir.join("bookmarks.html")).unwrap();
    assert!(html.starts_with("<!DOCTYPE NETSCAPE-Bookmark-file-1>"), "{html}");
    let at = |s: &str| html.find(s).unwrap_or_else(|| panic!("{s} missing in {html}"));
    assert!(at("<H3>Favorites</H3>") < at("First") && at("First") < at("<H3>Sub</H3>"));
    assert!(at("<H3>Sub</H3>") < at(">Second<") && at(">Second<") < at("<H3>Bookmarks Menu</H3>"));
    assert!(at("<H3>Bookmarks Menu</H3>") < at("<H3>Reading List</H3>"));
    assert!(at("Unread item") < at("Read item"));
    assert!(
        html.contains("<A HREF=\"https://b.example/?x=1&amp;y=2\">Fish &lt;&amp;&gt; &quot;Chips&quot; it&#39;s</A>"),
        "{html}"
    );
    assert!(!html.contains("No url") && !html.contains("Empty url"), "{html}");
    assert!(!html.contains("Deleted one") && !html.contains("gone.example"));
    assert!(!html.contains("Hidden folder") && !html.contains("Empty special"));
    assert!(html.contains("javascript:alert(1)"), "the URL stays as text");
    assert!(!html.contains("HREF=\"javascript"), "{html}");
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("bookmarks.json")).unwrap()).unwrap();
    assert_eq!(json["version"], 1);
    let b = json["bookmarks"].as_array().unwrap();
    assert_eq!(b.len(), 2);
    assert_eq!(b[0]["title"], "Favorites");
    let kids = b[0]["children"].as_array().unwrap();
    assert_eq!(kids[0], serde_json::json!({"title": "First", "url": "https://a.example/"}));
    assert_eq!(kids[1]["title"], "Sub");
    assert_eq!(kids[1]["children"][0]["url"], "https://sub.example/");
    assert_eq!(b[1]["title"], "Bookmarks Menu");
    assert_eq!(b[1]["children"].as_array().unwrap().len(), 2);
    assert_eq!(b[1]["children"][1]["url"], "javascript:alert(1)");
    assert_eq!(
        json["reading_list"],
        serde_json::json!([
            {"title": "Unread item", "url": "https://r.example/unread", "read": false},
            {"title": "Read item", "url": "https://r.example/read", "read": true}
        ])
    );
    let text = ok(&t.0.join("backup"), &["export", t.0.join("out2").to_str().unwrap(), "safari"]);
    assert!(text.contains("safari: 4 bookmarks in 3 folders, 2 in the Reading List, 3 history visits\n"), "{text}");
}

#[test]
fn export_reminders() {
    let t = Tmp::new("export-reminders");
    let out = export_both(&t, &["reminders"]);
    let dir = out.join("reminders");
    // The empty store adds nothing. The deleted and smart lists are not exported.
    assert_eq!(list(&dir), ["Groceries.ics", "Groceries.json", "Work.ics", "Work.json"]);
    let g = fs::read_to_string(dir.join("Groceries.ics")).unwrap();
    assert!(g.starts_with("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n"), "{g}");
    assert!(g.ends_with("END:VTODO\r\nEND:VCALENDAR\r\n"), "{g}");
    assert!(g.contains("X-WR-CALNAME:Groceries\r\n"));
    assert_eq!(g.matches("BEGIN:VTODO\r\n").count(), 1);
    assert!(g.contains("UID:uid-milk\r\nDTSTAMP:20240301T090000Z\r\n"), "{g}");
    assert!(g.contains("SUMMARY:Buy milk\r\nDESCRIPTION:2 litres\r\n"), "{g}");
    assert!(g.contains("DUE;VALUE=DATE:20240301\r\n"), "{g}");
    assert!(g.contains("DTSTART;VALUE=DATE:20240301\r\n"), "{g}");
    assert!(g.contains("STATUS:NEEDS-ACTION\r\n") && g.contains("CREATED:20240301T090000Z\r\n"), "{g}");
    assert!(!g.contains("PRIORITY") && !g.contains("COMPLETED:"), "{g}");
    assert!(!g.contains("Deleted reminder") && !g.contains("In deleted list"), "{g}");
    let w = fs::read_to_string(dir.join("Work.ics")).unwrap();
    assert_eq!(w.matches("BEGIN:VTODO\r\n").count(), 3);
    assert!(w.contains("SUMMARY:Pay bill\r\n"), "{w}");
    assert!(w.contains("STATUS:COMPLETED\r\nCOMPLETED:20240302T090000Z\r\n"), "{w}");
    assert!(w.contains("PRIORITY:1\r\n") && w.contains("PRIORITY:5\r\n") && w.contains("PRIORITY:9\r\n"), "{w}");
    // The subtask has no stored id, so it gets one. It points at its parent.
    assert!(w.contains("UID:reminder-3\r\n") && w.contains("RELATED-TO:uid-pay\r\n"), "{w}");
    assert!(w.contains("DUE:20240303T090000Z\r\n"), "{w}");
    assert!(w.contains("SUMMARY:A\\, b\\; c\\\\ d\\nline two\r\n"), "{w}");
    assert!(!w.contains("Old list") && !w.contains("Smart"));
    let j: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("Groceries.json")).unwrap()).unwrap();
    assert_eq!(
        j,
        serde_json::json!({"version": 1, "list": "Groceries", "reminders": [{
            "title": "Buy milk", "notes": "2 litres", "due": "2024-03-01", "all_day": true,
            "start": "2024-03-01", "completed": false, "completed_date": null,
            "created": "2024-03-01T09:00:00+00:00", "priority": 0, "flagged": true, "parent": null
        }]})
    );
    let j: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("Work.json")).unwrap()).unwrap();
    let l = j["reminders"].as_array().unwrap();
    assert_eq!(l.len(), 3);
    assert_eq!(l[0]["completed"], true);
    assert_eq!(l[0]["completed_date"], "2024-03-02T09:00:00+00:00");
    assert_eq!(l[0]["priority"], 1);
    assert_eq!(l[0]["notes"], "");
    // A completion date on an open reminder is not written, as in the .ics.
    assert!(l[1]["completed_date"].is_null(), "{}", l[1]);
    assert_eq!(l[1]["parent"], "uid-pay");
    assert_eq!(l[1]["due"], "2024-03-03T09:00:00+00:00");
    assert_eq!(l[1]["all_day"], false);
    let text = ok(&t.0.join("backup"), &["export", t.0.join("out2").to_str().unwrap(), "reminders"]);
    assert!(text.contains("reminders: 4 reminders in 2 lists (1 completed)\n"), "{text}");
}

#[test]
fn export_reminders_name_clash() {
    let t = Tmp::new("export-reminders-clash");
    let other = sqlite_bytes(&format!(
        "{REM_SCHEMA}
         INSERT INTO ZREMCDBASELIST VALUES (1, 5, 0, 'work');
         INSERT INTO ZREMCDREMINDER (Z_PK, Z_ENT, ZLIST, ZMARKEDFORDELETION, ZTITLE, ZCOMPLETED, ZALLDAY, ZPRIORITY)
            VALUES (1, 40, 1, 0, 'Other store', 0, 0, 0);"
    ));
    let b = with_file(&t, REM_EMPTY_DB, other);
    ok(&b, &["export", t.0.join("out").to_str().unwrap(), "reminders"]);
    assert_eq!(
        list(&t.0.join("out/reminders")),
        ["Groceries.ics", "Groceries.json", "Work.ics", "Work.json", "work-2.ics", "work-2.json"]
    );
}

#[test]
fn export_photos() {
    let t = Tmp::new("export-photos");
    let out = export_both(&t, &["photos"]);
    let dir = out.join("photos");
    assert_eq!(subdirs(&dir), ["2023", "2024"]);
    assert_eq!(list(&dir), ["photos.csv", "photos.json"]);
    let (one, six, video) = (
        "2024/2024-03-01_150000-Beach_day.HEIC",
        "2024/2024-03-01_150000-Beach_day-6.HEIC",
        "2023/2023-12-31_233000-IMG_0002.MOV",
    );
    // A name clash, also one that differs only in case or one with a name already taken by
    // `-<id>`, never lands on another photo's file.
    let (seven, ten, eleven) = (
        "2024/2024-03-01_150000-beach_DAY-7.heic",
        "2024/2024-03-01_150000-Beach_day-11.HEIC",
        "2024/2024-03-01_150000-Beach_day-11-11.HEIC",
    );
    let files: [(&str, &[u8]); 6] = [
        (one, b"heic one"),
        (six, b"heic six"),
        (seven, b"heic seven"),
        (ten, b"heic ten"),
        (eleven, b"heic eleven"),
        (video, b"mov two"),
    ];
    let mut want: Vec<_> = files.iter().map(|(f, _)| f.split_once('/').unwrap()).collect();
    want.sort();
    let got: Vec<_> =
        ["2023", "2024"].iter().flat_map(|y| list(&dir.join(y)).into_iter().map(move |f| (*y, f))).collect();
    assert_eq!(got.iter().map(|(y, f)| (*y, f.as_str())).collect::<Vec<_>>(), want);
    for (f, bytes) in files {
        assert_eq!(fs::read(dir.join(f)).unwrap(), bytes, "{f}");
    }
    // From the backup a stream copy, from the extract a clone: both get the photo's date and mode 0600.
    for o in [&out, &t.0.join("out-ex")] {
        let meta = fs::metadata(o.join("photos").join(one)).unwrap();
        assert_eq!(meta.modified().unwrap(), UNIX_EPOCH + Duration::from_secs(1_709_301_600));
        assert_eq!(meta.st_mode() & 0o777, 0o600);
    }
    let csv = fs::read_to_string(dir.join("photos.csv")).unwrap();
    assert_eq!(
        csv.lines().collect::<Vec<_>>(),
        [
            "date,file,original_name,kind,latitude,longitude,albums,hidden,deleted",
            &format!("2023-12-31 23:30:00,{video},IMG_0002.MOV,video,,,,no,no"),
            &format!("2024-03-01 15:00:00,{one},Beach/day.HEIC,photo,51.5,-0.12,Trip; Zoo,no,no"),
            &format!("2024-03-01 15:00:00,{six},Beach/day.HEIC,photo,,,Trip,no,no"),
            &format!("2024-03-01 15:00:00,{seven},beach/DAY.heic,photo,,,,no,no"),
            &format!("2024-03-01 15:00:00,{ten},Beach_day-11.HEIC,photo,,,,no,no"),
            &format!("2024-03-01 15:00:00,{eleven},Beach/day.HEIC,photo,,,,no,no"),
            "2024-04-01 00:00:00,,,photo,,,,no,no",
            "2024-05-01 00:00:00,,,photo,,,,yes,no",
        ]
    );
    let json: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("photos.json")).unwrap()).unwrap();
    assert_eq!(json["version"], 1);
    let l = json["photos"].as_array().unwrap();
    assert_eq!(l.len(), 8);
    assert_eq!(
        l[1],
        serde_json::json!({"date": "2024-03-01T15:00:00+01:00", "file": one, "original_name": "Beach/day.HEIC",
            "kind": "photo", "latitude": 51.5, "longitude": -0.12, "albums": ["Trip", "Zoo"], "hidden": false, "deleted": false})
    );
    assert_eq!(
        l[0],
        serde_json::json!({"date": "2023-12-31T23:30:00+00:00", "file": video, "original_name": "IMG_0002.MOV",
            "kind": "video", "latitude": null, "longitude": null, "albums": [], "hidden": false, "deleted": false})
    );
    assert!(l[6]["file"].is_null());
    assert_eq!(l[6]["original_name"], "");
    assert_eq!(l[7]["hidden"], true);
    assert!(l[7]["file"].is_null());
    let text = ok(&t.0.join("backup"), &["export", t.0.join("out2").to_str().unwrap(), "photos"]);
    assert!(text.contains("photos: 7 photos, 1 videos (2 missing, 0 failed), 1 deleted skipped\n"), "{text}");
}

#[test]
fn export_photos_deleted() {
    let t = Tmp::new("export-photos-deleted");
    let out = export_both(&t, &["photos", "--deleted"]);
    let dir = out.join("photos");
    // A photo in Recently Deleted goes to its own folder, never into the library's year folders.
    assert_eq!(subdirs(&dir), ["2023", "2024", "deleted"]);
    let del = "deleted/2024/2024-03-01_140140-IMG_0003.HEIC";
    assert_eq!(list(&dir.join("deleted/2024")), ["2024-03-01_140140-IMG_0003.HEIC"]);
    assert_eq!(fs::read(dir.join(del)).unwrap(), b"heic trashed");
    let csv = fs::read_to_string(dir.join("photos.csv")).unwrap();
    assert!(csv.lines().any(|l| l == format!("2024-03-01 14:01:40,{del},IMG_0003.HEIC,photo,,,,no,yes")), "{csv}");
    let json: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("photos.json")).unwrap()).unwrap();
    let d: Vec<_> = json["photos"].as_array().unwrap().iter().filter(|p| p["deleted"] == true).collect();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0]["file"], del);
    let text = ok(&t.0.join("backup"), &["export", t.0.join("out2").to_str().unwrap(), "photos", "--deleted"]);
    assert!(text.contains("photos: 8 photos, 1 videos (2 missing, 0 failed), 1 deleted\n"), "{text}");
    // --deleted only changes photos, so it needs them.
    assert_fails(
        &t.0.join("backup"),
        &["export", t.0.join("out3").to_str().unwrap(), "calls", "--deleted"],
        "--deleted needs photos",
    );
    assert_fails(
        &t.0.join("backup"),
        &["export", t.0.join("out3").to_str().unwrap(), "--all", "--deleted"],
        "--deleted needs photos",
    );
    assert!(!t.0.join("out3").exists());
}

#[test]
fn export_all_leaves_photos_out() {
    let t = Tmp::new("export-all-photos");
    let b = fixture(&t);
    let out = t.0.join("out");
    let text = ok(&b, &["export", out.to_str().unwrap(), "--all"]);
    assert!(!out.join("photos").exists(), "--all must not export photos");
    let line = text.lines().find(|l| l.starts_with("  photos     ")).expect("a photos line in the estimate");
    assert!(line.starts_with("  photos     not in --all (") && line.ends_with("B)"), "{line}");
    assert!(!text.lines().any(|l| l.starts_with("photos: ")), "{text}");
}

#[test]
fn export_health() {
    let t = Tmp::new("export-health");
    let out = export_both(&t, &["health"]);
    let dir = out.join("health");
    let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
    let json = |f: &str| -> serde_json::Value { serde_json::from_str(&read(f)).unwrap() };
    // The unknown type 9999 is counted, not written. Workouts and routes are not sample files.
    assert_eq!(
        list(&dir),
        [
            "body_mass.csv",
            "body_mass.json",
            "daily.csv",
            "daily.json",
            "heart_rate.csv",
            "heart_rate.json",
            "resting_heart_rate.csv",
            "resting_heart_rate.json",
            "sleep.csv",
            "sleep.json",
            "steps.csv",
            "steps.json",
            "workouts.csv",
            "workouts.json"
        ]
    );
    assert_eq!(
        read("steps.csv"),
        "start,end,value,unit,source\n\
         2024-03-01 01:00:00,2024-03-01 01:01:00,100,count,Phone\n\
         2024-03-01 01:00:00,2024-03-01 01:01:00,120,count,\"Watch, \"\"A\"\"\"\n\
         2024-03-01 02:00:00,2024-03-01 02:01:00,30,count,\"Watch, \"\"A\"\"\"\n\
         2024-03-02 01:00:00,2024-03-02 01:01:00,50,count,Phone\n"
    );
    let steps = json("steps.json");
    assert_eq!(steps["version"], 1);
    assert_eq!((steps["type"].as_str(), steps["unit"].as_str()), (Some("steps"), Some("count")));
    assert_eq!(steps["samples"].as_array().unwrap().len(), 4);
    assert_eq!(
        steps["samples"][0],
        serde_json::json!({"start": "2024-03-01T01:00:00+00:00", "end": "2024-03-01T01:01:00+00:00", "value": 100.0, "source": "Phone"})
    );
    // Stored as count/s, written as count/min.
    assert_eq!(
        read("heart_rate.csv"),
        "start,end,value,unit,source\n2024-03-01 01:00:00,2024-03-01 01:00:00,72,count/min,\"Watch, \"\"A\"\"\"\n"
    );
    assert_eq!(json("heart_rate.json")["samples"][0]["value"], 72.0);
    assert_eq!(
        read("body_mass.csv"),
        "start,end,value,unit,source\n2024-03-01 01:00:00,2024-03-01 01:00:00,70.5,kg,Phone\n"
    );
    // A category writes the name of its value.
    assert_eq!(
        read("sleep.csv"),
        "start,end,value,unit,source\n\
         2024-03-01 01:00:00,2024-03-01 01:30:00,deep,,\"Watch, \"\"A\"\"\"\n\
         2024-03-01 01:30:00,2024-03-01 02:00:00,REM,,\"Watch, \"\"A\"\"\"\n"
    );
    let sleep = json("sleep.json");
    assert_eq!((sleep["type"].as_str(), sleep["unit"].as_str()), (Some("sleep"), Some("")));
    assert_eq!(sleep["samples"][1]["value"], "REM");
    // Steps per day come from the source with the highest total, so a phone and a watch do not count twice.
    assert_eq!(
        read("daily.csv"),
        "date,steps,distance_m,active_energy_kcal,flights,exercise_min,resting_heart_rate\n\
         2024-03-01,150,,,,,61\n\
         2024-03-02,50,,,,,\n"
    );
    assert_eq!(
        json("daily.json")["days"],
        serde_json::json!([
            {"date": "2024-03-01", "steps": 150.0, "distance_m": null, "active_energy_kcal": null, "flights": null,
             "exercise_min": null, "resting_heart_rate": 61.0},
            {"date": "2024-03-02", "steps": 50.0, "distance_m": null, "active_energy_kcal": null, "flights": null,
             "exercise_min": null, "resting_heart_rate": null}
        ])
    );
    let gpx = "routes/2024-03-01_100000-running.gpx";
    assert_eq!(
        read("workouts.csv"),
        format!(
            "start,end,duration_s,activity,distance_m,energy_kcal,source,indoor,route\n\
             2024-03-01 10:00:00,2024-03-01 10:30:00,1700,running,5000,250.5,\"Watch, \"\"A\"\"\",no,{gpx}\n\
             2024-03-02 11:00:00,2024-03-02 11:30:00,1800,walking,1200,100,Phone,yes,\n"
        )
    );
    let w = json("workouts.json");
    assert_eq!(
        w["workouts"][0],
        serde_json::json!({"start": "2024-03-01T10:00:00+00:00", "end": "2024-03-01T10:30:00+00:00",
            "duration_s": 1700.0, "activity": "running", "distance_m": 5000.0, "energy_kcal": 250.5,
            "source": "Watch, \"A\"", "indoor": false, "route": gpx})
    );
    assert!(w["workouts"][1]["route"].is_null());
    assert_eq!(list(&dir.join("routes")), ["2024-03-01_100000-running.gpx"]);
    let route = read(gpx);
    assert!(
        route.starts_with(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<gpx version=\"1.1\" creator=\"ibt\" xmlns=\"http://www.topografix.com/GPX/1/1\">\n"
        ),
        "{route}"
    );
    let points: Vec<_> = route.lines().filter(|l| l.contains("<trkpt")).map(str::trim).collect();
    assert_eq!(
        points,
        [
            "<trkpt lat=\"51.5\" lon=\"-0.12\"><ele>10</ele><time>2024-03-01T10:00:00Z</time></trkpt>",
            "<trkpt lat=\"51.51\" lon=\"-0.1\"><ele>12.5</ele><time>2024-03-01T10:01:00Z</time></trkpt>",
            "<trkpt lat=\"51.52\" lon=\"-0.08\"><ele>15</ele><time>2024-03-01T10:02:00Z</time></trkpt>"
        ]
    );
    assert!(route.trim_end().ends_with("</gpx>"), "{route}");
    let text = ok(&t.0.join("backup"), &["export", t.0.join("out2").to_str().unwrap(), "health"]);
    assert!(text.contains("health: 10 samples in 5 types, 2 workouts (1 routes), 1 unknown types skipped\n"), "{text}");
    assert!(!text.contains("Phone") && !text.contains("Watch"), "{text}");
}

/// An older Health database without the workout tables: samples and days, no workouts files.
/// A category value that is not in the table is its number.
#[test]
fn export_health_without_workout_tables() {
    let t = Tmp::new("export-health-old");
    let b = with_file(
        &t,
        HEALTH_DB,
        health_db_with(
            "DROP TABLE workout_activities; DROP TABLE workout_statistics;
             INSERT INTO samples VALUES (12, 63, 730951200, 730953000);
             INSERT INTO category_samples VALUES (12, 9);",
        ),
    );
    let out = t.0.join("out");
    let text = ok(&b, &["export", out.to_str().unwrap(), "health"]);
    assert!(
        text.contains("health: 11 samples in 5 types, 1 unknown types skipped, workouts not in this backup\n"),
        "{text}"
    );
    let dir = out.join("health");
    let files = list(&dir);
    assert!(files.contains(&"daily.csv".to_string()) && files.contains(&"steps.csv".to_string()), "{files:?}");
    assert!(!files.iter().any(|f| f.starts_with("workouts")) && !dir.join("routes").exists(), "{files:?}");
    assert!(fs::read_to_string(dir.join("sleep.csv")).unwrap().contains(",9,,"));
    let sleep: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("sleep.json")).unwrap()).unwrap();
    assert_eq!(sleep["samples"][2]["value"], 9);
}

/// Without the route tables, workouts are written without routes.
#[test]
fn export_health_without_route_tables() {
    let t = Tmp::new("export-health-noroute");
    let b = with_file(&t, HEALTH_DB, health_db_with("DROP TABLE location_series_data;"));
    let out = t.0.join("out");
    let text = ok(&b, &["export", out.to_str().unwrap(), "health"]);
    assert!(text.contains(", 2 workouts (0 routes), "), "{text}");
    let dir = out.join("health");
    let csv = fs::read_to_string(dir.join("workouts.csv")).unwrap();
    assert!(csv.lines().skip(1).all(|l| l.ends_with(',')), "{csv}");
    assert!(!dir.join("routes").exists());
}

#[test]
fn export_all_leaves_health_out() {
    let t = Tmp::new("export-all-health");
    let b = fixture(&t);
    let out = t.0.join("out");
    let text = ok(&b, &["export", out.to_str().unwrap(), "--all"]);
    assert!(!out.join("health").exists(), "--all must not export health");
    let line = text.lines().find(|l| l.starts_with("  health     ")).expect("a health line in the estimate");
    assert!(line.starts_with("  health     not in --all (") && line.ends_with("B)"), "{line}");
    assert!(!text.lines().any(|l| l.starts_with("health: ")), "{text}");
}

#[test]
fn export_passwords() {
    let t = Tmp::new("export-passwords");
    let out = export_both(&t, &["passwords"]);
    let dir = out.join("passwords");
    assert_eq!(list(&dir), ["passwords.csv", "passwords.json"]);
    assert_eq!(
        fs::read_to_string(dir.join("passwords.csv")).unwrap(),
        "Title,URL,Username,Password,Notes,OTPAuth\n\
         auth.example.test,https://auth.example.test,fake-user-7,fake-pass-seven,,\n\
         login.example.test,https://login.example.test,fake-user-1,\"fake-pass,one\",,\n\
         shop.example.invalid,http://shop.example.invalid:8080/signin,fake-user-2,fake-pass-two,,\n"
    );
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("passwords.json")).unwrap()).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"version": 1, "passwords": [
            {"title": "auth.example.test", "url": "https://auth.example.test", "username": "fake-user-7",
             "password": "fake-pass-seven", "notes": "", "app": ""},
            {"title": "login.example.test", "url": "https://login.example.test", "username": "fake-user-1",
             "password": "fake-pass,one", "notes": "", "app": ""},
            {"title": "shop.example.invalid", "url": "http://shop.example.invalid:8080/signin", "username": "fake-user-2",
             "password": "fake-pass-two", "notes": "", "app": ""}
        ]})
    );
    // From the backup and from its extract: a warning, counts only, no secret in any output.
    let (b, ex) = (t.0.join("backup"), t.0.join("ex"));
    for (src, o) in [(&b, "out2"), (&ex, "out3")] {
        let text = ok(src, &["export", t.0.join(o).to_str().unwrap(), "passwords"]);
        assert!(
            text.contains(
                "passwords: writes your saved passwords as plain text. Keep OUT in an encrypted disk image.\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "passwords: 3 passwords (1 this-device-only skipped), 1 app logins skipped (--app-logins exports them), 1 Apple system items skipped, 1 not text skipped, 1 could not be read\n"
            ),
            "{text}"
        );
        for secret in
            ["example.test", "example.invalid", "fake-user", "fake-pass", "fake-genp", "fake-service", "fake-token"]
        {
            assert!(!text.contains(secret), "{secret} in the output: {text}");
        }
    }
    // An extract folder needs the password for passwords. No stdin, no password: it fails.
    let o = t.0.join("out4");
    assert!(!ibt_nopw(&ex, &["export", o.to_str().unwrap(), "passwords"]).status.success());
    assert!(!o.join("passwords").exists());
}

#[test]
fn export_passwords_app_logins() {
    let t = Tmp::new("export-app-logins");
    let out = export_both(&t, &["passwords", "--app-logins"]);
    let csv = fs::read_to_string(out.join("passwords/passwords.csv")).unwrap();
    assert!(
        csv.contains(
            "app.example.test,https://app.example.test,fake-user-6,fake-pass-six,App: ABCDE12345.com.example.app,\n"
        ),
        "{csv}"
    );
    assert_eq!(csv.lines().count(), 5, "{csv}");
    assert!(!csv.contains("sys.example.test"), "{csv}");
    let json = fs::read_to_string(out.join("passwords/passwords.json")).unwrap();
    assert!(json.contains("\"app\": \"ABCDE12345.com.example.app\""), "{json}");
    let b = t.0.join("backup");
    let text = ok(&b, &["export", t.0.join("o2").to_str().unwrap(), "passwords", "--app-logins"]);
    assert!(
        text.contains(
            "passwords: 4 passwords (1 this-device-only skipped), 1 app logins, 1 Apple system items skipped, "
        ),
        "{text}"
    );
    // --app-logins without passwords is an error, before anything is written.
    let o = t.0.join("o3");
    let r = ibt_nopw(&b, &["export", o.to_str().unwrap(), "contacts", "--app-logins"]);
    assert!(!r.status.success());
    assert!(String::from_utf8_lossy(&r.stderr).contains("--app-logins needs passwords"));
    assert!(!o.exists());
}

#[test]
fn export_all_leaves_passwords_out() {
    let t = Tmp::new("export-all-passwords");
    let b = fixture(&t);
    let out = t.0.join("out");
    let text = ok(&b, &["export", out.to_str().unwrap(), "--all"]);
    assert!(!out.join("passwords").exists(), "--all must not export passwords");
    assert!(text.lines().any(|l| l.starts_with("  passwords  not in --all (")), "{text}");
    assert!(!text.contains("passwords: "), "{text}");
}

#[test]
fn export_voicemail() {
    let t = Tmp::new("export-voicemail");
    let out = export_both(&t, &["voicemail"]);
    let csv = fs::read_to_string(out.join("voicemail/voicemail.csv")).unwrap();
    assert_eq!(csv.lines().count(), 3);
    assert_eq!(csv.lines().next().unwrap(), "date,number,name,duration_s,trashed,file");
    let amr: Vec<_> = list(&out.join("voicemail")).into_iter().filter(|p| p.ends_with(".amr")).collect();
    assert_eq!(amr, ["2024-03-01_1400-Alice Smith-1.amr"]);
    assert_eq!(fs::read(out.join("voicemail").join(&amr[0])).unwrap(), VOICEMAIL_BYTES);
    // Sorted by date. Missing audio leaves the file column empty. Trashed is yes, duration rounds down.
    let rows: Vec<&str> = csv.lines().collect();
    assert_eq!(rows[1], "2024-03-01 14:00:00,+15550101234,Alice Smith,31,no,2024-03-01_1400-Alice Smith-1.amr");
    assert_eq!(rows[2], "2024-03-01 14:01:40,+15550101234,Alice Smith,12,yes,");
}

/// The standard backup with its voicemail rows replaced.
fn with_voicemail(t: &Tmp, rows: &str) -> PathBuf {
    let mut c = contents();
    for (n, item) in c.iter_mut() {
        if n == VOICEMAIL_DB {
            *item = Item::File(voicemail_db_with(rows), 3);
        }
    }
    let b = t.0.join("backup");
    make_backup_with(&b, c);
    b
}

#[test]
fn export_voicemail_summary_and_failed_audio() {
    let t = Tmp::new("export-voicemail-fail");
    let b = fixture(&t);
    // Not a whole number of AES blocks: the blob cannot be decrypted.
    let (domain, path) = VOICEMAIL_AUDIO.split_once('/').unwrap();
    let id = hex(&Sha1::digest(format!("{domain}-{path}")));
    fs::write(b.join(&id[..2]).join(&id), [7u8; 17]).unwrap();
    let out = t.0.join("out");
    let r = ibt(&b, &["export", out.to_str().unwrap(), "voicemail"]);
    let (stdout, stderr) = (String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr));
    assert!(r.status.success(), "{stderr}");
    assert!(stdout.contains("voicemail: 2 voicemails (1 missing, 1 failed)"), "{stdout}");
    let line = stderr.lines().find(|l| l.starts_with("voicemail: audio 1: ")).expect("a line for voicemail 1");
    assert!(!line.contains("Alice") && !line.contains("+1555") && !line.contains('/'), "{line}");
    assert_eq!(list(&out.join("voicemail")), ["voicemail.csv", "voicemail.json"], "no half-written file");
    let csv = fs::read_to_string(out.join("voicemail/voicemail.csv")).unwrap();
    assert!(csv.lines().skip(1).all(|l| l.ends_with(',')), "{csv}");
}

#[test]
fn export_voicemail_without_a_date() {
    let t = Tmp::new("export-voicemail-undated");
    // Row 1 has audio. Rows 5 and 6 have an out-of-range and a NULL date and sort last, by ROWID.
    let b = with_voicemail(
        &t,
        "(6, NULL, '+15550100077', 5, 0), (5, 1e15, '+15550100078', 6, 0), (1, 1709301600, '+15550101234', 7, 0)",
    );
    let out = t.0.join("out");
    let text = ok(&b, &["export", out.to_str().unwrap(), "voicemail"]);
    assert!(text.contains("3 voicemails (2 missing, 0 failed, 2 without a date)"), "{text}");
    let csv = fs::read_to_string(out.join("voicemail/voicemail.csv")).unwrap();
    let rows: Vec<&str> = csv.lines().collect();
    assert!(rows[1].starts_with("2024-03-01 14:00:00,"), "{csv}");
    assert_eq!(rows[2], ",+15550100078,,6,no,");
    assert_eq!(rows[3], ",+15550100077,,5,no,");
}

#[test]
fn export_voicemail_undated_audio_name() {
    let t = Tmp::new("export-voicemail-undated-audio");
    let b = with_voicemail(&t, "(1, NULL, '+15550101234', 5, 0)");
    let out = t.0.join("out");
    ok(&b, &["export", out.to_str().unwrap(), "voicemail"]);
    assert_eq!(list(&out.join("voicemail")), ["unknown-date-Alice Smith-1.amr", "voicemail.csv", "voicemail.json"]);
}

#[test]
fn export_voicemail_unknown_sender_names_the_file_by_number() {
    let t = Tmp::new("export-voicemail-sender");
    let b = with_voicemail(&t, "(1, 1709301600, '+15550100077', 5, 0)");
    let out = t.0.join("out");
    ok(&b, &["export", out.to_str().unwrap(), "voicemail"]);
    assert_eq!(list(&out.join("voicemail")), ["2024-03-01_1400-+15550100077-1.amr", "voicemail.csv", "voicemail.json"]);
}

#[test]
fn export_voicemail_empty_table_writes_header() {
    let t = Tmp::new("export-voicemail-empty");
    let b = with_voicemail(&t, "");
    let out = t.0.join("out");
    let text = ok(&b, &["export", out.to_str().unwrap(), "voicemail"]);
    assert!(text.contains("0 voicemails (0 missing, 0 failed)"), "{text}");
    let csv = fs::read_to_string(out.join("voicemail/voicemail.csv")).unwrap();
    assert_eq!(csv, "date,number,name,duration_s,trashed,file\n");
}

#[test]
fn export_needs_data_or_all() {
    let t = Tmp::new("export-needs-data");
    let b = fixture(&t);
    let out = t.0.join("out");
    let o = out.to_str().unwrap();
    // No password: the check runs before the prompt.
    let r = ibt_nopw(&b, &["export", o]);
    let err = String::from_utf8_lossy(&r.stderr);
    assert!(!r.status.success());
    assert!(
        err.contains(
            "name the data to export, or use --all: contacts, messages, calendar, reminders, calls, voicemail, notes, whatsapp, voice-memos, safari, health, passwords, photos"
        ),
        "{err}"
    );
    assert!(!out.exists(), "OUT must not be created");
    assert_fails(&b, &["export", o, "--all", "calls"], "cannot be used with");
    assert!(!out.exists(), "OUT must not be created");
    ok(&b, &["export", o, "--all"]);
    assert_eq!(
        subdirs(&out),
        [
            "calendar",
            "calls",
            "contacts",
            "messages",
            "notes",
            "reminders",
            "safari",
            "voice-memos",
            "voicemail",
            "whatsapp"
        ]
    );
}

#[test]
fn export_nothing_fails_fast() {
    let t = Tmp::new("export-nothing");
    let b = t.0.join("backup");
    make_backup_with(&b, without_app_data());
    let out = t.0.join("out");
    let o = out.to_str().unwrap();
    assert_fails(&b, &["export", o, "contacts"], "nothing to export: this backup has no contacts\n");
    assert!(!out.exists(), "OUT must not be created");
    // --all means every data type, so the message names them all.
    assert_fails(
        &b,
        &["export", o, "--all"],
        "nothing to export: this backup has no contacts, messages, calendar, reminders, calls",
    );
    assert!(!out.exists(), "OUT must not be created");
    // --estimate reports what is missing and does not fail.
    let est = ok(&b, &["export", o, "--all", "--estimate"]);
    assert!(est.contains("\n  contacts   not in this backup\n"), "{est}");
    assert!(est.contains("\n  total      0 B\n"), "{est}");
    assert!(!out.exists(), "--estimate must make nothing in OUT");
}

#[test]
fn export_estimate_writes_nothing_and_matches_extract() {
    let t = Tmp::new("export-estimate");
    let b = t.0.join("backup");
    let mut c = contents();
    // 3 MB of attachments dominates the small fixture sms.db, so the line is known.
    c.push(("MediaDomain/Library/SMS/Attachments/aa/x.jpg".into(), Item::File(vec![0; 2_000_000], 3)));
    // Outside Attachments/ but still read, so it counts.
    c.push(("MediaDomain/Library/SMS/StickerCache/y.png".into(), Item::File(vec![0; 1_000_000], 3)));
    make_backup_with(&b, c);
    let (out, ex) = (t.0.join("out"), t.0.join("ex"));
    let o = out.to_str().unwrap();
    let est = ok(&b, &["export", o, "--all", "--estimate"]);
    assert!(est.starts_with("estimate (from the backup list, can be a little high):\n"), "{est}");
    assert!(est.contains("\n  messages   3 MB\n"), "{est}");
    assert!(est.contains("\n  total      "), "{est}");
    assert!(!out.exists(), "--estimate must make nothing in OUT");
    ok(&b, &["extract", ex.to_str().unwrap()]);
    assert_eq!(ok_nopw(&ex, &["export", o, "--all", "--estimate"]), est, "backup and extract must estimate the same");
    // A normal run prints the same estimate first, then exports.
    let run = ok(&b, &["export", o, "calls"]);
    assert!(run.starts_with("estimate (from the backup list, can be a little high):\n  calls      "), "{run}");
    assert!(out.join("calls").is_dir());
}

#[test]
fn export_never_overwrites() {
    let t = Tmp::new("export-overwrite");
    let b = fixture(&t);
    let out = t.0.join("out");
    let o = out.to_str().unwrap();
    ok(&b, &["export", o, "contacts"]);
    let first = fs::read(out.join("contacts/contacts.vcf")).unwrap();
    let again = ibt(&b, &["export", o, "contacts"]);
    let err = String::from_utf8_lossy(&again.stderr);
    assert!(!again.status.success());
    assert!(err.contains("contacts: FAIL") && err.contains(out.join("contacts").to_str().unwrap()), "{err}");
    assert_eq!(fs::read(out.join("contacts/contacts.vcf")).unwrap(), first);
}

fn index_json(out: &Path) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(out.join("index.json")).unwrap()).unwrap()
}

#[test]
fn export_index() {
    const MARK: &str = "<!-- ibt export index -->\n";
    let t = Tmp::new("export-index");
    let b = fixture(&t);
    let out = t.0.join("out");
    let o = out.to_str().unwrap();
    ok(&b, &["export", o, "calls"]);
    let html = fs::read_to_string(out.join("index.html")).unwrap();
    assert!(html.starts_with(MARK), "{html}");
    assert!(html.contains(r#"href="calls/calls.csv""#), "{html}");
    // A second run where one type fails still rewrites the index, from every type folder in OUT.
    let r = ibt(&b, &["export", o, "calls", "contacts"]);
    assert!(!r.status.success());
    let html = fs::read_to_string(out.join("index.html")).unwrap();
    assert!(html.starts_with(MARK));
    for link in ["calls/calls.csv", "contacts/contacts.vcf"] {
        assert!(html.contains(&format!(r#"href="{link}""#)), "{link}: {html}");
    }
    assert!(html.contains("6 calls") && html.contains("2 contacts"), "{html}");
    assert_eq!(
        index_json(&out),
        serde_json::json!({"version": 1, "exports": [
            {"type": "contacts", "path": "contacts/contacts.vcf", "counts": {"contacts": 2}},
            {"type": "calls", "path": "calls/calls.csv", "counts": {"calls": 6}},
        ]})
    );
    assert_eq!(fs::metadata(out.join("index.html")).unwrap().st_mode() & 0o777, 0o600);

    // An index.html that export did not write stays as it is.
    let mine = t.0.join("mine");
    fs::create_dir_all(&mine).unwrap();
    fs::write(mine.join("index.html"), "my page\n").unwrap();
    let text = ok(&b, &["export", mine.to_str().unwrap(), "calls"]);
    assert!(text.contains("index: not written: OUT has an index file that export did not write"), "{text}");
    assert_eq!(fs::read_to_string(mine.join("index.html")).unwrap(), "my page\n");
    assert!(!mine.join("index.json").exists());
    // Any other index file blocks the index too: a foreign index.json beside our old page,
    // an index.json alone, a dangling link.
    let foreign = |name: &str, html: Option<&str>, json: Option<&str>| {
        let d = t.0.join(name);
        fs::create_dir_all(&d).unwrap();
        if let Some(h) = html {
            fs::write(d.join("index.html"), h).unwrap();
        }
        if let Some(j) = json {
            fs::write(d.join("index.json"), j).unwrap();
        }
        let text = ok(&b, &["export", d.to_str().unwrap(), "calls"]);
        assert!(text.contains("index: not written:"), "{name}: {text}");
        assert_eq!(fs::read_to_string(d.join("index.html")).ok().as_deref(), html, "{name}");
        assert_eq!(fs::read_to_string(d.join("index.json")).ok().as_deref(), json, "{name}");
    };
    foreign("old-page", Some("<!-- ibt export index -->\nold\n"), Some("{\"mine\": 1}\n"));
    foreign("json-only", None, Some("{\"version\": 1}\n"));
    let link = t.0.join("link");
    fs::create_dir_all(&link).unwrap();
    std::os::unix::fs::symlink(t.0.join("nowhere"), link.join("index.html")).unwrap();
    let text = ok(&b, &["export", link.to_str().unwrap(), "calls"]);
    assert!(text.contains("index: not written:"), "{text}");
    assert_eq!(fs::read_link(link.join("index.html")).unwrap(), t.0.join("nowhere"));
    assert!(!t.0.join("nowhere").exists() && !link.join("index.json").exists());
    // --estimate writes no index, even when OUT has a type folder.
    let est = t.0.join("est");
    fs::create_dir_all(est.join("calls")).unwrap();
    ok(&b, &["export", est.to_str().unwrap(), "calls", "--estimate"]);
    assert!(!est.join("index.html").exists() && !est.join("index.json").exists());

    // Every type, with the counts of its summary line. A later run replaces the index.
    let all = t.0.join("all");
    ok(&b, &["export", all.to_str().unwrap(), "--all"]);
    ok(&b, &["export", all.to_str().unwrap(), "health", "photos"]);
    let counts: Vec<_> = index_json(&all)["exports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (e["type"].as_str().unwrap().to_string(), e["path"].as_str().unwrap().to_string(), e["counts"].clone())
        })
        .collect();
    assert_eq!(
        counts,
        [
            ("contacts", "contacts/contacts.vcf", serde_json::json!({"contacts": 2})),
            ("messages", "messages/index.html", serde_json::json!({"conversations": 3, "messages": 9})),
            ("calendar", "calendar/", serde_json::json!({"calendars": 2, "events": 5})),
            ("reminders", "reminders/", serde_json::json!({"lists": 2, "reminders": 4})),
            ("calls", "calls/calls.csv", serde_json::json!({"calls": 6})),
            ("voicemail", "voicemail/voicemail.csv", serde_json::json!({"voicemails": 2})),
            ("notes", "notes/index.html", serde_json::json!({"notes": 2})),
            ("whatsapp", "whatsapp/index.html", serde_json::json!({"conversations": 3, "messages": 15})),
            ("voice-memos", "voice-memos/voice-memos.csv", serde_json::json!({"voice_memos": 3})),
            (
                "safari",
                "safari/bookmarks.html",
                serde_json::json!({"bookmarks": 4, "folders": 3, "reading_list": 2, "history_visits": 3})
            ),
            ("health", "health/daily.csv", serde_json::json!({"samples": 10, "types": 5, "workouts": 2})),
            ("photos", "photos/photos.csv", serde_json::json!({"photos": 7, "videos": 1})),
        ]
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c))
    );
    let html = fs::read_to_string(all.join("index.html")).unwrap();
    for ics in ["calendar/Orphaned.ics", "calendar/Work-1.ics"] {
        assert!(html.contains(&format!(r#"href="{ics}""#)), "{ics}: {html}");
    }

    // In an extract folder, the index links only the type folders, never files/.
    let x = t.0.join("x");
    ok(&b, &["extract", x.to_str().unwrap()]);
    ok_nopw(&x, &["export", x.to_str().unwrap(), "calls"]);
    let html = fs::read_to_string(x.join("index.html")).unwrap();
    assert!(!html.contains("files/") && html.contains(r#"href="calls/calls.csv""#), "{html}");
    assert!(
        index_json(&x)["exports"].as_array().unwrap().iter().all(|e| e["path"].as_str().unwrap().starts_with("calls/"))
    );
}

#[test]
fn export_all_writes_every_type() {
    let t = Tmp::new("export-all");
    let b = fixture(&t);
    let out = t.0.join("out");
    let text = ok(&b, &["export", out.to_str().unwrap(), "--all"]);
    for d in [
        "contacts",
        "messages",
        "calendar",
        "reminders",
        "calls",
        "voicemail",
        "notes",
        "whatsapp",
        "voice-memos",
        "safari",
    ] {
        assert!(text.lines().any(|l| l.starts_with(&format!("{d}: "))), "no line for {d}: {text}");
    }
    // stdout ends with `done`. Then comes stderr: only the table that cannot be read.
    let done = text.lines().position(|l| l.starts_with("done -> ")).expect("a done line");
    assert_eq!(text.lines().skip(done + 1).collect::<Vec<_>>(), ["notes: note 4 attachment 12: table cannot be read"]);
    assert_eq!(
        subdirs(&out),
        [
            "calendar",
            "calls",
            "contacts",
            "messages",
            "notes",
            "reminders",
            "safari",
            "voice-memos",
            "voicemail",
            "whatsapp"
        ]
    );
    // Counts only: no name, number, address, message text or file name from the data reaches the output.
    assert!(text.contains("contacts: 2 contacts"), "{text}");
    assert!(text.contains("messages: 3 conversations, 9 messages, 3 attachments (1 missing, 0 failed)"), "{text}");
    assert!(text.contains("calendar: 2 calendars, 5 events, 1 skipped"), "{text}");
    assert!(text.contains("reminders: 4 reminders in 2 lists (1 completed)"), "{text}");
    assert!(text.contains("calls: 6 calls (1 without a date)"), "{text}");
    assert!(text.contains("voicemail: 2 voicemails (1 missing, 0 failed)"), "{text}");
    assert!(text.contains("voice-memos: 3 voice memos (1 missing, 0 failed)"), "{text}");
    assert!(text.contains("safari: 4 bookmarks in 3 folders, 2 in the Reading List, 3 history visits"), "{text}");
    assert!(text.contains("whatsapp: 3 chats, 15 messages, 2 attachments (1 missing, 0 failed), 1 skipped"), "{text}");
    assert!(
        text.contains(
            "notes: 2 notes, 9 attachments (2 missing, 1 failed), 1 locked (skipped), 0 unreadable (skipped)"
        ),
        "{text}"
    );
    for secret in [
        "Dentist",
        "Clinic",
        "Secret",
        "Holiday",
        "Alice",
        "Bob",
        "555",
        "example.com",
        "Main St",
        "hi <b>",
        "hello",
        "book time",
        "IMG_",
        "Audio",
        "Plan",
        "Work",
        "step",
        "Hiking",
        "Pushy",
        "photo.jpg",
        "Beach",
    ] {
        assert!(!text.contains(secret), "{secret} leaked into the output");
    }
}

#[test]
fn export_failure_keeps_going() {
    let t = Tmp::new("export-fail");
    let b = t.0.join("backup");
    let mut c = contents();
    for (n, item) in &mut c {
        if n == ADDRESS_BOOK {
            *item = Item::File(vec![b'x'; 100], 3);
        }
    }
    make_backup_with(&b, c);
    let out = t.0.join("out");
    let r = ibt(&b, &["export", out.to_str().unwrap(), "contacts"]);
    assert!(!r.status.success());
    assert!(String::from_utf8_lossy(&r.stderr).contains("contacts: FAIL"));
    assert!(!out.join("contacts").exists(), "a half-written folder must be removed");
    assert!(String::from_utf8_lossy(&r.stdout).contains("done -> "));
}

#[test]
fn export_messages() {
    let t = Tmp::new("export-messages");
    let out = export_both(&t, &["messages"]);
    let dir = out.join("messages");
    // Chat 2 (SMS) merges into chat 1: one folder for Alice. Chat 3 has a display name.
    assert_eq!(subdirs(&dir), ["Alice Smith-1", "Book club-3", "Orphaned"]);
    let idx = fs::read_to_string(dir.join("index.html")).unwrap();
    let page = fs::read_to_string(dir.join("Alice Smith-1/index.html")).unwrap();
    assert!(page.contains("Alice Smith"), "name from contacts, not the number");
    assert!(!page.contains("+15550101234"));
    assert!(page.contains("hi &lt;b&gt;") && !page.contains("hi <b>"), "text is escaped");
    assert!(page.contains("in-wal message"), "a row only in sms.db-wal");
    assert!(page.contains("via sms"), "the SMS chat is merged");
    assert_eq!(page.matches("via sms").count(), 1, "a message in both merged chats shows once");
    assert!(page.contains("2024-03-01 14:05"), "local time, TZ=UTC");
    assert!(page.contains("(unsent)"));
    // The tapback shows under its target, not as a bubble. The like taken back does not show.
    assert!(page.contains("❤️ Alice Smith"));
    assert!(!page.contains("👍"));
    assert!(page.find("hello").unwrap() < page.find("❤️ Alice Smith").unwrap());
    assert!(page.find("❤️ Alice Smith").unwrap() < page.find("[missing: IMG_0002.HEIC]").unwrap());
    assert_eq!(page.matches("class=\"message").count(), 6);
    assert!(page.matches("class=\"message from-me").count() == 2, "hello and the unsent one are mine");
    assert!(page.contains(">Me<"));
    assert!(page.find("hi &lt;b&gt;").unwrap() < page.find("in-wal message").unwrap(), "oldest first");
    assert!(page.find("via sms").unwrap() < page.find("in-wal message").unwrap(), "oldest first");
    // Attachments: copied as they are, named <rowid>-<transfer name, else file name>.
    let att = dir.join("Alice Smith-1/attachments");
    assert_eq!(list(&att), ["1-IMG_0001.JPG", "3-Audio Message.caf"]);
    assert_eq!(fs::read(att.join("1-IMG_0001.JPG")).unwrap(), IMAGE_BYTES);
    assert_eq!(fs::read(att.join("3-Audio Message.caf")).unwrap(), AUDIO_BYTES);
    assert!(page.contains("<img src=\"attachments/1-IMG_0001.JPG\""), "{page}");
    assert!(page.contains("<audio controls src=\"attachments/3-Audio Message.caf\""), "{page}");
    assert!(page.contains("[missing: IMG_0002.HEIC]"), "the evicted attachment");
    // The index: newest first, with message count and last date.
    let book = fs::read_to_string(dir.join("Book club-3/index.html")).unwrap();
    assert!(book.contains("book time") && book.contains("Bob, Jr."));
    assert!(idx.contains("href=\"Alice Smith-1/index.html\"") && idx.contains("href=\"Book club-3/index.html\""));
    assert!(idx.find("Book club-3").unwrap() < idx.find("Alice Smith-1").unwrap(), "newest first");
    assert!(idx.contains("2024-03-02 09:00") && idx.contains("2024-03-03 10:00"), "{idx}");
    assert!(idx.contains(">6<") && idx.contains(">1<"), "message counts: {idx}");
    // A message in no chat is not dropped: it has its own folder, last in the index (oldest).
    let orphaned = fs::read_to_string(dir.join("Orphaned/index.html")).unwrap();
    assert!(orphaned.contains("lost one") && orphaned.contains("2024-02-01 14:05"));
    assert!(orphaned.contains("dangling chat"), "a chat id with no chat row goes to Orphaned");
    assert!(idx.contains("href=\"Orphaned/index.html\""));
    assert!(idx.find("Alice Smith-1").unwrap() < idx.find("Orphaned").unwrap(), "newest first");
}

#[test]
fn export_messages_json() {
    let t = Tmp::new("export-messages-json");
    let out = export_both(&t, &["messages"]);
    let dir = out.join("messages");
    let read = |p: &Path| -> serde_json::Value { serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap() };
    let raw = fs::read_to_string(dir.join("index.json")).unwrap();
    let at = |k: &str| raw.find(&format!("\"{k}\":")).unwrap();
    assert!(at("title") < at("path") && at("path") < at("messages") && at("messages") < at("last"), "spec key order");
    let idx = read(&dir.join("index.json"));
    assert_eq!(idx["version"], 1);
    let convs = idx["conversations"].as_array().unwrap();
    assert_eq!(convs.len(), subdirs(&dir).len(), "one entry per conversation folder");
    let titles: Vec<_> = convs.iter().map(|c| c["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["Book club", "Alice Smith", "Orphaned"], "the index.html order");
    let (mut reactions, mut copied, mut missing) = (0, 0, 0);
    for c in convs {
        let path = dir.join(c["path"].as_str().unwrap());
        let conv = read(&path);
        assert_eq!(conv["version"], 1);
        assert_eq!(conv["title"], c["title"]);
        let msgs = conv["messages"].as_array().unwrap();
        assert_eq!(c["messages"], msgs.len());
        let page = fs::read_to_string(path.with_file_name("index.html")).unwrap();
        assert_eq!(msgs.len(), page.matches("class=\"message").count());
        assert_eq!(c["last"], msgs.last().unwrap()["date"]);
        for m in msgs {
            assert_eq!(m["system"], false, "a message is not a system line");
            for r in m["reactions"].as_array().unwrap() {
                assert!(!r["emoji"].as_str().unwrap().is_empty() && !r["sender"].as_str().unwrap().is_empty());
                reactions += 1;
            }
            for a in m["attachments"].as_array().unwrap() {
                match a["missing"].as_bool().unwrap() {
                    false => assert!(path.with_file_name(a["path"].as_str().unwrap()).is_file(), "{a}"),
                    true => assert!(a["path"].is_null(), "a missing attachment has no path: {a}"),
                }
                *if a["missing"] == true { &mut missing } else { &mut copied } += 1;
            }
        }
    }
    assert_eq!((reactions, copied, missing), (1, 2, 1));
    let alice = read(&dir.join("Alice Smith-1/conversation.json"));
    assert_eq!(alice["participants"], serde_json::json!(["Alice Smith"]));
    let msgs = alice["messages"].as_array().unwrap();
    assert!(msgs.iter().any(|m| m["text"] == "hi <b>"), "raw text, not HTML");
    let hello = msgs.iter().find(|m| m["text"] == "hello").unwrap();
    assert_eq!(hello["from_me"], true);
    assert_eq!(hello["sender"], "Me");
    assert_eq!(hello["reactions"], serde_json::json!([{"emoji": "❤️", "sender": "Alice Smith"}]));
    assert!(msgs.iter().any(|m| m["unsent"] == true));
    let audio = msgs.iter().flat_map(|m| m["attachments"].as_array().unwrap()).find(|a| a["kind"] == "audio").unwrap();
    assert_eq!(audio["path"], "attachments/3-Audio Message.caf", "unencoded");
    assert_eq!(audio["name"], "Audio Message.caf");
    assert_eq!(msgs.iter().find(|m| m["text"] == "via sms").unwrap()["date"].as_str().unwrap().len(), 25);
    assert!(read(&dir.join("Orphaned/conversation.json"))["messages"].as_array().unwrap().len() >= 2);
}

#[test]
fn export_messages_attachment_failure_is_counted() {
    let t = Tmp::new("export-messages-fail");
    let b = fixture(&t);
    // Garbage that is not a whole number of AES blocks: the blob cannot be decrypted.
    let (domain, path) = SMS_AUDIO.split_once('/').unwrap();
    let id = hex(&Sha1::digest(format!("{domain}-{path}")));
    fs::write(b.join(&id[..2]).join(&id), [7u8; 17]).unwrap();
    let out = t.0.join("out");
    let r = ibt(&b, &["export", out.to_str().unwrap(), "messages"]);
    let (stdout, stderr) = (String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr));
    assert!(r.status.success(), "one attachment must not fail the run: {stderr}");
    assert!(stdout.contains("3 attachments (1 missing, 1 failed)"), "{stdout}");
    let line = stderr.lines().find(|l| l.starts_with("messages: attachment 3: ")).expect("a line for attachment 3");
    assert!(!line.contains("Audio") && !line.contains(".caf") && !line.contains('/'), "{line}");
    let conv = out.join("messages/Alice Smith-1");
    assert!(fs::read_to_string(conv.join("index.html")).unwrap().contains("[missing: Audio Message.caf]"));
    assert_eq!(list(&conv.join("attachments")), ["1-IMG_0001.JPG"], "no half-written file");
}

#[test]
fn export_messages_summary_and_missing_blob() {
    let t = Tmp::new("export-messages-blob");
    let b = fixture(&t);
    // A blob file lost from the backup folder is a missing attachment, not a failed export.
    let (domain, path) = SMS_IMAGE.split_once('/').unwrap();
    let id = hex(&Sha1::digest(format!("{domain}-{path}")));
    fs::remove_file(b.join(&id[..2]).join(&id)).unwrap();
    let out = t.0.join("out");
    let text = ok(&b, &["export", out.to_str().unwrap(), "messages"]);
    assert!(text.contains("messages: 3 conversations, 9 messages, 3 attachments (2 missing, 0 failed)"), "{text}");
    let page = fs::read_to_string(out.join("messages/Alice Smith-1/index.html")).unwrap();
    assert!(page.contains("[missing: IMG_0001.JPG]"));
}

#[test]
fn export_missing_kind_is_not_an_error() {
    let t = Tmp::new("export-missing-kind");
    let b = t.0.join("backup");
    make_backup_with(&b, without_contacts());
    let out = t.0.join("out");
    // `sms` is an alias of `messages`.
    let text = ok(&b, &["export", out.to_str().unwrap(), "contacts", "sms"]);
    assert!(text.contains("contacts: not in this backup"), "{text}");
    assert!(out.join("messages/index.html").exists());
    // No address book: the title is the handle.
    assert!(out.join("messages/+15550101234-1/index.html").exists(), "{:?}", subdirs(&out.join("messages")));
}

#[test]
fn export_whatsapp() {
    let t = Tmp::new("export-whatsapp");
    let out = export_both(&t, &["whatsapp"]);
    let dir = out.join("whatsapp");
    // Chat 3 has no messages and chat 4 is removed: no folders.
    // Chat 5 is a status feed: no folder, even with a message.
    assert_eq!(subdirs(&dir), ["Alice Smith-1", "Duo-6", "Hiking-2"]);
    let read = |p: &Path| -> serde_json::Value { serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap() };
    let idx = read(&dir.join("index.json"));
    let titles: Vec<_> = idx["conversations"].as_array().unwrap().iter().map(|c| c["title"].clone()).collect();
    assert_eq!(titles, ["Hiking", "Alice Smith", "Duo"], "newest first");

    let alice = read(&dir.join("Alice Smith-1/conversation.json"));
    assert_eq!(alice["participants"], serde_json::json!(["Alice Smith"]));
    let msgs = alice["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 7, "message 9 has no text and no media: skipped");
    let hi = &msgs[0];
    assert_eq!(
        (hi["text"].as_str(), hi["sender"].as_str(), hi["from_me"].as_bool()),
        (Some("hi <b>"), Some("Alice Smith"), Some(false))
    );
    assert_eq!(hi["date"], "2024-03-01T14:05:00+00:00");
    assert_eq!(msgs[1]["sender"], "Me");
    assert_eq!(msgs[1]["attachments"], serde_json::json!([]), "a link preview row with no file is no attachment");
    assert_eq!(
        msgs[2]["attachments"],
        serde_json::json!([{"path": "attachments/1-photo.jpg", "name": "photo.jpg", "kind": "image", "missing": false}])
    );
    assert_eq!(fs::read(dir.join("Alice Smith-1/attachments/1-photo.jpg")).unwrap(), IMAGE_BYTES);
    assert_eq!(msgs[2]["text"], "At the tower", "ZTITLE is the caption; coordinates and card name do not show");
    assert_eq!(
        msgs[3]["attachments"],
        serde_json::json!([{"path": null, "name": "attachment", "kind": "image", "missing": true}]),
        "no path: the kind comes from the message type"
    );
    assert_eq!(msgs[4]["text"], "Location: Ferry Building (37.500000, -122.419416)");
    assert_eq!(msgs[5]["text"], "Contact: Dan D");
    assert_eq!(msgs[6]["unsent"], true);
    assert!(msgs.iter().all(|m| m["system"] == false));

    let group = read(&dir.join("Hiking-2/conversation.json"));
    assert_eq!(group["participants"], serde_json::json!(["Alice Smith", "Carol C", "Pushy"]));
    let senders: Vec<_> = group["messages"].as_array().unwrap().iter().map(|m| m["sender"].clone()).collect();
    assert_eq!(senders, ["Alice Smith", "Pushy", "", "Carol C", "Me"]);
    let event = &group["messages"][2];
    assert_eq!((event["system"].as_bool(), event["text"].as_str()), (Some(true), Some("group event")));

    let duo = read(&dir.join("Duo-6/conversation.json"));
    assert_eq!(duo["participants"], serde_json::json!(["Dave"]));
    let senders: Vec<_> = duo["messages"].as_array().unwrap().iter().map(|m| m["sender"].clone()).collect();
    assert_eq!(senders, ["Dave", "Eve", "Unknown"], "first name, message push name, then Unknown");
    // A group with one member row still names each incoming sender.
    let page = fs::read_to_string(dir.join("Duo-6/index.html")).unwrap();
    assert!(page.contains(">Dave</span>") && page.contains(">Eve</span>"), "{page}");
    let page = fs::read_to_string(dir.join("Hiking-2/index.html")).unwrap();
    assert!(page.contains(">Carol C</span>") && !page.contains(">Me</span>"));

    let page = fs::read_to_string(dir.join("Alice Smith-1/index.html")).unwrap();
    assert!(!page.contains("class=\"sender"), "a 1:1 chat names no sender");
    assert!(page.contains("hi &lt;b&gt;") && !page.contains("hi <b>"), "text is escaped");
    assert!(page.contains("#d9fdd3") && page.contains("[missing: attachment]"));
    assert!(page.contains("src=\"attachments/1-photo.jpg\""));
    let idx = fs::read_to_string(dir.join("index.html")).unwrap();
    assert!(idx.contains("href=\"Hiking-2/index.html\"") && idx.contains("#008069"));

    // export_both made this backup.
    let text = ok(&t.0.join("backup"), &["export", t.0.join("out2").to_str().unwrap(), "whatsapp"]);
    assert!(
        text.contains("whatsapp: 3 chats, 15 messages, 2 attachments (1 missing, 0 failed), 1 skipped\n"),
        "{text}"
    );
}

#[test]
fn export_notes() {
    let t = Tmp::new("export-notes");
    let out = export_both(&t, &["notes"]);
    let s = ok(&t.0.join("backup"), &["export", t.0.join("again").to_str().unwrap(), "notes"]);
    // The table that cannot be read counts as a failed attachment, with its note's row number on stderr.
    assert!(s.contains("notes: 2 notes, 9 attachments (2 missing, 1 failed), 1 locked (skipped)"), "{s}");
    assert!(s.lines().any(|l| l == "notes: note 4 attachment 12: table cannot be read"), "{s}");
    let notes = out.join("notes");
    assert_eq!(subdirs(&notes), ["Work"]);
    assert_eq!(subdirs(&notes.join("Work")), ["Plan-2", "Rich-4"]);
    let plan = notes.join("Work/Plan-2/index.html");
    assert_eq!(list(&notes.join("Work/Plan-2")), ["index.html", "note.json"]);
    let page = fs::read_to_string(&plan).unwrap();
    assert!(page.contains("<p>Plan</p><p>step 1</p>"), "{page}");
    assert!(page.contains("<title>Plan</title>") && page.contains("href=\"../../index.html\""), "{page}");
    // The page's modified time is the note's.
    assert_eq!(fs::metadata(&plan).unwrap().modified().unwrap(), UNIX_EPOCH + Duration::from_secs(NOTE_MTIME));
    // The index lists the folder, then its notes, newest modified first.
    let idx = fs::read_to_string(notes.join("index.html")).unwrap();
    let pos = |s: &str| idx.find(s).unwrap_or_else(|| panic!("{s} not in {idx}"));
    assert!(pos(">Work<") < pos("href=\"Work/Plan-2/index.html\""));
    assert!(pos("href=\"Work/Plan-2/index.html\"") < pos("href=\"Work/Rich-4/index.html\""));
    assert!(!idx.contains("Hidden"), "a locked note is not listed");
}

#[test]
fn export_notes_html() {
    let t = Tmp::new("export-notes-html");
    let out = export_both(&t, &["notes"]);
    let dir = out.join("notes/Work/Rich-4");
    let page = fs::read_to_string(dir.join("index.html")).unwrap();
    for want in [
        "<h1>Rich</h1>",
        // Auto-escape writes `/` as `&#x2f;`; a browser reads it back.
        "<p><b>Bold</b> <a href=\"https:&#x2f;&#x2f;example.com&#x2f;a?b=1&amp;c=2\">https</a></p>",
        "<ul class=\"checklist\"><li>☑ Item</li></ul>",
        "<img src=\"attachments/1-photo.jpg\" alt=\"photo.jpg\">",
        "<img src=\"attachments/2-FallbackImage.png\" alt=\"drawing\">",
        "<a href=\"https:&#x2f;&#x2f;example.org&#x2f;\">https:&#x2f;&#x2f;example.org&#x2f;</a>",
        "#trip",
        // Auto-escape and a line break in a cell.
        "<table><tr><td>Day</td><td>&lt;Plan&gt;</td></tr><tr><td>Mon</td><td>gym<br>run</td></tr></table>",
        "[missing: public.png]",
        "[missing: com.adobe.pdf]",
        "<a href=\"attachments/8-FallbackPDF.pdf\">FallbackPDF.pdf</a>",
        "<audio controls src=\"attachments/9-memo.m4a\"></audio>",
        "<video controls src=\"attachments/10-clip.mov\"></video>",
        "<a href=\"attachments/11-list.docx\">list.docx</a>",
    ] {
        assert!(page.contains(want), "{want} not in {page}");
    }
    // Only the garbage table is a placeholder, after the file before it.
    assert_eq!(page.matches("[table]").count(), 1, "{page}");
    assert!(page.find("list.docx</a>").unwrap() < page.find("[table]").unwrap(), "{page}");
    assert_eq!(
        list(&dir.join("attachments")),
        ["1-photo.jpg", "10-clip.mov", "11-list.docx", "2-FallbackImage.png", "8-FallbackPDF.pdf", "9-memo.m4a"]
    );
    assert_eq!(fs::read(dir.join("attachments/1-photo.jpg")).unwrap(), NOTE_IMAGE);
    assert_eq!(fs::read(dir.join("attachments/2-FallbackImage.png")).unwrap(), NOTE_DRAWING);
}

#[test]
fn export_notes_drawing_not_in_backup() {
    let t = Tmp::new("export-notes-no-drawing");
    let b = t.0.join("backup");
    make_backup_with(&b, contents().into_iter().filter(|(p, _)| !p.ends_with("FallbackImage.png")).collect());
    let out = t.0.join("out");
    ok(&b, &["export", out.to_str().unwrap(), "notes"]);
    let page = fs::read_to_string(out.join("notes/Work/Rich-4/index.html")).unwrap();
    assert!(page.contains("[drawing not in backup]"), "{page}");
    assert!(!page.contains("[missing: com.apple.drawing.2]"), "{page}");
}

#[test]
fn export_notes_json() {
    let t = Tmp::new("export-notes-json");
    let out = export_both(&t, &["notes"]);
    let notes = out.join("notes");
    let read = |p: &Path| -> serde_json::Value { serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap() };
    let idx = read(&notes.join("index.json"));
    assert_eq!(idx["version"], 1);
    let folders = idx["folders"].as_array().unwrap();
    assert_eq!(folders.iter().map(|f| f["name"].as_str().unwrap()).collect::<Vec<_>>(), subdirs(&notes));
    let listed: Vec<_> = folders[0]["notes"].as_array().unwrap().iter().collect();
    assert_eq!(listed.iter().map(|n| n["title"].as_str().unwrap()).collect::<Vec<_>>(), ["Plan", "Rich"]);
    assert_eq!(listed.len(), subdirs(&notes.join("Work")).len(), "one entry per note folder");
    for n in &listed {
        let note = read(&notes.join(n["path"].as_str().unwrap()));
        assert_eq!((&note["version"], &note["title"], &note["folder"]), (&1.into(), &n["title"], &"Work".into()));
        assert_eq!(note["modified"], n["modified"]);
        assert_eq!(n["modified"].as_str().unwrap().len(), 25, "{n}");
    }
    assert_eq!(listed[1]["path"], "Work/Rich-4/note.json");
    let dir = notes.join("Work/Rich-4");
    let rich = read(&dir.join("note.json"));
    assert_eq!(rich["text"], "Rich\nBold https\nItem\n\n", "decoded text without U+FFFC");
    let html = rich["html"].as_str().unwrap();
    assert!(html.starts_with("<h1>Rich</h1>"), "{html}");
    assert!(fs::read_to_string(dir.join("index.html")).unwrap().contains(html), "the page's body");
    let a =
        |path: Option<&str>, ty: &str, missing: bool| serde_json::json!({"path": path, "type": ty, "missing": missing});
    let want = [
        a(Some("attachments/1-photo.jpg"), "public.jpeg", false),
        a(Some("attachments/2-FallbackImage.png"), "com.apple.drawing.2", false),
        a(None, "public.url", false),
        a(None, "com.apple.notes.inlinetextattachment.hashtag", false),
        a(None, "com.apple.notes.table", false),
        a(None, "public.png", true),
        a(None, "com.adobe.pdf", true),
        a(Some("attachments/8-FallbackPDF.pdf"), "com.apple.paper.doc.scan", false),
        a(Some("attachments/9-memo.m4a"), "com.apple.m4a-audio", false),
        a(Some("attachments/10-clip.mov"), "com.apple.quicktime-movie", false),
        a(Some("attachments/11-list.docx"), "org.openxmlformats.wordprocessingml.document", false),
        // The table that cannot be read is lost content.
        a(None, "com.apple.notes.table", true),
    ];
    assert_eq!(rich["attachments"], serde_json::json!(want));
    for p in want.iter().filter_map(|a| a["path"].as_str()) {
        assert!(dir.join(p).is_file(), "{p}");
    }
    // A drawing that is not in the backup.
    let b = t.0.join("no-drawing");
    make_backup_with(&b, contents().into_iter().filter(|(p, _)| !p.ends_with("FallbackImage.png")).collect());
    let out = t.0.join("no-drawing-out");
    ok(&b, &["export", out.to_str().unwrap(), "notes"]);
    let rich = read(&out.join("notes/Work/Rich-4/note.json"));
    assert_eq!(rich["attachments"][1], a(None, "com.apple.drawing.2", true));
}

#[test]
fn export_notes_attachment_failure_is_counted() {
    let t = Tmp::new("export-notes-fail");
    let b = fixture(&t);
    // Garbage that is not a whole number of AES blocks: the blob cannot be decrypted.
    let (domain, path) = NOTES_MEDIA.split_once('/').unwrap();
    let id = hex(&Sha1::digest(format!("{domain}-{path}")));
    fs::write(b.join(&id[..2]).join(&id), [7u8; 17]).unwrap();
    let out = t.0.join("out");
    let r = ibt(&b, &["export", out.to_str().unwrap(), "notes"]);
    let (so, se) = (String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr));
    assert!(r.status.success(), "one attachment must not fail the run: {se}");
    assert!(so.contains("9 attachments (2 missing, 2 failed)"), "{so}");
    let line = se.lines().find(|l| l.starts_with("notes: note 4 attachment 1: ")).expect("a line for the attachment");
    assert!(!line.contains("photo") && !line.contains('/'), "{line}");
    let dir = out.join("notes/Work/Rich-4");
    assert!(fs::read_to_string(dir.join("index.html")).unwrap().contains("[missing: public.jpeg]"));
    assert!(!dir.join("attachments/1-photo.jpg").exists(), "no half-written file");
}

/// The standard backup with its NoteStore replaced.
fn with_notes(t: &Tmp, db: Vec<u8>) -> PathBuf {
    let mut c = contents();
    for (n, item) in c.iter_mut() {
        if n == NOTES_DB {
            *item = Item::File(db.clone(), 3);
        }
    }
    let b = t.0.join("backup");
    make_backup_with(&b, c);
    b
}

#[test]
fn export_notes_counts_unreadable_and_prints_no_titles() {
    let t = Tmp::new("export-notes-unreadable");
    let m = cocoa_secs(NOTE_MTIME as i64);
    let db = notes_db_with(
        "ZTITLE1",
        "ZMODIFICATIONDATE1",
        &[
            "(1, NULL, NULL, NULL, 'Work', NULL, NULL, 0)",
            &format!("(2, 'Plan', {m}, {m}, NULL, 1, 1, 0)"),
            &format!("(3, 'Broken', {m}, {m}, NULL, 1, 2, 0)"),
            &format!("(4, 'NoData', {m}, {m}, NULL, 1, 3, 0)"),
        ],
        &[(1, note_blob("Plan\nstep 1")), (2, b"not gzip".to_vec())],
    );
    let b = with_notes(&t, db);
    let r = ibt(&b, &["export", t.0.join("out").to_str().unwrap(), "notes"]);
    let (so, se) = (String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr));
    assert!(r.status.success(), "{se}");
    // A note with no data row at all is unreadable too.
    assert!(
        so.contains("notes: 1 notes, 0 attachments (0 missing, 0 failed), 0 locked (skipped), 2 unreadable (skipped)"),
        "{so}"
    );
    assert_eq!(subdirs(&t.0.join("out/notes/Work")), ["Plan-2"]);
    for secret in ["Plan", "Broken", "NoData", "Work", "step"] {
        assert!(!so.contains(secret) && !se.contains(secret), "{secret} leaked");
    }
}

#[test]
fn export_notes_same_title_untitled_and_odd_folders() {
    let t = Tmp::new("export-notes-names");
    let m = cocoa_secs(NOTE_MTIME as i64);
    let note =
        |pk: i64, title: &str, folder: &str, data: i64| format!("({pk}, {title}, {m}, {m}, NULL, {folder}, {data}, 0)");
    let db = notes_db_with(
        "ZTITLE1",
        "ZMODIFICATIONDATE1",
        &[
            "(1, NULL, NULL, NULL, 'Work', NULL, NULL, 0)",
            "(8, NULL, NULL, NULL, 'a/b', NULL, NULL, 0)",
            &note(2, "'Plan'", "1", 1),
            &note(3, "'Plan'", "1", 2),
            &note(4, "NULL", "99", 3),
            &note(5, "'Loose'", "NULL", 4),
            &note(6, "'x/y'", "8", 5),
        ],
        &[
            (1, note_blob("Plan\none")),
            (2, note_blob("Plan\ntwo")),
            (3, note_blob("untitled")),
            (4, note_blob("Loose")),
            (5, note_blob("x/y")),
        ],
    );
    let b = with_notes(&t, db);
    let out = t.0.join("out");
    let s = ok(&b, &["export", out.to_str().unwrap(), "notes"]);
    assert!(s.contains("5 notes, 0 attachments (0 missing, 0 failed), 0 locked"), "{s}");
    assert_eq!(subdirs(&out.join("notes")), ["Notes", "Work", "a_b"]);
    // Same title, same folder: the row number keeps both.
    let work = out.join("notes/Work");
    assert_eq!(subdirs(&work), ["Plan-2", "Plan-3"]);
    assert!(fs::read_to_string(work.join("Plan-2/index.html")).unwrap().contains("<p>one</p>"));
    assert!(fs::read_to_string(work.join("Plan-3/index.html")).unwrap().contains("<p>two</p>"));
    // No title, a folder id that points nowhere, and no folder at all.
    assert_eq!(subdirs(&out.join("notes/Notes")), ["Loose-5", "_-4"]);
    assert_eq!(subdirs(&out.join("notes/a_b")), ["x_y-6"]);
    // The index sorts folders by name; a folder name is escaped, its link encoded.
    let idx = fs::read_to_string(out.join("notes/index.html")).unwrap();
    let pos = |s: &str| idx.find(s).unwrap_or_else(|| panic!("{s} not in {idx}"));
    assert!(pos(">Notes<") < pos(">Work<") && pos(">Work<") < pos(">a&#x2f;b<"), "{idx}");
    assert!(idx.contains("href=\"a_b/x_y-6/index.html\""), "{idx}");
}

#[test]
fn export_notes_modified_date_fallbacks() {
    let t = Tmp::new("export-notes-dates");
    let m = cocoa_secs(NOTE_MTIME as i64);
    let note =
        |pk: i64, created: &str, modified: &str| format!("({pk}, 'n', {created}, {modified}, NULL, NULL, {pk}, 0)");
    let db = notes_db_with(
        "ZTITLE1",
        "ZMODIFICATIONDATE1",
        &[&note(1, "NULL", "1e18"), &note(2, &m.to_string(), "NULL"), &note(3, "NULL", "NULL")],
        &[(1, note_blob("a")), (2, note_blob("b")), (3, note_blob("c"))],
    );
    let b = with_notes(&t, db);
    let out = t.0.join("out");
    ok(&b, &["export", out.to_str().unwrap(), "notes"]);
    let mtime = |n: &str| fs::metadata(out.join("notes/Notes").join(n).join("index.html")).unwrap().modified().unwrap();
    // Not a date: the file keeps the time it was written, no date is made up.
    let recent = |t: std::time::SystemTime| t.elapsed().is_ok_and(|e| e < Duration::from_secs(3600));
    assert!(recent(mtime("n-1")));
    assert!(recent(mtime("n-3")));
    // No modified date: the created date stands in.
    assert_eq!(mtime("n-2"), UNIX_EPOCH + Duration::from_secs(NOTE_MTIME));
}

#[test]
fn export_notes_older_column_names() {
    let t = Tmp::new("export-notes-old");
    let m = cocoa_secs(NOTE_MTIME as i64);
    let db = notes_db_with(
        "ZTITLE",
        "ZMODIFICATIONDATE",
        &[&format!("(1, 'Old', NULL, {m}, NULL, NULL, 1, 0)")],
        &[(1, note_blob("Old\ntext"))],
    );
    let b = with_notes(&t, db);
    let out = t.0.join("out");
    ok(&b, &["export", out.to_str().unwrap(), "notes"]);
    assert_eq!(subdirs(&out.join("notes/Notes")), ["Old-1"]);
    let f = out.join("notes/Notes/Old-1/index.html");
    assert_eq!(fs::metadata(&f).unwrap().modified().unwrap(), UNIX_EPOCH + Duration::from_secs(NOTE_MTIME));
}

#[test]
fn export_notes_table_in_older_data_column() {
    let t = Tmp::new("export-notes-old-table");
    let m = cocoa_secs(NOTE_MTIME as i64);
    let note = gzip(&pb(2, &pb(3, &[pb(2, "\u{FFFC}".as_bytes()), note_run(1, &[note_attach("T", "")])].concat())));
    let db = notes_db_full(
        "ZTITLE1",
        "ZMODIFICATIONDATE1",
        &[&format!("(1, 'Old', NULL, {m}, NULL, NULL, 1, 0)")],
        &[(1, note)],
        &format!(
            "ALTER TABLE ZICCLOUDSYNCINGOBJECT RENAME COLUMN ZMERGEABLEDATA1 TO ZMERGEABLEDATA;
             INSERT INTO ZICCLOUDSYNCINGOBJECT (Z_PK, ZIDENTIFIER, ZTYPEUTI, ZMERGEABLEDATA)
                VALUES (2, 'T', 'com.apple.notes.table', X'{}');",
            hex(&table_blob(&[&["a"]]))
        ),
    );
    let b = with_notes(&t, db);
    let out = t.0.join("out");
    let s = ok(&b, &["export", out.to_str().unwrap(), "notes"]);
    assert!(s.contains("0 attachments (0 missing, 0 failed)"), "{s}");
    let page = fs::read_to_string(out.join("notes/Notes/Old-1/index.html")).unwrap();
    assert!(page.contains("<p><table><tr><td>a</td></tr></table></p>"), "{page}");
}

#[test]
fn export_notes_without_folder_columns_goes_to_notes() {
    let t = Tmp::new("export-notes-nofolder");
    let db = sqlite_bytes(&format!(
        "CREATE TABLE ZICCLOUDSYNCINGOBJECT (Z_PK INTEGER PRIMARY KEY, ZTITLE1 TEXT, ZNOTEDATA INTEGER);
         CREATE TABLE ZICNOTEDATA (Z_PK INTEGER PRIMARY KEY, ZDATA BLOB);
         INSERT INTO ZICCLOUDSYNCINGOBJECT VALUES (1, 'Plan', 1);
         INSERT INTO ZICNOTEDATA VALUES (1, X'{}');",
        hex(&note_blob("Plan\nstep 1"))
    ));
    let b = with_notes(&t, db);
    let out = t.0.join("out");
    ok(&b, &["export", out.to_str().unwrap(), "notes"]);
    assert_eq!(subdirs(&out.join("notes/Notes")), ["Plan-1"]);
}

#[test]
fn export_notes_without_note_data_column_fails_clearly() {
    let t = Tmp::new("export-notes-noschema");
    let db = sqlite_bytes(
        "CREATE TABLE ZICCLOUDSYNCINGOBJECT (Z_PK INTEGER PRIMARY KEY, ZTITLE1 TEXT);
         CREATE TABLE ZICNOTEDATA (Z_PK INTEGER PRIMARY KEY, ZDATA BLOB);",
    );
    let b = with_notes(&t, db);
    let r = ibt(&b, &["export", t.0.join("out").to_str().unwrap(), "notes"]);
    assert!(!r.status.success());
    let err = String::from_utf8_lossy(&r.stderr);
    assert!(err.contains("notes: FAIL unknown NoteStore schema: no ZNOTEDATA column"), "{err}");
}

/// Needs IBT_REAL_BACKUP, a password and IBT_TMPDIR (the output is plaintext). Prints no content.
#[test]
fn export_all_on_real_backup() {
    let (Some(real), Some(base)) = (std::env::var_os("IBT_REAL_BACKUP"), std::env::var_os("IBT_TMPDIR")) else {
        eprintln!("skipped: set IBT_REAL_BACKUP and IBT_TMPDIR to export a real backup");
        return;
    };
    let out = PathBuf::from(base).join(format!("ibt-e2e-{}-export", std::process::id()));
    let r = Command::new(env!("CARGO_BIN_EXE_ibt"))
        .arg("-b")
        .arg(&real)
        .args(["export", out.to_str().unwrap(), "--all"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&r.stdout).into_owned();
    let _ = fs::remove_dir_all(&out);
    assert!(r.status.success(), "export of the real backup failed: {}", String::from_utf8_lossy(&r.stderr));
    for d in ["contacts", "messages"] {
        assert!(stdout.lines().any(|l| l.starts_with(&format!("{d}: "))), "no line for {d}");
    }
}

#[test]
fn export_safari_without_history() {
    let t = Tmp::new("export-safari-nohist");
    let b = fixture(&t);
    let ex = t.0.join("ex");
    ok(&b, &["extract", ex.to_str().unwrap()]);
    let gone = ex.join("files/HomeDomain/Library/Safari/History.db");
    assert!(gone.is_file(), "{gone:?}");
    fs::remove_file(&gone).unwrap();
    let tsv = ex.join("index.tsv");
    let kept: String = fs::read_to_string(&tsv)
        .unwrap()
        .lines()
        .filter(|l| !l.contains("History.db"))
        .map(|l| format!("{l}\n"))
        .collect();
    fs::write(&tsv, kept).unwrap();
    let out = t.0.join("out");
    let text = ok_nopw(&ex, &["export", out.to_str().unwrap(), "safari"]);
    assert_eq!(list(&out.join("safari")), ["bookmarks.html", "bookmarks.json"]);
    assert!(text.contains("safari: 4 bookmarks in 3 folders, 2 in the Reading List\n"), "{text}");
}

/// Terminals show their "secure input" lock when the echo is off and line mode is on.
#[test]
fn password_prompt_looks_like_one_to_the_terminal() {
    use std::os::{fd::FromRawFd, unix::process::CommandExt};
    let dir = std::env::temp_dir().join(format!("ibt-prompt-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("Manifest.plist"), "").unwrap();
    let (mut main, mut sub) = (0, 0);
    let null = std::ptr::null_mut();
    // SAFETY: openpty fills both descriptors; each gets one owner below.
    let (mut term, tty) = unsafe {
        assert_eq!(libc::openpty(&mut main, &mut sub, null, null.cast(), null.cast()), 0);
        (fs::File::from_raw_fd(main), fs::File::from_raw_fd(sub))
    };
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ibt"));
    cmd.arg("-b").arg(&dir).arg("verify").env_remove("IBT_PASSWORD").env_remove("IBT_PASSWORD_FILE");
    cmd.stdin(tty.try_clone().unwrap()).stdout(tty.try_clone().unwrap()).stderr(tty.try_clone().unwrap());
    // SAFETY: only async-signal-safe calls. They make the pty the /dev/tty of the child.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        })
    };
    let mut child = cmd.spawn().unwrap();
    let (mut out, mut buf) = (String::new(), [0; 256]);
    while !out.contains("password: ") {
        let n = std::io::Read::read(&mut term, &mut buf).unwrap();
        out.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    // The prompt can come just before the mode changes.
    std::thread::sleep(std::time::Duration::from_millis(300));
    // SAFETY: tcgetattr fills the zeroed struct.
    let flags = unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(main, &mut t), 0);
        t.c_lflag
    };
    child.kill().unwrap();
    child.wait().unwrap();
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(flags & libc::ECHO, 0, "the password must not show");
    assert_ne!(flags & libc::ICANON, 0, "line mode must stay on");
}
