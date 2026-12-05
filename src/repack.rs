//! Write a modified copy of an encrypted backup.
//!
//! Only touched blobs and Manifest.db change. Every other file is an APFS clone of the
//! source, so the copy is instant and costs no space until something differs.

use std::{collections::BTreeMap, fs, path::Path, process::Command};

use aes_kw::{KeyInit, KwAes256};
use anyhow::{Context, Result, bail, ensure};
use crabapple::{
    Authentication, Backup,
    backup::{crypto::aes_encrypt_cbc_with_padding, models::file::BackupFileEntry},
};
use plist::Value;
use rusqlite::{Connection, params};

use crate::FLAG_FILE;

pub struct Plan {
    /// `domain/relative/path` entries to delete. A directory takes its children with it.
    pub deletes: Vec<String>,
    /// Plist edits. `None` removes the key; `Some` sets it.
    pub edits: Vec<KeyEdit>,
}

pub struct KeyEdit {
    pub file: String,
    pub key: String,
    pub value: Option<Value>,
}

impl KeyEdit {
    /// `FILE:KEY` removes; `FILE:KEY=VALUE` sets (true/false/integer, else string).
    pub fn parse(spec: &str) -> Result<Self> {
        let (file, rest) = spec.split_once(':').context("expected FILE:KEY[=VALUE]")?;
        let (key, value) = match rest.split_once('=') {
            None => (rest, None),
            Some((k, v)) => (k, Some(match v {
                "true" => Value::Boolean(true),
                "false" => Value::Boolean(false),
                _ => v.parse::<i64>().map_or_else(|_| Value::String(v.into()), |n| Value::Integer(n.into())),
            })),
        };
        Ok(KeyEdit { file: file.into(), key: key.into(), value })
    }
}

/// Caller must check that `out` does not exist yet, and remove it if this fails.
pub fn repack(backup: &Backup, out: &Path, plan: &Plan) -> Result<()> {
    let st = Command::new("cp").arg("-cR").arg(&backup.backup_path).arg(out).status()?;
    ensure!(st.success(), "clone failed; source and output must be on the same APFS volume");

    // main points TMPDIR at IBT_TMPDIR when set.
    let db_path = std::env::temp_dir().join("repack-Manifest.db");
    fs::copy(backup.manifest_db_path(), &db_path)?;
    // Plaintext index: delete it on every exit path, errors included.
    let _cleanup = RemoveOnDrop(&db_path);
    let db = Connection::open(&db_path)?;

    for target in &plan.deletes {
        delete(&db, out, target)?;
    }

    let mut by_file: BTreeMap<&str, Vec<&KeyEdit>> = BTreeMap::new();
    for ed in &plan.edits {
        by_file.entry(&ed.file).or_default().push(ed);
    }
    let entries = backup.entries()?;
    for (file, edits) in by_file {
        let e = entries
            .iter()
            .find(|e| format!("{}/{}", e.domain, e.relative_path) == file)
            .with_context(|| format!("no entry {file}"))?;
        edit_plist(backup, &db, out, e, &edits)?;
    }

    drop(db);
    let key = manifest_key(backup)?;
    fs::write(out.join("Manifest.db"), aes_encrypt_cbc_with_padding(&fs::read(&db_path)?, &key.into())?)?;
    println!("wrote {}", out.display());
    Ok(())
}

struct RemoveOnDrop<'a>(&'a Path);

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0);
    }
}

/// Reopen the output with the source's key and confirm every planned change is present.
pub fn verify(out: &Path, derived_key_hex: String, plan: &Plan) -> Result<()> {
    let b = Backup::open(out, &Authentication::DerivedKey(derived_key_hex)).context("reopen output")?;
    let entries = b.entries()?;
    let find = |s: &str| entries.iter().find(|e| format!("{}/{}", e.domain, e.relative_path) == s);
    for d in &plan.deletes {
        let (domain, path) = split_target(d);
        let left = entries
            .iter()
            .filter(|e| {
                e.domain == domain
                    && (path.is_empty()
                        || e.relative_path == path
                        || e.relative_path.strip_prefix(path).is_some_and(|r| r.starts_with('/')))
            })
            .count();
        ensure!(left == 0, "verify: {d} still has {left} entries");
    }
    for ed in &plan.edits {
        let (file, key) = (&ed.file, &ed.key);
        let e = find(file).with_context(|| format!("verify: {file} missing"))?;
        let data = b.decrypt_entry(e)?;
        ensure!(data.len() as u64 == e.metadata.size, "verify: {file} size not updated");
        let v: Value = plist::from_bytes(&data)?;
        ensure!(lookup(&v, key) == ed.value.as_ref(), "verify: {file}:{key} not applied");
    }
    println!("verified: {} entries, all planned changes present", entries.len());
    Ok(())
}

fn delete(db: &Connection, out: &Path, target: &str) -> Result<()> {
    let (domain, path) = split_target(target);
    // A bare domain removes all of it. substr, not LIKE: real paths contain % and _.
    let sel = if path.is_empty() {
        "FROM Files WHERE domain = ?1 AND ?2 = ''"
    } else {
        "FROM Files WHERE domain = ?1 AND (relativePath = ?2 OR substr(relativePath, 1, length(?2) + 1) = ?2 || '/')"
    };
    let rows: Vec<(String, u32)> = db
        .prepare(&format!("SELECT fileID, flags {sel}"))?
        .query_map(params![domain, path], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    ensure!(!rows.is_empty(), "no entry {target}");
    for (id, flags) in &rows {
        if *flags == FLAG_FILE {
            let blob = out.join(&id[..2]).join(id);
            if blob.exists() {
                fs::remove_file(blob)?;
            }
        }
    }
    db.execute(&format!("DELETE {sel}"), params![domain, path])?;
    println!("deleted {target} ({} entries)", rows.len());
    Ok(())
}

/// `DOMAIN`, `DOMAIN/`, `DOMAIN/dir/` or `DOMAIN/path` -> (domain, path without trailing '/').
fn split_target(target: &str) -> (&str, &str) {
    let (domain, path) = target.split_once('/').unwrap_or((target, ""));
    (domain, path.trim_end_matches('/'))
}

fn edit_plist(backup: &Backup, db: &Connection, out: &Path, e: &BackupFileEntry, edits: &[&KeyEdit]) -> Result<()> {
    let data = backup.decrypt_entry(e)?;
    let binary = data.starts_with(b"bplist00");
    let mut v: Value = plist::from_bytes(&data).context("not a plist")?;
    for ed in edits {
        let k = &ed.key;
        match &ed.value {
            None => remove(&mut v, k).with_context(|| format!("{}: key {k}", e.relative_path))?,
            Some(val) => set(&mut v, k, val.clone()).with_context(|| format!("{}: key {k}", e.relative_path))?,
        }
        println!("edited {}/{}:{k} -> {:?}", e.domain, e.relative_path, ed.value);
    }
    // Keep the original encoding so iOS reads it exactly as before.
    let mut new = Vec::new();
    if binary {
        plist::to_writer_binary(&mut new, &v)?;
    } else {
        plist::to_writer_xml(&mut new, &v)?;
    }

    // Reuse the file's existing key: the wrapped key in the manifest stays valid.
    let fk = e.metadata.encryption_key.as_ref().context("file has no key")?;
    let class_key = &backup.manifest.get_class_key(fk.protection_class_id)?.key;
    let mut file_key = vec![0u8; fk.file_key.len() - 8];
    KwAes256::new(class_key.as_slice().try_into()?)
        .unwrap_key(&fk.file_key, &mut file_key)
        .map_err(|_| anyhow::anyhow!("unwrap file key"))?;
    fs::write(out.join(e.source()), aes_encrypt_cbc_with_padding(&new, &file_key.into())?)?;

    // iOS checks restored sizes against the MBFile record, so it must match the new bytes.
    let blob: Vec<u8> = db.query_row("SELECT file FROM Files WHERE fileID = ?1", [&e.file_id], |r| r.get(0))?;
    let mut mb: Value = plist::from_bytes(&blob)?;
    set_mbfile_size(&mut mb, new.len() as u64)?;
    let mut buf = Vec::new();
    plist::to_writer_binary(&mut buf, &mb)?;
    db.execute("UPDATE Files SET file = ?1 WHERE fileID = ?2", params![buf, e.file_id])?;
    Ok(())
}

fn set_mbfile_size(archive: &mut Value, size: u64) -> Result<()> {
    let d = archive.as_dictionary_mut().context("MBFile not a dict")?;
    let root = d
        .get("$top")
        .and_then(Value::as_dictionary)
        .and_then(|t| t.get("root"))
        .and_then(Value::as_uid)
        .context("MBFile root")?
        .get() as usize;
    let obj = d
        .get_mut("$objects")
        .and_then(Value::as_array_mut)
        .and_then(|o| o.get_mut(root))
        .and_then(Value::as_dictionary_mut)
        .context("MBFile object")?;
    obj.insert("Size".into(), Value::Integer(size.into()));
    Ok(())
}

/// Walk to the container that holds the last segment of `key`.
fn parent_mut<'a, 'k>(mut cur: &'a mut Value, key: &'k str) -> Result<(&'a mut Value, &'k str)> {
    let (parent, last) = key.rsplit_once('/').unwrap_or(("", key));
    for seg in parent.split('/').filter(|s| !s.is_empty()) {
        cur = match cur {
            Value::Dictionary(d) => d.get_mut(seg),
            Value::Array(a) => seg.parse::<usize>().ok().and_then(|i| a.get_mut(i)),
            _ => None,
        }
        .with_context(|| format!("missing {seg}"))?;
    }
    Ok((cur, last))
}

fn remove(v: &mut Value, key: &str) -> Result<()> {
    let (cur, last) = parent_mut(v, key)?;
    match cur {
        Value::Dictionary(d) => d.remove(last).map(|_| ()).with_context(|| format!("missing {last}")),
        Value::Array(a) => {
            let i: usize = last.parse()?;
            ensure!(i < a.len(), "index {i} out of range");
            a.remove(i);
            Ok(())
        }
        _ => bail!("parent of {last} is not a container"),
    }
}

fn set(v: &mut Value, key: &str, val: Value) -> Result<()> {
    let (cur, last) = parent_mut(v, key)?;
    cur.as_dictionary_mut().context("parent is not a dict")?.insert(last.into(), val);
    Ok(())
}

fn lookup<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('/').try_fold(v, |cur, seg| match cur {
        Value::Dictionary(d) => d.get(seg),
        Value::Array(a) => a.get(seg.parse::<usize>().ok()?),
        _ => None,
    })
}

pub fn manifest_key(backup: &Backup) -> Result<Vec<u8>> {
    // Not backup.decryption_key(): that is the password-derived key, not Manifest.db's key.
    let hex = backup.manifest_db.decryption_key.as_ref().context("backup is not encrypted")?;
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(Into::into))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_and_plist_edits() {
        assert_eq!(split_target("AppDomain-x"), ("AppDomain-x", ""));
        assert_eq!(split_target("AppDomain-x/"), ("AppDomain-x", ""));
        assert_eq!(split_target("HomeDomain/Library/Caches/"), ("HomeDomain", "Library/Caches"));

        let ed = KeyEdit::parse("D/f.plist:A/B=false").unwrap();
        assert_eq!((ed.file.as_str(), ed.key.as_str(), ed.value), ("D/f.plist", "A/B", Some(Value::Boolean(false))));
        assert!(KeyEdit::parse("D/f.plist:A").unwrap().value.is_none());

        let mut v: Value = plist::from_bytes(br#"<plist><dict><key>A</key><dict><key>B</key><true/><key>C</key><array><string>x</string></array></dict></dict></plist>"#).unwrap();
        set(&mut v, "A/B", Value::Boolean(false)).unwrap();
        assert_eq!(lookup(&v, "A/B"), Some(&Value::Boolean(false)));
        remove(&mut v, "A/C/0").unwrap();
        assert_eq!(lookup(&v, "A/C/0"), None);
        remove(&mut v, "A/B").unwrap();
        assert_eq!(lookup(&v, "A/B"), None);
        assert!(remove(&mut v, "A/missing").is_err());
        assert!(set(&mut v, "Nope/X", Value::Boolean(true)).is_err());
    }
}
