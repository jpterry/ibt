//! Website passwords (`inet` keychain items) as a CSV file in the Apple Passwords import format,
//! which 1Password and Bitwarden also read, and one JSON file. Opt-in: every saved password in plain text.

use std::collections::HashMap;

use aes_gcm::{
    AesGcm, KeyInit,
    aead::{Aead, consts::U0},
    aes::Aes256,
};
use aes_kw::KwAes256;
use anyhow::{Context, Result};
use plist::Value;
use serde::Serialize;

use super::{Cx, Exporter, csv_row, write, write_json};
use crate::keybag::ClassKeys;

/// Access groups of the passwords a person saved in Safari or the Passwords app. Older iOS
/// uses `com.apple.cfnetwork`.
const SAVED: [&str; 2] = ["com.apple.password-manager", "com.apple.cfnetwork"];

const KEYCHAIN: &str = "KeychainDomain/keychain-backup.plist";

#[derive(Serialize)]
struct Password {
    title: String,
    url: String,
    username: String,
    password: String,
    notes: String,
    /// The access group of an app login, `""` for a saved password.
    app: String,
}

#[derive(Serialize)]
struct PasswordsFile<'a> {
    passwords: &'a [Password],
}

/// Needs the class keys in `Options`. `--app-logins` also exports the logins that other apps keep.
pub struct Passwords;

impl Exporter for Passwords {
    fn name(&self) -> &'static str {
        "passwords"
    }

    fn db(&self) -> &'static str {
        KEYCHAIN
    }

    fn reads(&self) -> &'static [&'static str] {
        &[KEYCHAIN]
    }

    fn export(&self, cx: &Cx) -> Result<String> {
        let (src, out) = (cx.src, cx.out);
        let keys = cx.opts.keys.context("needs the backup password")?;
        eprintln!("passwords: writes your saved passwords as plain text. Keep OUT in an encrypted disk image.");
        let Some(bytes) = src.read(KEYCHAIN) else { return Ok("not in this backup".into()) };
        let kc: plist::Dictionary = plist::from_bytes(&bytes).context("read the keychain")?;
        let (mut rows, mut n_device_only, mut unreadable, mut not_text) = (vec![], 0, 0, 0);
        let (mut apps, mut system) = (0, 0);
        // ponytail: `genp` (app tokens and other app secrets) is not exported. It has no URL to import by.
        for item in kc.get("inet").and_then(Value::as_array).into_iter().flatten() {
            let data = item.as_dictionary().and_then(|d| d.get("v_Data")).and_then(Value::as_data).unwrap_or_default();
            match decrypt(data, keys) {
                Some(plain) => {
                    let a = attrs(&plain);
                    let group = String::from_utf8_lossy(a.get("agrp").copied().unwrap_or_default()).into_owned();
                    // Other apps keep their own logins and tokens in `inet` items too. Apple's
                    // other groups (Health and system services) are never a password a person saved.
                    let app = !SAVED.contains(&group.as_str());
                    if app && (group.starts_with("com.apple.") || group == "apple") {
                        system += 1;
                    } else if app && !cx.opts.app_logins {
                        apps += 1;
                    } else if let Some(mut p) = password(&a) {
                        if app {
                            apps += 1;
                            p.notes = [p.notes.as_str(), &format!("App: {group}")].join(if p.notes.is_empty() {
                                ""
                            } else {
                                "\n"
                            });
                            p.app = group;
                        }
                        rows.push(p);
                    } else {
                        not_text += 1;
                    }
                }
                None if device_only(data) => n_device_only += 1,
                None => unreadable += 1,
            }
        }
        rows.sort_by(|a, b| (&a.title, &a.username, &a.url).cmp(&(&b.title, &b.username, &b.url)));
        let mut csv = String::from("Title,URL,Username,Password,Notes,OTPAuth\n");
        for p in &rows {
            csv += &csv_row(&[&p.title, &p.url, &p.username, &p.password, &p.notes, ""]);
        }
        write(&out.join("passwords.csv"), &csv)?;
        write_json(&out.join("passwords.json"), &PasswordsFile { passwords: &rows })?;
        let mut s = format!("{} passwords ({n_device_only} this-device-only skipped)", rows.len());
        match (apps, cx.opts.app_logins) {
            (0, _) => {}
            (_, true) => s += &format!(", {apps} app logins"),
            (_, false) => s += &format!(", {apps} app logins skipped (--app-logins exports them)"),
        }
        if system > 0 {
            s += &format!(", {system} Apple system items skipped");
        }
        if not_text > 0 {
            s += &format!(", {not_text} not text skipped");
        }
        if unreadable > 0 {
            s += &format!(", {unreadable} could not be read");
        }
        Ok(s)
    }
}

/// A version 3 item of class 9 to 12 is this device only: the backup keybag cannot unwrap its key.
/// The class is known only in the version 3 layout.
fn device_only(data: &[u8]) -> bool {
    le32(data, 0) == Some(3) && le32(data, 4).is_some_and(|c| DEVICE_ONLY.contains(&c))
}

/// Keychain classes that do not move to a new device: their keys need the device key.
pub const DEVICE_ONLY: std::ops::RangeInclusive<u32> = 9..=12;

/// The little-endian u32 at byte `i` of a keychain item, if the item is long enough.
pub fn le32(data: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?))
}

/// A version 3 item: version, class and wrapped key length (u32 LE), the item key wrapped with
/// the class key (AES-KW), then AES-256-GCM with the tag at the end. iOS uses no IV: GCM's
/// J0 is then GHASH of an empty IV, a zero block. None for another version or any failure.
fn decrypt(data: &[u8], keys: &ClassKeys) -> Option<Vec<u8>> {
    let (3, class, len) = (le32(data, 0)?, le32(data, 4)?, le32(data, 8)? as usize) else { return None };
    let mut key = [0u8; 32];
    KwAes256::new(keys.get(&class)?.as_slice().try_into().ok()?).unwrap_key(data.get(12..12 + len)?, &mut key).ok()?;
    AesGcm::<Aes256, U0>::new(&key.into()).decrypt(&Default::default(), data.get(12 + len..)?).ok()
}

/// One DER element: tag, body, the bytes after it.
fn tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, b) = b.split_first()?;
    let (&l, b) = b.split_first()?;
    let (len, b) = match l {
        0..0x80 => (l as usize, b),
        _ => {
            let (n, b) = b.split_at_checked((l & 0x7f) as usize).filter(|(n, _)| n.len() <= 4)?;
            (n.iter().fold(0, |a, x| a << 8 | *x as usize), b)
        }
    };
    let (body, rest) = b.split_at_checked(len)?;
    Some((tag, body, rest))
}

/// The item attributes: a DER SET of SEQUENCE {UTF8String key, value}. Values stay raw bytes.
fn attrs(der: &[u8]) -> HashMap<&str, &[u8]> {
    let mut out = HashMap::new();
    let Some((_, mut set, _)) = tlv(der) else { return out };
    while let Some((_, pair, rest)) = tlv(set) {
        set = rest;
        if let Some((_, k, v)) = tlv(pair)
            && let Some((_, v, _)) = tlv(v)
            && let Ok(k) = str::from_utf8(k)
        {
            out.insert(k, v);
        }
    }
    out
}

/// None when the secret is not text: some `inet` items hold a token, such as a binary plist, not
/// a password that a person types. A password manager cannot import those.
fn password(a: &HashMap<&str, &[u8]>) -> Option<Password> {
    let secret = str::from_utf8(a.get("v_Data").copied().unwrap_or_default()).ok()?;
    if secret.chars().any(char::is_control) {
        return None;
    }
    let text = |k| String::from_utf8_lossy(a.get(k).copied().unwrap_or_default()).into_owned();
    // `ptcl` is a FourCharCode INTEGER, so its bytes are the four letters, like `htps`.
    let (scheme, default) = if a.get("ptcl") == Some(&&b"http"[..]) { ("http", 80) } else { ("https", 443) };
    let port = a.get("port").filter(|b| b.len() <= 4).map_or(0, |b| b.iter().fold(0u32, |n, x| n << 8 | *x as u32));
    let port = if port == 0 || port == default { String::new() } else { format!(":{port}") };
    let host = text("srvr");
    Some(Password {
        url: format!("{scheme}://{host}{port}{}", text("path")),
        title: host,
        username: text("acct"),
        password: secret.to_string(),
        notes: text("icmt"),
        app: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use aes_gcm::aes::cipher::BlockCipherEncrypt;

    use super::*;

    /// iOS encrypts with no IV. Then J0 is zero and the first block is XORed with AES(K, 0...01),
    /// as in the iphone-dataprotection keychain tool. This pins it, apart from the aes-gcm internals.
    #[test]
    fn no_iv_means_counter_one() {
        let key = [7u8; 32];
        let sealed = AesGcm::<Aes256, U0>::new(&key.into()).encrypt(&Default::default(), &[0u8; 16][..]).unwrap();
        let mut ks = [0u8; 16];
        ks[15] = 1;
        let mut block = ks.into();
        Aes256::new(&key.into()).encrypt_block(&mut block);
        assert_eq!(&sealed[..16], block.as_slice());
    }

    /// Only a version 3 header is read as a class. Another version of class 9 to 12 is not "this device only".
    #[test]
    fn device_only_needs_version_3() {
        let item = |v: u32, c: u32| [v.to_le_bytes(), c.to_le_bytes()].concat();
        assert!(device_only(&item(3, 10)) && device_only(&item(3, 12)));
        assert!(!device_only(&item(4, 10)) && !device_only(&item(3, 8)) && !device_only(&[]));
    }

    #[test]
    fn der_long_lengths_and_bad_input() {
        let body = vec![b'a'; 200];
        let mut el = vec![0x0c, 0x81, 200];
        el.extend(&body);
        assert_eq!(tlv(&el), Some((0x0c, &body[..], &[][..])));
        assert_eq!(tlv(&[0x0c, 0x05, b'a']), None);
        assert_eq!(tlv(&[0x0c, 0x85, 1, 1, 1, 1, 1]), None);
        assert!(attrs(&[0x31, 0x02, 0x30]).is_empty());
    }
}
