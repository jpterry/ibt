//! Class keys from the backup keybag (`BackupKeyBag` in Manifest.plist), for data that the
//! backup encrypts again inside a file: keychain items. crabapple unwraps them but does not expose them.

use std::collections::HashMap;

use aes_kw::{KeyInit, KwAes256};
use anyhow::{Context, Result, bail};
use crabapple::backup::crypto::derive_key_from_password;

pub type ClassKeys = HashMap<u32, Vec<u8>>;

/// The class keys that the backup password alone unwraps (WRAP 2). WRAP 3 classes also need the
/// device key, which never leaves the device, so they are left out. A wrong password is an error.
pub fn class_keys(manifest_plist: &[u8], password: &str) -> Result<ClassKeys> {
    let m: plist::Dictionary = plist::from_bytes(manifest_plist).context("read Manifest.plist")?;
    let bag = m.get("BackupKeyBag").and_then(plist::Value::as_data).context("no BackupKeyBag in Manifest.plist")?;
    // TLV records: 4-byte tag, big-endian u32 length, value. The header comes first; each class
    // record starts with its UUID and ends with WPKY.
    let (mut head, mut wrapped) = (HashMap::new(), vec![]);
    let (mut class, mut wrap) = (None, 0);
    let mut rest = bag;
    while rest.len() >= 8 {
        let (tag, len) = (&rest[..4], u32::from_be_bytes(rest[4..8].try_into()?) as usize);
        let val = rest.get(8..8 + len).context("keybag record past the end")?;
        rest = &rest[8 + len..];
        let int = || val.try_into().map(u32::from_be_bytes).ok();
        match tag {
            b"CLAS" => {
                // A record without WRAP must not take the WRAP of the record before it.
                (class, wrap) = (int(), 0)
            }
            b"WRAP" if class.is_some() => wrap = int().unwrap_or(0),
            b"WPKY" => {
                if let (Some(c), 2) = (class.take(), wrap) {
                    wrapped.push((c, val));
                }
            }
            _ if class.is_none() => {
                head.insert(tag, val);
            }
            _ => {}
        }
    }
    let get = |t: &[u8]| head.get(t).copied().with_context(|| format!("keybag has no {}", String::from_utf8_lossy(t)));
    let int = |t: &[u8]| -> Result<u32> { Ok(u32::from_be_bytes(get(t)?.try_into()?)) };
    let master =
        derive_key_from_password(password.as_bytes(), get(b"DPSL")?, int(b"DPIC")?, get(b"SALT")?, int(b"ITER")?)?;
    let kw = KwAes256::new(master.as_slice().try_into()?);
    let mut keys = ClassKeys::new();
    for (c, w) in wrapped {
        let mut k = vec![0u8; w.len().saturating_sub(8)];
        if kw.unwrap_key(w, &mut k).is_err() {
            bail!("wrong backup password: it does not unwrap the keybag");
        }
        keys.insert(c, k);
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes_kw::{KeyInit, KwAes256};

    fn tlv(out: &mut Vec<u8>, tag: &[u8; 4], value: &[u8]) {
        out.extend(tag);
        out.extend((value.len() as u32).to_be_bytes());
        out.extend(value);
    }

    fn key(c: u32) -> Vec<u8> {
        (0..32).map(|i| i as u8 ^ c as u8).collect()
    }

    /// A Manifest.plist with the e2e fixture's keybag shape: one round of each PBKDF2 pass.
    /// `no_wrap`: a class whose record has no WRAP tag.
    fn manifest(password: &str, no_wrap: u32) -> Vec<u8> {
        let (dpsl, salt) = ([1u8; 20], [2u8; 20]);
        let mut pw = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password.as_bytes(), &dpsl, 1, &mut pw);
        let mut master = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<sha1::Sha1>(&pw, &salt, 1, &mut master);
        let mut bag = vec![];
        tlv(&mut bag, b"VERS", &3u32.to_be_bytes());
        tlv(&mut bag, b"TYPE", &1u32.to_be_bytes());
        tlv(&mut bag, b"UUID", &[0; 16]);
        tlv(&mut bag, b"WRAP", &0u32.to_be_bytes());
        tlv(&mut bag, b"SALT", &salt);
        tlv(&mut bag, b"ITER", &1u32.to_be_bytes());
        tlv(&mut bag, b"DPSL", &dpsl);
        tlv(&mut bag, b"DPIC", &1u32.to_be_bytes());
        for c in (1..=4).chain(6..=11) {
            let wrap = if c >= 9 { 3u32 } else { 2 };
            let mut w = vec![0u8; 40];
            // WRAP 3: the class key is encrypted with the device key, then wrapped. Any bytes stand in.
            let k = if wrap == 2 { key(c) } else { vec![9; 32] };
            KwAes256::new(&master.into()).wrap_key(&k, &mut w).unwrap();
            tlv(&mut bag, b"UUID", &[c as u8; 16]);
            tlv(&mut bag, b"CLAS", &c.to_be_bytes());
            if c != no_wrap {
                tlv(&mut bag, b"WRAP", &wrap.to_be_bytes());
            }
            tlv(&mut bag, b"KTYP", &0u32.to_be_bytes());
            tlv(&mut bag, b"WPKY", &w);
        }
        let mut d = plist::Dictionary::new();
        d.insert("BackupKeyBag".into(), plist::Value::Data(bag));
        let mut out = vec![];
        plist::to_writer_xml(&mut out, &plist::Value::Dictionary(d)).unwrap();
        out
    }

    #[test]
    fn unwraps_password_only_classes() {
        let keys = class_keys(&manifest("pw", 0), "pw").unwrap();
        let mut got: Vec<_> = keys.keys().copied().collect();
        got.sort();
        assert_eq!(got, [1, 2, 3, 4, 6, 7, 8]);
        assert!(got.iter().all(|c| keys[c] == key(*c)));
        assert!(class_keys(&manifest("pw", 0), "wrong").is_err(), "a wrong password is an error");
    }

    /// A class record without WRAP does not take the WRAP of the record before it.
    #[test]
    fn class_without_wrap_is_skipped() {
        let keys = class_keys(&manifest("pw", 2), "pw").unwrap();
        assert!(!keys.contains_key(&2) && keys.contains_key(&1) && keys.contains_key(&3), "{:?}", keys.keys());
    }
}
