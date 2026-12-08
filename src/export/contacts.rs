//! Contacts as one vCard 3.0 file, and a handle-to-name map for the message exporter.

use std::{collections::HashMap, io::Write as _, os::unix::fs::OpenOptionsExt, path::Path};

use anyhow::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::Connection;

use serde::Serialize;

use super::{Exporter, cocoa, escape_text, fold, write_json};
use crate::source::Source;

const DB: &str = "HomeDomain/Library/AddressBook/AddressBook.sqlitedb";
const IMAGES: &str = "HomeDomain/Library/AddressBook/AddressBookImages.sqlitedb";

/// Contact names by phone number or email, for the message exporter.
#[derive(Default)]
pub struct Names(HashMap<String, String>);

impl Names {
    /// The first name inserted for a handle wins.
    pub fn insert(&mut self, handle: &str, name: &str) {
        if let Some(k) = Self::key(handle) {
            self.0.entry(k).or_insert_with(|| name.to_string());
        }
    }

    pub fn get(&self, handle: &str) -> Option<&str> {
        self.0.get(&Self::key(handle)?).map(String::as_str)
    }

    /// Email: lowercased. Phone: its digits, last 10 only, so "+1 (555) 010-1234" matches "5550101234".
    /// ponytail: ignores the country code, so two numbers that differ only in it collide.
    fn key(handle: &str) -> Option<String> {
        if handle.contains('@') {
            return Some(handle.to_lowercase());
        }
        let digits: Vec<char> = handle.chars().filter(char::is_ascii_digit).collect();
        (!digits.is_empty()).then(|| digits[digits.len().saturating_sub(10)..].iter().collect())
    }
}

#[derive(Default)]
struct Person {
    id: i64,
    first: String,
    last: String,
    middle: String,
    prefix: String,
    suffix: String,
    org: String,
    dept: String,
    nick: String,
    note: String,
    bday: String,
    title: String,
}

impl Person {
    /// First Last, else the organization.
    fn display(&self) -> String {
        let n = [self.first.as_str(), self.last.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>();
        if n.is_empty() { self.org.clone() } else { n.join(" ") }
    }
}

/// One ABMultiValue row.
struct Multi {
    uid: i64,
    property: i64,
    /// The label with Apple's `_$!<` `>!$_` wrapper removed.
    label: Option<String>,
    value: Option<String>,
}

struct Book {
    people: Vec<Person>,
    /// By person id, in UID order.
    multi: HashMap<i64, Vec<Multi>>,
    /// Address parts by ABMultiValue UID: Street, City, State, ZIP, Country.
    parts: HashMap<i64, HashMap<String, String>>,
}

fn load(db: &Connection) -> Result<Book> {
    let mut people = vec![];
    let mut q = db.prepare(
        "SELECT ROWID, First, Last, Middle, Prefix, Suffix, Organization, Department, Nickname, Note,
                CAST(Birthday AS TEXT), JobTitle FROM ABPerson ORDER BY ROWID",
    )?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let t = |i| r.get::<_, Option<String>>(i).map(Option::unwrap_or_default);
        people.push(Person {
            id: r.get(0)?,
            first: t(1)?,
            last: t(2)?,
            middle: t(3)?,
            prefix: t(4)?,
            suffix: t(5)?,
            org: t(6)?,
            dept: t(7)?,
            nick: t(8)?,
            note: t(9)?,
            bday: t(10)?,
            title: t(11)?,
        });
    }
    let mut multi: HashMap<i64, Vec<Multi>> = HashMap::new();
    let mut q = db.prepare(
        "SELECT m.record_id, m.UID, m.property, l.value, m.value FROM ABMultiValue m
         LEFT JOIN ABMultiValueLabel l ON l.ROWID = m.label ORDER BY m.UID",
    )?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let label =
            r.get::<_, Option<String>>(3)?.map(|l| l.trim_start_matches("_$!<").trim_end_matches(">!$_").to_string());
        multi.entry(r.get(0)?).or_default().push(Multi {
            uid: r.get(1)?,
            property: r.get(2)?,
            label,
            value: r.get(4)?,
        });
    }
    let mut parts: HashMap<i64, HashMap<String, String>> = HashMap::new();
    let mut q = db.prepare(
        "SELECT e.parent_id, k.value, e.value FROM ABMultiValueEntry e
         JOIN ABMultiValueEntryKey k ON k.ROWID = e.key",
    )?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        if let (Some(k), Some(v)) = (r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?) {
            parts.entry(r.get(0)?).or_default().insert(k, v);
        }
    }
    Ok(Book { people, multi, parts })
}

/// None when the backup has no address book.
fn open(src: &Source) -> Result<Option<Book>> {
    match src.sqlite(DB)? {
        Some(p) => Ok(Some(load(&Connection::open(p)?)?)),
        None => Ok(None),
    }
}

/// Every phone number and email in the address book, with its owner's display name.
pub fn names(src: &Source) -> Result<Names> {
    let mut n = Names::default();
    let Some(book) = open(src)? else { return Ok(n) };
    for p in &book.people {
        let name = p.display();
        for m in book.multi.get(&p.id).into_iter().flatten().filter(|m| [3, 4].contains(&m.property)) {
            if let (false, Some(v)) = (name.is_empty(), &m.value) {
                n.insert(v, &name);
            }
        }
    }
    Ok(n)
}

/// ABFullSizeImage, else ABThumbnailImage, by person id.
fn photos(src: &Source) -> Result<HashMap<i64, Vec<u8>>> {
    let mut out = HashMap::new();
    let Some(path) = src.sqlite(IMAGES)? else { return Ok(out) };
    let db = Connection::open(path)?;
    // The thumbnail goes in first so the full-size image replaces it.
    for table in ["ABThumbnailImage", "ABFullSizeImage"] {
        let found: i64 = db.query_row("SELECT count(*) FROM sqlite_master WHERE name = ?1", [table], |r| r.get(0))?;
        if found == 0 {
            continue;
        }
        let mut q = db.prepare(&format!("SELECT record_id, data FROM {table} WHERE length(data) > 0"))?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            out.insert(r.get(0)?, r.get(1)?);
        }
    }
    Ok(out)
}

/// A vCard parameter value: quoted when it holds a character that would end it.
fn param(label: &str) -> String {
    let l = label.replace('"', "'");
    if l.contains([',', ';', ':']) { format!("\"{l}\"") } else { l }
}

pub struct Contacts;

impl Exporter for Contacts {
    fn name(&self) -> &'static str {
        "contacts"
    }

    fn db(&self) -> &'static str {
        DB
    }

    fn reads(&self) -> &'static [&'static str] {
        &[DB, IMAGES]
    }

    fn export(&self, src: &Source, out: &Path, names: &Names) -> Result<String> {
        export(src, out, names)
    }
}

#[derive(Serialize)]
struct Labeled {
    label: String,
    value: String,
}

#[derive(Serialize)]
struct Address {
    label: String,
    street: String,
    city: String,
    state: String,
    zip: String,
    country: String,
}

#[derive(Serialize)]
struct Contact {
    display_name: String,
    first: String,
    last: String,
    middle: String,
    prefix: String,
    suffix: String,
    organization: String,
    department: String,
    title: String,
    nickname: String,
    note: String,
    birthday: Option<String>,
    phones: Vec<Labeled>,
    emails: Vec<Labeled>,
    urls: Vec<Labeled>,
    addresses: Vec<Address>,
    photo_jpeg_base64: Option<String>,
}

#[derive(Serialize)]
struct ContactsFile {
    contacts: Vec<Contact>,
}

fn record(p: &Person, book: &Book, photos: &HashMap<i64, Vec<u8>>) -> Contact {
    let mut c = Contact {
        display_name: p.display(),
        first: p.first.clone(),
        last: p.last.clone(),
        middle: p.middle.clone(),
        prefix: p.prefix.clone(),
        suffix: p.suffix.clone(),
        organization: p.org.clone(),
        department: p.dept.clone(),
        title: p.title.clone(),
        nickname: p.nick.clone(),
        note: p.note.clone(),
        birthday: p.bday.parse().ok().and_then(cocoa).map(|d| d.format("%Y-%m-%d").to_string()),
        phones: vec![],
        emails: vec![],
        urls: vec![],
        addresses: vec![],
        photo_jpeg_base64: photos.get(&p.id).map(|img| STANDARD.encode(img)),
    };
    for m in book.multi.get(&p.id).into_iter().flatten() {
        let label = m.label.clone().unwrap_or_default();
        let part = |k: &str| m.uid_part(book, k).to_string();
        match (m.property, &m.value) {
            (3, Some(v)) => c.phones.push(Labeled { label, value: v.clone() }),
            (4, Some(v)) => c.emails.push(Labeled { label, value: v.clone() }),
            (22, Some(v)) => c.urls.push(Labeled { label, value: v.clone() }),
            (5, _) => c.addresses.push(Address {
                label,
                street: part("Street"),
                city: part("City"),
                state: part("State"),
                zip: part("ZIP"),
                country: part("Country"),
            }),
            // ponytail: other properties (related names, IM, dates) are not exported. Add a match arm each.
            _ => {}
        }
    }
    c
}

/// One vCard. It reads the book, not the record, so properties keep their ABMultiValue order.
fn vcard(p: &Person, book: &Book, photos: &HashMap<i64, Vec<u8>>) -> String {
    let mut vcf = String::new();
    let mut line = |l: String| vcf.push_str(&fold(&l));
    let t = escape_text;
    line("BEGIN:VCARD".into());
    line("VERSION:3.0".into());
    line(format!("N:{};{};{};{};{}", t(&p.last), t(&p.first), t(&p.middle), t(&p.prefix), t(&p.suffix)));
    line(format!("FN:{}", t(&p.display())));
    if !p.org.is_empty() || !p.dept.is_empty() {
        line(format!("ORG:{};{}", t(&p.org), t(&p.dept)));
    }
    for (key, v) in [("TITLE", &p.title), ("NICKNAME", &p.nick), ("NOTE", &p.note)] {
        if !v.is_empty() {
            line(format!("{key}:{}", t(v)));
        }
    }
    if let Some(d) = p.bday.parse().ok().and_then(cocoa) {
        line(format!("BDAY:{}", d.format("%Y-%m-%d")));
    }
    for m in book.multi.get(&p.id).into_iter().flatten() {
        let ty =
            m.label.as_deref().filter(|l| !l.is_empty()).map(|l| format!(";TYPE={}", param(l))).unwrap_or_default();
        match (m.property, &m.value) {
            (3, Some(v)) => line(format!("TEL{ty}:{}", t(v))),
            (4, Some(v)) => line(format!("EMAIL{ty}:{}", t(v))),
            // A URL is a URI, not TEXT: escaping would corrupt a comma in it.
            (22, Some(v)) => line(format!("URL{ty}:{}", v.replace(['\r', '\n'], ""))),
            (5, _) => {
                let part = |k: &str| t(m.uid_part(book, k));
                // PO box;extended;street;city;region;postal code;country
                line(format!(
                    "ADR{ty}:;;{};{};{};{};{}",
                    part("Street"),
                    part("City"),
                    part("State"),
                    part("ZIP"),
                    part("Country")
                ));
            }
            _ => {}
        }
    }
    if let Some(img) = photos.get(&p.id) {
        // ponytail: the type is always JPEG; iOS stores JPEG here, but nothing checks the bytes.
        line(format!("PHOTO;ENCODING=b;TYPE=JPEG:{}", STANDARD.encode(img)));
    }
    line("END:VCARD".into());
    vcf
}

fn export(src: &Source, out: &Path, _names: &Names) -> Result<String> {
    let Some(book) = open(src)? else { return Ok("not in this backup".into()) };
    let photos = photos(src)?;
    let vcf: String = book.people.iter().map(|p| vcard(p, &book, &photos)).collect();
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(out.join("contacts.vcf"))?;
    f.write_all(vcf.as_bytes())?;
    let contacts = book.people.iter().map(|p| record(p, &book, &photos)).collect();
    write_json(&out.join("contacts.json"), &ContactsFile { contacts })?;
    Ok(format!("{} contacts", book.people.len()))
}

impl Multi {
    /// One part of an address, or "".
    fn uid_part<'a>(&self, book: &'a Book, key: &str) -> &'a str {
        book.parts.get(&self.uid).and_then(|p| p.get(key)).map_or("", String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_formats() {
        let mut n = Names::default();
        n.insert("+1 (555) 010-1234", "Alice");
        n.insert("Bob@Example.com", "Bob");
        assert_eq!(n.get("5550101234"), Some("Alice"));
        assert_eq!(n.get("+15550101234"), Some("Alice"));
        assert_eq!(n.get("bob@example.com"), Some("Bob"));
        assert_eq!(n.get("5550109999"), None);
        assert_eq!(n.get(""), None);
    }
}
