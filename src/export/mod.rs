//! `ibt export`: app data as files you can open anywhere. One folder per data type under OUT.

use std::{fmt::Display, fs, io::Write as _, os::unix::fs::OpenOptionsExt, path::Path};

use anyhow::{Result, bail};
use chrono::{DateTime, Local, SecondsFormat, Utc};
use clap::ValueEnum;
use serde::Serialize;

use crate::{keybag::ClassKeys, source::Source};
pub use contacts::Names;

pub mod calendar;
pub mod calls;
mod chat;
pub mod contacts;
pub mod health;
mod index;
pub mod messages;
pub mod notes;
mod notes_table;
pub mod passwords;
pub mod photos;
pub mod reminders;
pub mod safari;
pub mod voice_memos;
pub mod voicemail;
pub mod whatsapp;

/// What `export` can write. Variant order is run order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum Data {
    Contacts,
    #[value(alias = "sms")]
    Messages,
    Calendar,
    Reminders,
    Calls,
    Voicemail,
    Notes,
    Whatsapp,
    #[value(name = "voice-memos")]
    VoiceMemos,
    Safari,
    Health,
    Passwords,
    Photos,
}

/// One data type's exporter. The trait is the whole interface `run` and the size estimate use.
pub trait Exporter {
    /// The CLI value and the folder name under OUT.
    fn name(&self) -> &'static str;
    /// DOMAIN/PATH of the database, or a prefix of its name when the name is random.
    /// No file entry that starts with it = not in this backup.
    fn db(&self) -> &'static str;
    /// DOMAIN/PATH prefixes of every file this exporter reads. The estimate adds up their sizes.
    fn reads(&self) -> &'static [&'static str];
    /// Write to `cx.out` and return the summary line (counts only).
    fn export(&self, cx: &Cx) -> Result<String>;
}

/// What every exporter gets: the source, its own folder under OUT, contact names and the options.
pub struct Cx<'a> {
    pub src: &'a Source<'a>,
    pub out: &'a Path,
    pub names: &'a Names,
    pub opts: &'a Options<'a>,
}

impl Data {
    pub fn exporter(&self) -> &'static dyn Exporter {
        match self {
            Data::Contacts => &contacts::Contacts,
            Data::Messages => &messages::Messages,
            Data::Calendar => &calendar::Calendar,
            Data::Reminders => &reminders::Reminders,
            Data::Calls => &calls::Calls,
            Data::Voicemail => &voicemail::Voicemail,
            Data::Notes => &notes::Notes,
            Data::Whatsapp => &whatsapp::Whatsapp,
            Data::VoiceMemos => &voice_memos::VoiceMemos,
            Data::Safari => &safari::Safari,
            Data::Health => &health::Health,
            Data::Passwords => &passwords::Passwords,
            Data::Photos => &photos::Photos,
        }
    }

    /// Photos can be hundreds of GB, health is millions of rows and passwords is every saved
    /// password in plain text, so `--all` leaves them out: the user names them.
    pub fn in_all(&self) -> bool {
        !matches!(self, Data::Health | Data::Passwords | Data::Photos)
    }
}

/// Bytes of the files `e` reads, from the entry list alone. None when its database is not in the backup.
/// ponytail: counts every file under the prefixes, so it is high when an export skips files.
fn estimate(src: &Source, e: &dyn Exporter) -> Option<u64> {
    let files =
        || src.entries().iter().filter(|x| x.kind == "file").map(|x| (format!("{}/{}", x.domain, x.path), x.size));
    if !files().any(|(n, _)| n.starts_with(e.db())) {
        return None;
    }
    Some(files().filter(|(n, _)| e.reads().iter().any(|p| n.starts_with(p))).map(|(_, s)| s).sum())
}

/// Choices for some types. `deleted`: photos also exports the photos in Recently Deleted.
/// `keys`: the backup keybag's class keys, which passwords needs. `app_logins`: passwords also
/// exports the logins that other apps keep.
pub struct Options<'a> {
    pub deleted: bool,
    pub app_logins: bool,
    pub keys: Option<&'a ClassKeys>,
}

/// Print the size estimate, then write each selected data type to OUT/<data>.
/// One that fails does not stop the others. With `estimate_only`, stop after the estimate.
/// With `all`, the estimate also shows the size of each type that `--all` leaves out.
pub fn run(src: &Source, data: &[Data], all: bool, out: &Path, estimate_only: bool, opts: &Options) -> Result<()> {
    let mut sel = data.to_vec();
    sel.sort();
    sel.dedup();
    // Decide from the manifest alone, so a backup with nothing to export is refused before any decrypt or write.
    let sizes: Vec<_> = sel.iter().map(|d| estimate(src, d.exporter())).collect();
    println!("estimate (from the backup list, can be a little high):");
    for (d, size) in sel.iter().zip(&sizes) {
        println!("  {:<10} {}", d.exporter().name(), size.map_or("not in this backup".into(), human));
    }
    println!("  {:<10} {}", "total", human(sizes.iter().flatten().sum()));
    for d in Data::value_variants().iter().filter(|d| all && !d.in_all()) {
        let size = estimate(src, d.exporter()).map_or("not in this backup".into(), human);
        println!("  {:<10} not in --all ({size})", d.exporter().name());
    }
    if estimate_only {
        return Ok(());
    }
    if sizes.iter().all(Option::is_none) {
        let names: Vec<_> = sel.iter().map(|d| d.exporter().name()).collect();
        bail!("nothing to export: this backup has no {}", names.join(", "));
    }
    let names = contacts::names(src).unwrap_or_else(|e| {
        eprintln!("contact names: {e:#}");
        Names::default()
    });
    let mut failed = 0;
    for (d, size) in sel.iter().zip(&sizes) {
        let e = d.exporter();
        let (name, dir) = (e.name(), out.join(e.name()));
        if size.is_none() {
            println!("{name}: not in this backup");
            continue;
        }
        if dir.exists() {
            eprintln!("{name}: FAIL {} exists", dir.display());
            failed += 1;
            continue;
        }
        let res = fs::create_dir_all(&dir)
            .map_err(Into::into)
            .and_then(|_| e.export(&Cx { src, out: &dir, names: &names, opts }));
        match res {
            Ok(summary) => {
                println!("{name}: {summary}");
                // An exporter with nothing to write leaves no folder behind.
                let _ = fs::remove_dir(&dir);
            }
            Err(e) => {
                eprintln!("{name}: FAIL {e:#}");
                let _ = fs::remove_dir_all(&dir);
                failed += 1;
            }
        }
    }
    // ponytail: an index error is printed but does not fail the run, because the exports it would
    // list are already complete on disk. Ceiling: exit 0 can hide a stale index. Upgrade: count it in `failed`.
    if let Err(e) = index::write_index(out) {
        eprintln!("index: FAIL {e:#}");
    }
    println!("done -> {}", out.display());
    if failed > 0 {
        bail!("{failed} data type(s) failed");
    }
    Ok(())
}

/// Decimal units, like Finder. Below GB the units are small enough that decimals are noise.
fn human(bytes: u64) -> String {
    let units = ["B", "kB", "MB", "GB", "TB"];
    let i = (0..units.len()).rev().find(|&i| bytes >= 1000u64.pow(i as u32)).unwrap_or(0);
    match i < 3 {
        true => format!("{} {}", bytes / 1000u64.pow(i as u32), units[i]),
        false => format!("{:.1} {}", bytes as f64 / 1000f64.powi(i as i32), units[i]),
    }
}

/// One path component from untrusted text: no separators, no control characters, never `.` or `..`.
pub fn safe_name(s: &str) -> String {
    let mut s: String = s.chars().map(|c| if c == '/' || c == ':' || c.is_control() { '_' } else { c }).collect();
    if matches!(s.as_str(), "" | "." | "..") {
        return "_".into();
    }
    // 100 bytes keeps a name well under the 255-byte limit once a suffix is added.
    let mut n = s.len().min(100);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    s.truncate(n);
    s
}

/// Missing and failed file copies, counted the same way by every exporter.
#[derive(Default)]
pub struct Copies {
    pub missing: usize,
    pub failed: usize,
    full: bool,
}

impl Copies {
    /// Copy DOMAIN/PATH `name` to `dest`. No name, or no bytes in the source, counts as missing.
    /// A read or decrypt error counts as failed and prints `what` with the error kind only:
    /// the error text can hold a path. The run goes on either way, unless the disk is full:
    /// then no more copies are tried, and `check` stops the export.
    pub fn copy(&mut self, src: &Source, name: Option<&str>, dest: &Path, what: impl Display) -> bool {
        if self.full {
            self.failed += 1;
            return false;
        }
        match name.map(|n| src.copy_to(n, dest)) {
            Some(Ok(true)) => true,
            Some(Err(e)) => {
                let io = e.root_cause().downcast_ref::<std::io::Error>();
                self.full = io.is_some_and(disk_full);
                let kind = io.map(|e| format!("{:?}", e.kind()));
                eprintln!("{what}: {}", kind.as_deref().unwrap_or("cannot read or decrypt"));
                self.failed += 1;
                false
            }
            _ => {
                self.missing += 1;
                false
            }
        }
    }

    /// Err once a copy found the disk full. A half export is of no use, and `run` removes its folder.
    pub fn check(&self) -> Result<()> {
        if self.full {
            bail!("the disk is full");
        }
        Ok(())
    }
}

/// True when the error means no space is left on the disk or under the user's quota.
fn disk_full(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::StorageFull || matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
}

/// One plain path component from an untrusted database: not empty, `.` or `..`, and no `/`.
pub fn plain(s: &str) -> bool {
    !matches!(s, "" | "." | "..") && !s.contains('/')
}

/// Plaintext: owner only, and never over an existing file.
pub fn write(path: &Path, s: &str) -> Result<fs::File> {
    fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    f.write_all(s.as_bytes())?;
    Ok(f)
}

/// Writes `{"version": 1, ...body}` pretty-printed with a final newline.
pub fn write_json(path: &Path, body: &impl Serialize) -> Result<()> {
    #[derive(Serialize)]
    struct Versioned<'a, T> {
        version: u32,
        #[serde(flatten)]
        body: &'a T,
    }
    let mut s = serde_json::to_string_pretty(&Versioned { version: 1, body })?;
    s.push('\n');
    write(path, &s)?;
    Ok(())
}

/// RFC 3339 in local time with offset, to the second. None stays None (JSON null).
pub fn rfc3339(d: Option<DateTime<Utc>>) -> Option<String> {
    d.map(|d| d.with_timezone(&Local).to_rfc3339_opts(SecondsFormat::Secs, false))
}

/// A path component as a relative URL. `safe_name` already removed `/`; these are the characters
/// that would end the URL or the attribute early. Encoding them also leaves auto-escape nothing to do.
pub fn href(name: &str) -> String {
    let mut s = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            '%' | '#' | '?' | '"' | '\'' | '<' | '>' | '&' => s.push_str(&format!("%{:02X}", c as u32)),
            _ => s.push(c),
        }
    }
    s
}

/// True when the database has every one of `tables`. Older iOS versions lack some.
pub fn has_tables(db: &rusqlite::Connection, tables: &[&str]) -> Result<bool> {
    let q = "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1";
    for t in tables {
        if db.query_row(q, [t], |r| r.get::<_, i64>(0))? == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A SQLite number as f64. Core Data stores dates as REAL and flags as INTEGER.
pub fn num(v: &rusqlite::types::Value) -> Option<f64> {
    match v {
        rusqlite::types::Value::Integer(i) => Some(*i as f64),
        rusqlite::types::Value::Real(f) => Some(*f),
        _ => None,
    }
}

/// Cocoa time: seconds since 2001-01-01 UTC. None when the value is not a date (NaN, or past chrono's range).
pub fn cocoa(secs: f64) -> Option<DateTime<Utc>> {
    let whole = secs.floor();
    if !secs.is_finite() || whole.abs() > 1e14 {
        return None;
    }
    DateTime::from_timestamp(978_307_200 + whole as i64, ((secs - whole) * 1e9) as u32)
}

/// One CSV line with its newline. A field with `,`, `"` or a line break is quoted, inner quotes doubled.
pub fn csv_row(fields: &[&str]) -> String {
    let quote = |f: &str| match f.contains([',', '"', '\n', '\r']) {
        true => format!("\"{}\"", f.replace('"', "\"\"")),
        false => f.to_string(),
    };
    fields.iter().map(|f| quote(f)).collect::<Vec<_>>().join(",") + "\n"
}

/// A CSV time cell: local time, to the second. None is an empty cell.
pub fn csv_time(d: Option<DateTime<Utc>>) -> String {
    d.map(|d| d.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
}

/// A CSV boolean cell.
pub fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// RFC 6350 and RFC 5545 TEXT escapes.
pub fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' | ';' | ',' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\r' => {}
            _ => out.push(c),
        }
    }
    out
}

/// Split a line at 75 octets, never inside a UTF-8 char. Continuations start with one space.
/// Every output line ends with CRLF.
pub fn fold(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + line.len() / 70 * 3 + 2);
    let mut width = 0;
    for c in line.chars() {
        if width + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out.push_str("\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_data_has_its_exporter() {
        for d in Data::value_variants() {
            let e = d.exporter();
            let cli = d.to_possible_value().unwrap();
            assert_eq!(e.name(), cli.get_name());
            assert!(e.reads().iter().any(|p| e.db().starts_with(p)), "{}: reads() must cover db()", e.name());
        }
    }

    #[test]
    fn json_has_version_first() {
        #[derive(serde::Serialize)]
        struct B {
            calls: Vec<u8>,
        }
        let dir = std::env::temp_dir().join(format!("ibt-json-{}", std::process::id()));
        let p = dir.join("x.json");
        write_json(&p, &B { calls: vec![1] }).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{\n  \"version\": 1,\n  \"calls\": [\n    1\n  ]\n}\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human(0), "0 B");
        assert_eq!(human(999), "999 B");
        assert_eq!(human(1_000), "1 kB");
        assert_eq!(human(140_000_000), "140 MB");
        assert_eq!(human(1_234_567_890), "1.2 GB");
        assert_eq!(human(76_000_000_000), "76.0 GB");
        assert_eq!(human(2_000_000_000_000), "2.0 TB");
    }

    #[test]
    fn safe_name_contains_paths() {
        assert_eq!(safe_name("../etc/passwd"), ".._etc_passwd");
        assert_eq!(safe_name(".."), "_");
        assert_eq!(safe_name("."), "_");
        assert_eq!(safe_name(""), "_");
        assert_eq!(safe_name("a\0b:c\td"), "a_b_c_d");
        assert!(safe_name(&"é".repeat(200)).len() <= 100);
    }

    #[test]
    fn fold_and_escape() {
        assert_eq!(escape_text("a,b;c\\d\ne"), "a\\,b\\;c\\\\d\\ne");
        let f = fold(&format!("NOTE:{}", "é".repeat(60)));
        assert!(f.split("\r\n").all(|l| l.len() <= 75));
        assert!(f.ends_with("\r\n"));
        // Unfolding gives the line back.
        assert_eq!(f.replace("\r\n ", "").trim_end(), format!("NOTE:{}", "é".repeat(60)));
        assert_eq!(fold("short"), "short\r\n");
    }

    #[test]
    fn csv_quoting() {
        assert_eq!(csv_row(&["a", "b c", ""]), "a,b c,\n");
        assert_eq!(csv_row(&["a,b"]), "\"a,b\"\n");
        assert_eq!(csv_row(&["say \"hi\""]), "\"say \"\"hi\"\"\"\n");
        assert_eq!(csv_row(&["x\ny", "z\rw"]), "\"x\ny\",\"z\rw\"\n");
    }

    #[test]
    fn cocoa_epoch() {
        assert_eq!(cocoa(0.0).unwrap().to_rfc3339(), "2001-01-01T00:00:00+00:00");
        assert_eq!(cocoa(86400.5).unwrap().to_rfc3339(), "2001-01-02T00:00:00.500+00:00");
        assert_eq!(cocoa(1e15), None);
        assert_eq!(cocoa(f64::NAN), None);
    }

    #[test]
    fn disk_full_errors() {
        use std::io::{Error, ErrorKind};
        assert!(disk_full(&Error::from_raw_os_error(libc::ENOSPC)));
        assert!(disk_full(&Error::from_raw_os_error(libc::EDQUOT)));
        assert!(disk_full(&Error::from(ErrorKind::StorageFull)));
        assert!(!disk_full(&Error::from(ErrorKind::NotFound)));
        assert!(!disk_full(&Error::from_raw_os_error(libc::EIO)));
    }
}
