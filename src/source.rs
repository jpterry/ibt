//! One reader for the two things `ibt` inspects: an encrypted backup and an `extract` folder.
//! Read only. Callers see `DOMAIN/PATH` names and never learn which one they have.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::Result;
use crabapple::{Backup, backup::models::file::BackupFileEntry};

use crate::FLAG_FILE;

/// One backup entry, from a backup's manifest or an export's index.tsv.
pub struct Entry {
    pub domain: String,
    pub path: String,
    /// `file`, `dir` or `link`, as in `ls` and index.tsv.
    pub kind: &'static str,
    pub size: u64,
    pub file_id: String,
    /// iOS data protection class. index.tsv does not record it.
    pub class: Option<u32>,
}

pub enum Source<'a> {
    Backup {
        backup: &'a Backup,
        entries: Vec<Entry>,
        files: HashMap<String, BackupFileEntry>,
    },
    /// `local` holds the files whose bytes are in the folder (index.tsv status is not `not-local` or `fail`).
    Export {
        root: PathBuf,
        entries: Vec<Entry>,
        local: HashSet<String>,
    },
}

impl<'a> Source<'a> {
    pub fn backup(backup: &'a Backup) -> Result<Self> {
        let raw = backup.entries()?;
        let entries = raw
            .iter()
            .map(|e| Entry {
                domain: e.domain.clone(),
                path: e.relative_path.clone(),
                kind: crate::kind(e.flags),
                size: e.metadata.size,
                file_id: e.file_id.clone(),
                class: Some(e.metadata.protection_class.into()),
            })
            .collect();
        let files = raw.into_iter().filter(|e| e.flags == FLAG_FILE).map(|e| (crate::name(&e), e)).collect();
        Ok(Source::Backup { backup, entries, files })
    }

    pub fn export(dir: &Path) -> Result<Source<'static>> {
        let index = fs::read_to_string(dir.join("index.tsv"))?;
        let (mut entries, mut local) = (vec![], HashSet::new());
        for l in index.lines().skip(1) {
            // status kind size actual mtime mode file_id domain path
            let f: Vec<&str> = l.splitn(9, '\t').collect();
            if f.len() != 9 {
                continue;
            }
            let kind = match f[1] {
                "file" => "file",
                "dir" => "dir",
                _ => "link",
            };
            let e = Entry {
                domain: f[7].into(),
                path: crate::tsv_unescape(f[8]),
                kind,
                size: f[2].parse().unwrap_or(0),
                file_id: f[6].into(),
                class: None,
            };
            if kind == "file" && ["ok", "size-diff"].contains(&f[0]) {
                local.insert(format!("{}/{}", e.domain, e.path));
            }
            entries.push(e);
        }
        // Older exports have the domains at the top level, without `files/`.
        let root = if dir.join("files").is_dir() { dir.join("files") } else { dir.to_path_buf() };
        Ok(Source::Export { root, entries, local })
    }

    pub fn entries(&self) -> &[Entry] {
        match self {
            Source::Backup { entries, .. } | Source::Export { entries, .. } => entries,
        }
    }

    /// Each file entry as DOMAIN/PATH and its manifest size.
    pub fn files(&self) -> impl Iterator<Item = (String, u64)> + '_ {
        self.entries().iter().filter(|e| e.kind == "file").map(|e| (format!("{}/{}", e.domain, e.path), e.size))
    }

    /// The decrypted bytes of DOMAIN/PATH.
    pub fn read(&self, name: &str) -> Option<Vec<u8>> {
        match self {
            Source::Backup { backup, files, .. } => backup.decrypt_entry(files.get(name)?).ok(),
            Source::Export { root, .. } => fs::read(root.join(name)).ok(),
        }
    }

    /// Stream DOMAIN/PATH to `dest`. `Ok(false)` when the entry is absent or has no bytes here
    /// (iCloud-only, `not-local`, or its blob file is gone from the backup folder).
    pub fn copy_to(&self, name: &str, dest: &Path) -> Result<bool> {
        let mut from: Box<dyn io::Read> = match self {
            Source::Backup { backup, files, .. } => match files.get(name) {
                // An empty blob is an iCloud file that is not on the device. A lost blob has no bytes either.
                Some(e) if fs::metadata(backup.backup_path.join(e.source())).is_ok_and(|m| m.len() > 0) => {
                    Box::new(backup.decrypt_entry_stream(e)?)
                }
                _ => return Ok(false),
            },
            Source::Export { root, local, .. } => match local.contains(name) {
                true => {
                    fs::create_dir_all(dest.parent().unwrap_or(Path::new(".")))?;
                    // A clone shares blocks, so it is instant and free. It carries the source
                    // mtime, which no exporter reads; the mode is reset to match a stream copy.
                    // clonefile never overwrites, so drop an old dest first. Falls back to a
                    // stream copy off APFS or across volumes.
                    let _ = fs::remove_file(dest);
                    if crate::apfs::clone(&root.join(name), dest).is_ok() {
                        fs::set_permissions(dest, fs::Permissions::from_mode(0o600))?;
                        return Ok(true);
                    }
                    Box::new(fs::File::open(root.join(name))?)
                }
                false => return Ok(false),
            },
        };
        fs::create_dir_all(dest.parent().unwrap_or(Path::new(".")))?;
        // Plaintext: owner only.
        let mut to = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(dest)?;
        // A read or decrypt error part way leaves no half-written file behind.
        if let Err(e) = io::copy(&mut from, &mut to).and_then(|_| to.flush()) {
            let _ = fs::remove_file(dest);
            return Err(e.into());
        }
        Ok(true)
    }

    /// A private copy of a SQLite database with its -wal and -shm, under the process temp dir,
    /// opened read-write: SQLite replays the WAL into the copy and the source stays untouched.
    pub fn sqlite(&self, name: &str) -> Result<Option<rusqlite::Connection>> {
        let dest = std::env::temp_dir().join(name);
        if !self.copy_to(name, &dest)? {
            return Ok(None);
        }
        for sfx in ["-wal", "-shm"] {
            // Drop a stale sidecar from an earlier copy of the same name.
            if !self.copy_to(&format!("{name}{sfx}"), &PathBuf::from(format!("{}{sfx}", dest.display())))? {
                let _ = fs::remove_file(format!("{}{sfx}", dest.display()));
            }
        }
        Ok(Some(rusqlite::Connection::open(dest)?))
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use super::*;

    const HEADER: &str = "status\tkind\tsize\tactual\tmtime\tmode\tfile_id\tdomain\tpath\n";

    /// An export folder with the given (status, DOMAIN/PATH, bytes) rows.
    fn export(name: &str, files: &[(&str, &str, &[u8])]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ibt-source-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut index = HEADER.to_string();
        for (status, full, data) in files {
            let (domain, path) = full.split_once('/').unwrap();
            index += &format!("{status}\tfile\t{}\t{}\t0\t600\tid\t{domain}\t{path}\n", data.len(), data.len());
            if *status == "ok" {
                let p = dir.join("files").join(full);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, data).unwrap();
            }
        }
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("index.tsv"), index).unwrap();
        dir
    }

    fn listing(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = vec![];
        let mut todo = vec![dir.to_path_buf()];
        while let Some(d) = todo.pop() {
            for e in fs::read_dir(d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    todo.push(p);
                } else {
                    out.push((p.clone(), fs::read(p).unwrap()));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn sqlite_copy_includes_wal() {
        // The writer stays open, so its row is still in x.db-wal (closing would checkpoint it).
        let w = std::env::temp_dir().join(format!("ibt-source-{}-writer", std::process::id()));
        let _ = fs::remove_dir_all(&w);
        fs::create_dir_all(&w).unwrap();
        let writer = rusqlite::Connection::open(w.join("x.db")).unwrap();
        writer.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).unwrap();
        writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        writer.execute_batch("CREATE TABLE t(v); INSERT INTO t VALUES ('in-wal');").unwrap();
        let (db, wal) = (fs::read(w.join("x.db")).unwrap(), fs::read(w.join("x.db-wal")).unwrap());
        let dir = export("wal", &[("ok", "HomeDomain/x.db", &db), ("ok", "HomeDomain/x.db-wal", &wal)]);
        let src = Source::export(&dir).unwrap();
        let before = listing(&dir);

        let conn = src.sqlite("HomeDomain/x.db").unwrap().unwrap();
        let v: String = conn.query_row("SELECT v FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(v, "in-wal");
        // The source folder is unchanged: same file names, same bytes.
        assert_eq!(before, listing(&dir));
    }

    #[test]
    fn missing_entry_is_none() {
        let dir = export("missing", &[]);
        let src = Source::export(&dir).unwrap();
        assert!(src.sqlite("HomeDomain/nope.db").unwrap().is_none());
        assert!(!src.copy_to("HomeDomain/nope", &dir.join("o")).unwrap());
    }

    #[test]
    fn copy_to_streams_and_skips_not_local() {
        let dir = export("copy", &[("ok", "HomeDomain/a", b"abc"), ("not-local", "HomeDomain/b", b"")]);
        let src = Source::export(&dir).unwrap();
        assert!(src.copy_to("HomeDomain/a", &dir.join("o/a")).unwrap());
        assert_eq!(fs::read(dir.join("o/a")).unwrap(), b"abc");
        assert!(!src.copy_to("HomeDomain/b", &dir.join("o/b")).unwrap());
        assert!(!dir.join("o/b").exists());
        assert_eq!(src.entries().len(), 2);
    }

    /// Bytes a file holds that no other file shares. 0 for a full clone.
    fn private_size(p: &Path) -> i64 {
        use std::os::unix::ffi::OsStrExt;
        const FSOPT_ATTR_CMN_EXTENDED: u64 = 0x20;
        const ATTR_CMNEXT_PRIVATESIZE: u32 = 0x8;
        let path = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        // SAFETY: zeroed attrlist is valid; buf is large enough for length + one off_t.
        let mut al: libc::attrlist = unsafe { std::mem::zeroed() };
        al.bitmapcount = libc::ATTR_BIT_MAP_COUNT as u16;
        al.forkattr = ATTR_CMNEXT_PRIVATESIZE;
        let mut buf = [0u8; 16];
        let rc = unsafe {
            libc::getattrlist(
                path.as_ptr(),
                &mut al as *mut _ as *mut libc::c_void,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
                FSOPT_ATTR_CMN_EXTENDED as u32,
            )
        };
        assert_eq!(rc, 0, "getattrlist: {}", io::Error::last_os_error());
        i64::from_ne_bytes(buf[4..12].try_into().unwrap())
    }

    #[test]
    fn copy_to_clones_from_an_extract() {
        let data = vec![7u8; 1 << 20];
        let dir = export("clone", &[("ok", "HomeDomain/big", &data)]);
        let src = Source::export(&dir).unwrap();
        let from = dir.join("files/HomeDomain/big");
        let mode = fs::metadata(&from).unwrap().permissions().mode();
        let dest = dir.join("o/big");
        assert!(src.copy_to("HomeDomain/big", &dest).unwrap());
        assert_eq!(fs::read(&dest).unwrap(), data);
        assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read(&from).unwrap(), data);
        assert_eq!(fs::metadata(&from).unwrap().permissions().mode(), mode);
        assert_eq!(private_size(&dest), 0, "dest is a copy, not a clone");
        // An existing dest is replaced, as before.
        fs::write(&dest, b"old").unwrap();
        assert!(src.copy_to("HomeDomain/big", &dest).unwrap());
        assert_eq!(fs::read(&dest).unwrap(), data);
    }
}
