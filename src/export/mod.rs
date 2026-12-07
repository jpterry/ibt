//! `ibt export`: app data as files you can open anywhere. One folder per data type under OUT.

use std::{fmt::Display, fs, io::Write as _, os::unix::fs::OpenOptionsExt, path::Path};

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use clap::ValueEnum;

use crate::source::Source;
pub use contacts::Names;

pub mod calendar;
pub mod calls;
pub mod contacts;
pub mod messages;
pub mod notes;
mod notes_table;
pub mod voicemail;

/// What `export` can write. Variant order is run order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum Data {
    Contacts,
    #[value(alias = "sms")]
    Messages,
    Calendar,
    Calls,
    Voicemail,
    Notes,
}

impl Data {
    /// The CLI value, and the folder name under OUT.
    pub fn name(&self) -> String {
        self.to_possible_value().expect("no skipped variants").get_name().to_string()
    }

    /// The database's DOMAIN/PATH in the backup.
    pub fn db(&self) -> &'static str {
        match self {
            Data::Contacts => "HomeDomain/Library/AddressBook/AddressBook.sqlitedb",
            Data::Messages => "HomeDomain/Library/SMS/sms.db",
            Data::Calendar => "HomeDomain/Library/Calendar/Calendar.sqlitedb",
            Data::Calls => "HomeDomain/Library/CallHistoryDB/CallHistory.storedata",
            Data::Voicemail => "HomeDomain/Library/Voicemail/voicemail.db",
            Data::Notes => "AppDomainGroup-group.com.apple.notes/NoteStore.sqlite",
        }
    }

    fn export(&self, src: &Source, out: &Path, names: &Names) -> Result<String> {
        match self {
            Data::Contacts => contacts::export(src, out, names),
            Data::Messages => messages::export(src, out, names),
            Data::Calendar => calendar::export(src, out, names),
            Data::Calls => calls::export(src, out, names),
            Data::Voicemail => voicemail::export(src, out, names),
            Data::Notes => notes::export(src, out, names),
        }
    }
}

/// Write each selected data type to OUT/<data>. One that fails does not stop the others.
pub fn run(src: &Source, data: &[Data], out: &Path) -> Result<()> {
    let mut sel = if data.is_empty() { Data::value_variants().to_vec() } else { data.to_vec() };
    sel.sort();
    sel.dedup();
    // Decide from the manifest alone, so a backup with nothing to export is refused before any decrypt or write.
    let has = |d: &Data| src.entries().iter().any(|e| e.kind == "file" && format!("{}/{}", e.domain, e.path) == d.db());
    if !sel.iter().any(has) {
        let names: Vec<_> = sel.iter().map(Data::name).collect();
        bail!("nothing to export: this backup has no {}", names.join(", "));
    }
    let names = contacts::names(src).unwrap_or_else(|e| {
        eprintln!("contact names: {e:#}");
        Names::default()
    });
    let mut failed = 0;
    for d in sel {
        let (name, dir) = (d.name(), out.join(d.name()));
        if !has(&d) {
            println!("{name}: not in this backup");
            continue;
        }
        if dir.exists() {
            eprintln!("{name}: FAIL {} exists", dir.display());
            failed += 1;
            continue;
        }
        let res = fs::create_dir_all(&dir).map_err(Into::into).and_then(|_| d.export(src, &dir, &names));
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
    println!("done -> {}", out.display());
    if failed > 0 {
        bail!("{failed} data type(s) failed");
    }
    Ok(())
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
}

impl Copies {
    /// Copy DOMAIN/PATH `name` to `dest`. No name, or no bytes in the source, counts as missing.
    /// A read or decrypt error counts as failed and prints `what` with the error kind only:
    /// the error text can hold a path. The run goes on either way.
    pub fn copy(&mut self, src: &Source, name: Option<&str>, dest: &Path, what: impl Display) -> bool {
        match name.map(|n| src.copy_to(n, dest)) {
            Some(Ok(true)) => true,
            Some(Err(e)) => {
                let kind = e.root_cause().downcast_ref::<std::io::Error>().map(|e| format!("{:?}", e.kind()));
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
}

/// Plaintext: owner only, and never over an existing file.
pub fn write(path: &Path, s: &str) -> Result<fs::File> {
    fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    f.write_all(s.as_bytes())?;
    Ok(f)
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

/// Cocoa time: seconds since 2001-01-01 UTC. None when the value is not a date (NaN, or past chrono's range).
pub fn cocoa(secs: f64) -> Option<DateTime<Utc>> {
    let whole = secs.floor();
    if !secs.is_finite() || whole.abs() > 1e14 {
        return None;
    }
    DateTime::from_timestamp(978_307_200 + whole as i64, ((secs - whole) * 1e9) as u32)
}

/// One CSV line, no newline. A field with `,`, `"` or a line break is quoted, inner quotes doubled.
pub fn csv_row(fields: &[&str]) -> String {
    let quote = |f: &str| match f.contains([',', '"', '\n', '\r']) {
        true => format!("\"{}\"", f.replace('"', "\"\"")),
        false => f.to_string(),
    };
    fields.iter().map(|f| quote(f)).collect::<Vec<_>>().join(",")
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
        assert_eq!(csv_row(&["a", "b c", ""]), "a,b c,");
        assert_eq!(csv_row(&["a,b"]), "\"a,b\"");
        assert_eq!(csv_row(&["say \"hi\""]), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_row(&["x\ny", "z\rw"]), "\"x\ny\",\"z\rw\"");
    }

    #[test]
    fn cocoa_epoch() {
        assert_eq!(cocoa(0.0).unwrap().to_rfc3339(), "2001-01-01T00:00:00+00:00");
        assert_eq!(cocoa(86400.5).unwrap().to_rfc3339(), "2001-01-02T00:00:00.500+00:00");
        assert_eq!(cocoa(1e15), None);
        assert_eq!(cocoa(f64::NAN), None);
    }
}
