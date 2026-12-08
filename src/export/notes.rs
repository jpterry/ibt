//! Notes as HTML: one page per note, in one folder per Notes folder, with its attachments beside it.

use std::{collections::HashMap, io::Read as _, mem, path::Path, time::SystemTime};

use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use flate2::read::GzDecoder;
use minijinja::{Environment, HtmlEscape, context};
use rusqlite::Connection;
use serde::Serialize;

use super::{Copies, Exporter, Names, cocoa, href, notes_table::table_html, rfc3339, safe_name, write, write_json};
use crate::source::{Entry, Source};

const DOMAIN: &str = "AppDomainGroup-group.com.apple.notes";

/// The first of `names` that is a column in `cols`. Column names change between iOS versions.
fn pick<'a>(cols: &[String], names: &[&'a str]) -> Option<&'a str> {
    names.iter().copied().find(|n| cols.iter().any(|c| c == n))
}

/// A varint at `*pos`. None when it runs past the end or is longer than 10 bytes.
fn varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..70).step_by(7) {
        let b = *buf.get(*pos)?;
        *pos += 1;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// One protobuf field value, by wire type.
#[derive(Debug, PartialEq)]
pub(super) enum Field<'a> {
    Varint(u64),
    Fixed64,
    Bytes(&'a [u8]),
    Fixed32(u32),
}

/// Every field of a protobuf message in order, repeated fields included.
/// The walk ends at the first field that is cut short or has an unknown wire type.
pub(super) fn fields(buf: &[u8]) -> impl Iterator<Item = (u32, Field<'_>)> {
    let mut pos = 0;
    let take = move |pos: &mut usize, n: usize| {
        let end = pos.checked_add(n)?;
        let s = buf.get(*pos..end)?;
        *pos = end;
        Some(s)
    };
    std::iter::from_fn(move || {
        if pos >= buf.len() {
            return None;
        }
        let tag = varint(buf, &mut pos)?;
        let f = match tag & 7 {
            0 => Field::Varint(varint(buf, &mut pos)?),
            1 => take(&mut pos, 8).map(|_| Field::Fixed64)?,
            2 => {
                let len = usize::try_from(varint(buf, &mut pos)?).ok()?;
                Field::Bytes(take(&mut pos, len)?)
            }
            5 => Field::Fixed32(u32::from_le_bytes(take(&mut pos, 4)?.try_into().ok()?)),
            _ => return None,
        };
        Some((u32::try_from(tag >> 3).ok()?, f))
    })
    // A failed read leaves `pos` mid-field: never read on from there.
    .fuse()
}

/// The body of the first length-delimited field `num`. None if it is absent or the message is cut short first.
pub(super) fn field(buf: &[u8], num: u32) -> Option<&[u8]> {
    fields(buf).find_map(|(n, f)| match f {
        Field::Bytes(b) if n == num => Some(b),
        _ => None,
    })
}

fn gunzip(b: &[u8]) -> Option<Vec<u8>> {
    let mut raw = Vec::new();
    // The cap stops a small file that inflates without end.
    GzDecoder::new(b).take(1 << 28).read_to_end(&mut raw).ok()?;
    Some(raw)
}

/// An attachment's place in a run: `attachment_identifier` and `type_uti`.
#[derive(Clone, Debug, Default, PartialEq)]
struct Attach {
    id: String,
    uti: String,
}

/// One AttributeRun. `style` is None for a plain paragraph (proto default -1).
#[derive(Clone, Debug, Default)]
struct Run {
    len: usize,
    style: Option<i64>,
    align: u64,
    indent: u64,
    done: Option<bool>,
    quote: bool,
    weight: u64,
    underline: bool,
    strike: bool,
    sup: i64,
    link: Option<String>,
    color: Option<(u8, u8, u8)>,
    attachment: Option<Attach>,
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

// ponytail: `font` (3) and `emphasis_style` (14, highlight) are not read. Upgrade path: map them to CSS here.
fn run(buf: &[u8]) -> Run {
    let mut r = Run::default();
    for (n, f) in fields(buf) {
        match (n, f) {
            (1, Field::Varint(v)) => r.len = usize::try_from(v).unwrap_or(usize::MAX),
            (2, Field::Bytes(b)) => paragraph(b, &mut r),
            (5, Field::Varint(v)) => r.weight = v,
            (6, Field::Varint(v)) => r.underline = v != 0,
            (7, Field::Varint(v)) => r.strike = v != 0,
            // An int32: a negative value is a sign-extended 64-bit varint.
            (8, Field::Varint(v)) => r.sup = v as i64,
            (9, Field::Bytes(b)) => r.link = Some(text(b)),
            (10, Field::Bytes(b)) => r.color = Some(color(b)),
            (12, Field::Bytes(b)) => {
                let get = |n| field(b, n).map(text).unwrap_or_default();
                r.attachment = Some(Attach { id: get(1), uti: get(2) });
            }
            _ => {}
        }
    }
    r
}

fn paragraph(buf: &[u8], r: &mut Run) {
    for (n, f) in fields(buf) {
        match (n, f) {
            (1, Field::Varint(v)) => r.style = Some(v as i64).filter(|&s| s >= 0),
            (2, Field::Varint(v)) => r.align = v,
            (4, Field::Varint(v)) => r.indent = v,
            (5, Field::Bytes(b)) => {
                let done = fields(b).any(|(n, f)| n == 2 && f == Field::Varint(1));
                r.done = Some(done);
            }
            (8, Field::Varint(v)) => r.quote = v != 0,
            _ => {}
        }
    }
}

/// Float red (1), green (2), blue (3) from 0 to 1. Alpha is left out.
fn color(buf: &[u8]) -> (u8, u8, u8) {
    let mut c = (0, 0, 0);
    for (n, f) in fields(buf) {
        let Field::Fixed32(v) = f else { continue };
        // NaN casts to 0.
        let x = (f32::from_bits(v).clamp(0.0, 1.0) * 255.0).round() as u8;
        match n {
            1 => c.0 = x,
            2 => c.1 = x,
            3 => c.2 = x,
            _ => {}
        }
    }
    c
}

/// The note's text and attribute runs. `ZDATA` is gzip of NoteStoreProto: document (2) > note (3),
/// which holds the text (2) and the runs (5).
fn decode(gzipped: &[u8]) -> Option<(String, Vec<Run>)> {
    let raw = gunzip(gzipped)?;
    let note = field(field(&raw, 2)?, 3)?;
    let text = String::from_utf8(field(note, 2)?.to_vec()).ok()?;
    let runs = fields(note)
        .filter_map(|(n, f)| match f {
            Field::Bytes(b) if n == 5 => Some(run(b)),
            _ => None,
        })
        .collect();
    Some((text, runs))
}

pub(super) fn esc(s: &str) -> String {
    HtmlEscape(s).to_string()
}

/// True for the URL schemes a page may link to. Others (javascript:, file:) stay text.
pub(super) fn safe_url(url: &str) -> bool {
    url.split_once(':')
        .is_some_and(|(s, _)| ["http", "https", "mailto", "tel"].iter().any(|k| s.eq_ignore_ascii_case(k)))
}

/// One run's text as inline HTML. Each U+FFFC is the run's attachment, drawn by `attach`.
fn inline(t: &str, r: &Run, attach: &mut dyn FnMut(Option<&Attach>) -> String) -> String {
    let mut s = String::new();
    for (i, part) in t.split('\u{FFFC}').enumerate() {
        if i > 0 {
            s.push_str(&attach(r.attachment.as_ref()));
        }
        s.push_str(&esc(part));
    }
    if s.is_empty() {
        return s;
    }
    let mut wrap = |open: &str, tag: &str| s = format!("<{tag}{open}>{s}</{tag}>");
    if let Some((red, green, blue)) = r.color {
        wrap(&format!(" style=\"color:rgb({red},{green},{blue})\""), "span");
    }
    match r.sup.signum() {
        1 => wrap("", "sup"),
        -1 => wrap("", "sub"),
        _ => {}
    }
    if r.strike {
        wrap("", "s");
    }
    if r.underline {
        wrap("", "u");
    }
    if matches!(r.weight, 2 | 3) {
        wrap("", "i");
    }
    if matches!(r.weight, 1 | 3) {
        wrap("", "b");
    }
    if let Some(url) = r.link.as_deref().filter(|u| safe_url(u)) {
        wrap(&format!(" href=\"{}\"", esc(url)), "a");
    }
    s
}

/// The paragraph's `style` attribute: alignment and indent.
// ponytail: indent is a margin, not nested lists. Upgrade path: open a nested ul/ol per indent level.
fn attrs(p: &Run) -> String {
    let mut css = vec![];
    match p.align {
        1 => css.push("text-align:center".to_string()),
        2 => css.push("text-align:right".into()),
        3 => css.push("text-align:justify".into()),
        _ => {}
    }
    if p.indent > 0 {
        css.push(format!("margin-left:{}em", p.indent as f64 * 1.5));
    }
    if css.is_empty() { String::new() } else { format!(" style=\"{}\"", css.join(";")) }
}

/// The note body as HTML. Run lengths count UTF-16 units. A line takes its paragraph style from
/// the run that holds its line break. Lines of one list type, or of monospaced text, share one block.
// ponytail: a block quote wraps plain lines and headings only; quoted list items show as plain items.
fn render(text: &str, runs: &[Run], attach: &mut dyn FnMut(Option<&Attach>) -> String) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    // Text past the last run is plain.
    let rest = Run { len: usize::MAX, ..Run::default() };
    let mut lines: Vec<(Vec<(String, &Run)>, &Run)> = vec![];
    let (mut cur, mut style) = (vec![], None);
    let mut pos = 0usize;
    for r in runs.iter().chain([&rest]) {
        let end = pos.saturating_add(r.len).min(units.len());
        let piece = String::from_utf16_lossy(units.get(pos..end).unwrap_or_default());
        pos = end;
        for chunk in piece.split_inclusive('\n') {
            let body = chunk.strip_suffix('\n');
            cur.push((body.unwrap_or(chunk).to_string(), r));
            style = Some(r);
            if body.is_some() {
                lines.push((mem::take(&mut cur), r));
                style = None;
            }
        }
    }
    if let Some(r) = style {
        lines.push((cur, r));
    }

    let mut out = String::new();
    let mut open: Option<&str> = None;
    for (segs, p) in &lines {
        let html: String = segs.iter().map(|(t, r)| inline(t, r, attach)).collect();
        let (block, tag) = match p.style {
            Some(0) => (None, "h1"),
            Some(1) => (None, "h2"),
            Some(2) => (None, "h3"),
            Some(4) => (Some("pre"), ""),
            Some(100 | 101) => (Some("ul"), "li"),
            Some(102) => (Some("ol"), "li"),
            Some(103) => (Some("ul class=\"checklist\""), "li"),
            _ => (None, "p"),
        };
        if open != block {
            if let Some(b) = open {
                out.push_str(&format!("</{}>", b.split(' ').next().unwrap_or(b)));
            }
            match block {
                Some("pre") => out.push_str(&format!("<pre{}>", attrs(p))),
                Some(b) => out.push_str(&format!("<{b}>")),
                None => {}
            }
            open = block;
        } else if block == Some("pre") {
            out.push('\n');
        }
        let body = match p.style {
            Some(103) => format!("{} {html}", if p.done == Some(true) { '☑' } else { '☐' }),
            _ if html.is_empty() && tag == "p" => "<br>".into(),
            _ => html,
        };
        match tag {
            "" => out.push_str(&body),
            "li" => out.push_str(&format!("<li{}>{body}</li>", attrs(p))),
            _ if p.quote => out.push_str(&format!("<blockquote><{tag}{a}>{body}</{tag}></blockquote>", a = attrs(p))),
            _ => out.push_str(&format!("<{tag}{a}>{body}</{tag}>", a = attrs(p))),
        }
    }
    if let Some(b) = open {
        out.push_str(&format!("</{}>", b.split(' ').next().unwrap_or(b)));
    }
    out
}

/// A note's attachment row: UTI, media UUID and file name, URL, the text of an inline attachment,
/// and a table's gzipped CRDT data.
struct Row {
    uti: Option<String>,
    media: Option<String>,
    filename: Option<String>,
    url: Option<String>,
    alt: Option<String>,
    table: Option<Vec<u8>>,
}

// ponytail: UTIs are matched from short lists, not by UTI conformance. Upgrade path: more names here.
const IMAGES: &[&str] =
    &["public.image", "public.jpeg", "public.png", "public.heic", "public.heif", "public.tiff", "com.compuserve.gif"];
const AUDIO: &[&str] =
    &["public.audio", "public.mp3", "public.mpeg-4-audio", "com.apple.m4a-audio", "com.apple.coreaudio-format"];
const VIDEO: &[&str] = &["public.movie", "public.video", "public.mpeg-4", "com.apple.quicktime-movie"];
const PDFS: &[&str] = &["com.adobe.pdf", "com.apple.paper.doc.scan", "com.apple.paper.doc.pdf"];
const DRAWINGS: &[&str] = &["com.apple.drawing", "com.apple.drawing.2", "com.apple.paper"];

/// Draws attachments for one note and copies their files into its `attachments` folder.
struct Attacher<'a, 'b> {
    src: &'a Source<'b>,
    /// Files in the notes domain, in source order. A backup and its extract folder list them alike.
    // ponytail: a linear scan per attachment. Upgrade path: index by media UUID if notes with many attachments are slow.
    files: Vec<&'a Entry>,
    rows: HashMap<String, Row>,
    copies: Copies,
    count: usize,
    /// The attachments drawn since the last take, in note order.
    drawn: Vec<Attachment>,
}

/// One attachment in `note.json`. `path` is set only when a file was copied.
#[derive(Serialize)]
struct Attachment {
    path: Option<String>,
    r#type: String,
    /// True when the summary counts it as missing or failed.
    missing: bool,
}

impl Attacher<'_, '_> {
    /// The first notes file whose path matches. Found by name, so the account and generation
    /// folders, which vary by iOS version, need no columns.
    fn find(&self, ok: impl Fn(&str) -> bool) -> Option<&Entry> {
        self.files.iter().copied().find(|e| ok(&e.path))
    }

    fn media(&self, row: &Row) -> Option<&Entry> {
        let (uuid, name) = (row.media.as_deref().filter(|s| !s.is_empty())?, row.filename.as_deref()?);
        let (dir, end) = (format!("/Media/{uuid}/"), format!("/{name}"));
        self.find(|p| p.contains(&dir) && p.ends_with(&end))
    }

    fn fallback(&self, under: &str, id: &str) -> Option<&Entry> {
        if id.is_empty() {
            return None;
        }
        self.find(|p| p.contains(under) && p.contains(id))
    }

    /// The HTML for the `n`th attachment of note `pk`, stored in `dir`. Records it in `drawn`.
    fn draw(&mut self, a: Option<&Attach>, n: usize, pk: i64, dir: &Path) -> String {
        let id = a.map_or("", |a| a.id.as_str());
        let uti = self.rows.get(id).and_then(|r| r.uti.as_deref()).or(a.map(|a| a.uti.as_str())).unwrap_or_default();
        let uti = uti.to_string();
        let lost = self.copies.missing + self.copies.failed;
        let (html, path) = self.html(id, &uti, n, pk, dir);
        let missing = self.copies.missing + self.copies.failed > lost;
        self.drawn.push(Attachment { path, r#type: uti, missing });
        html
    }

    /// The HTML, and the copied file's path when there is one.
    fn html(&mut self, id: &str, u: &str, n: usize, pk: i64, dir: &Path) -> (String, Option<String>) {
        let missing = format!("<span class=\"missing\">[missing: {}]</span>", esc(u));
        let Some(row) = self.rows.get(id) else {
            self.count += 1;
            self.copies.missing += 1;
            return (missing, None);
        };
        if u.starts_with("com.apple.notes.inlinetextattachment.") {
            return (esc(row.alt.as_deref().unwrap_or_default()), None);
        }
        if u == "com.apple.notes.table" {
            if let Some(html) = row.table.as_deref().and_then(gunzip).and_then(|raw| table_html(&raw)) {
                return (html, None);
            }
            // Not a file, but it is lost content: count it with the attachments that cannot be read.
            self.count += 1;
            self.copies.failed += 1;
            eprintln!("notes: note {pk} attachment {n}: table cannot be read");
            return ("[table]".into(), None);
        }
        if u == "public.url" {
            let url = row.url.as_deref().unwrap_or_default();
            let html = match safe_url(url) {
                true => format!("<a href=\"{0}\">{0}</a>", esc(url)),
                false => esc(url),
            };
            return (html, None);
        }
        let file = match u {
            _ if DRAWINGS.contains(&u) => self.fallback("/FallbackImages/", id),
            _ if PDFS.contains(&u) => self.media(row).or_else(|| self.fallback("/FallbackPDFs/", id)),
            _ => self.media(row),
        };
        let file = file.map(|e| {
            let name = Path::new(&e.path).file_name().map_or(String::new(), |s| s.to_string_lossy().into_owned());
            (format!("{}/{}", e.domain, e.path), name)
        });
        self.count += 1;
        let Some((from, name)) = file else {
            self.copies.missing += 1;
            // iOS often keeps a drawing only in iCloud, with no saved image: say so in plain words.
            let html = match DRAWINGS.contains(&u) {
                true => "<span class=\"missing\">[drawing not in backup]</span>".into(),
                false => missing,
            };
            return (html, None);
        };
        let local = format!("{n}-{}", safe_name(&name));
        if !self.copies.copy(
            self.src,
            Some(&from),
            &dir.join("attachments").join(&local),
            format_args!("notes: note {pk} attachment {n}"),
        ) {
            return (missing, None);
        }
        let h = href(&local);
        let html = match u {
            _ if DRAWINGS.contains(&u) => format!("<img src=\"attachments/{h}\" alt=\"drawing\">"),
            _ if IMAGES.contains(&u) => format!("<img src=\"attachments/{h}\" alt=\"{}\">", esc(&name)),
            _ if AUDIO.contains(&u) => format!("<audio controls src=\"attachments/{h}\"></audio>"),
            _ if VIDEO.contains(&u) => format!("<video controls src=\"attachments/{h}\"></video>"),
            _ => format!("<a href=\"attachments/{h}\">{}</a>", esc(&name)),
        };
        (html, Some(format!("attachments/{local}")))
    }
}

/// Attachment rows by identifier. Missing columns read as NULL.
fn rows(db: &Connection, cols: &[String]) -> Result<HashMap<String, Row>> {
    if pick(cols, &["ZIDENTIFIER"]).is_none() {
        return Ok(HashMap::new());
    }
    let col = |t: &str, c: &str| pick(cols, &[c]).map_or("NULL".into(), |c| format!("{t}.{c}"));
    // ZTYPEUTI1 when it is set, else ZTYPEUTI.
    let uti = format!("COALESCE({}, {})", col("a", "ZTYPEUTI1"), col("a", "ZTYPEUTI"));
    let media = match pick(cols, &["ZMEDIA"]) {
        Some(_) => "a.ZMEDIA",
        None => "NULL",
    };
    // Only tables: other attachments may hold large CRDT data that is not read.
    let table = pick(cols, &["ZMERGEABLEDATA1", "ZMERGEABLEDATA"])
        .map_or("NULL".into(), |c| format!("CASE WHEN {uti} = 'com.apple.notes.table' THEN a.{c} END"));
    let mut q = db.prepare(&format!(
        "SELECT a.ZIDENTIFIER, {uti}, m.ZIDENTIFIER, {filename}, {url}, {alt}, {table}
         FROM ZICCLOUDSYNCINGOBJECT a LEFT JOIN ZICCLOUDSYNCINGOBJECT m ON m.Z_PK = {media}
         WHERE a.ZIDENTIFIER IS NOT NULL",
        filename = col("m", "ZFILENAME"),
        url = col("a", "ZURLSTRING"),
        alt = col("a", "ZALTTEXT"),
    ))?;
    let mut out = HashMap::new();
    let mut found = q.query([])?;
    while let Some(r) = found.next()? {
        let s = |i| r.get::<_, Option<String>>(i).ok().flatten();
        let Some(id) = s(0) else { continue };
        let table = r.get::<_, Option<Vec<u8>>>(6).ok().flatten();
        out.entry(id).or_insert(Row { uti: s(1), media: s(2), filename: s(3), url: s(4), alt: s(5), table });
    }
    Ok(out)
}

/// One note in the index.
struct Listed {
    /// The folder's name, and its folder under OUT/notes.
    folder: (String, String),
    /// The note's folder under the Notes folder.
    dir: String,
    title: String,
    modified: Option<DateTime<Utc>>,
    pk: i64,
}

/// `note.json`.
#[derive(Serialize)]
struct Note<'a> {
    title: &'a str,
    folder: &'a str,
    modified: Option<String>,
    /// The decoded text without the attachment marks (U+FFFC).
    text: String,
    /// The body the page shows.
    html: String,
    attachments: Vec<Attachment>,
}

/// `notes/index.json`, in the `index.html` order.
#[derive(Serialize)]
struct Index<'a> {
    folders: Vec<Folder<'a>>,
}

#[derive(Serialize)]
struct Folder<'a> {
    name: &'a str,
    notes: Vec<Listing<'a>>,
}

#[derive(Serialize)]
struct Listing<'a> {
    title: &'a str,
    path: String,
    modified: Option<String>,
}

/// Local time, minutes precision.
fn local(t: Option<DateTime<Utc>>) -> String {
    t.map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

const DB: &str = "AppDomainGroup-group.com.apple.notes/NoteStore.sqlite";

pub struct Notes;

impl Exporter for Notes {
    fn name(&self) -> &'static str {
        "notes"
    }

    fn db(&self) -> &'static str {
        DB
    }

    fn reads(&self) -> &'static [&'static str] {
        &["AppDomainGroup-group.com.apple.notes/"]
    }

    fn export(&self, src: &Source, out: &Path, names: &Names) -> Result<String> {
        export(src, out, names)
    }
}

fn export(src: &Source, out: &Path, _names: &Names) -> Result<String> {
    // ponytail: only the iOS 9+ NoteStore. Older `notes.sqlite` (ZNOTE, HTML bodies) is not read.
    let Some(path) = src.sqlite(DB)? else { return Ok("not in this backup".into()) };
    let db = Connection::open(path)?;
    let cols: Vec<String> = db
        .prepare("PRAGMA table_info(ZICCLOUDSYNCINGOBJECT)")?
        .query_map([], |r| r.get(1))?
        .collect::<Result<_, _>>()?;
    let col = |names: &[&str]| pick(&cols, names).map_or("NULL".into(), |c| format!("n.{c}"));
    anyhow::ensure!(pick(&cols, &["ZNOTEDATA"]).is_some(), "unknown NoteStore schema: no ZNOTEDATA column");
    // Without both folder columns every note goes to "Notes".
    let (folder_title, folder_id) = match pick(&cols, &["ZTITLE2"]).zip(pick(&cols, &["ZFOLDER"])) {
        Some(_) => ("f.ZTITLE2", "n.ZFOLDER"),
        None => ("NULL", "NULL"),
    };
    let locked = pick(&cols, &["ZISPASSWORDPROTECTED"]).map_or("0".into(), |c| format!("n.{c}"));
    let mut att = Attacher {
        src,
        files: src.entries().iter().filter(|e| e.kind == "file" && e.domain == DOMAIN).collect(),
        rows: rows(&db, &cols)?,
        copies: Copies::default(),
        count: 0,
        drawn: vec![],
    };
    let mut env = Environment::new();
    env.add_template("note.html", include_str!("templates/note.html"))?;
    env.add_template("notes-index.html", include_str!("templates/notes-index.html"))?;
    let mut q = db.prepare(&format!(
        "SELECT n.Z_PK, {title}, COALESCE({modified}, {created}), {folder_title}, {locked}, d.ZDATA
         FROM ZICCLOUDSYNCINGOBJECT n
         LEFT JOIN ZICCLOUDSYNCINGOBJECT f ON f.Z_PK = {folder_id}
         LEFT JOIN ZICNOTEDATA d ON d.Z_PK = n.ZNOTEDATA
         WHERE n.ZNOTEDATA IS NOT NULL ORDER BY n.Z_PK",
        title = col(&["ZTITLE1", "ZTITLE"]),
        modified = col(&["ZMODIFICATIONDATE1", "ZMODIFICATIONDATE"]),
        created = col(&["ZCREATIONDATE3", "ZCREATIONDATE1", "ZCREATIONDATE"]),
    ))?;
    let mut rows = q.query([])?;
    let (mut listed, mut locked_n, mut unreadable) = (vec![], 0, 0);
    while let Some(r) = rows.next()? {
        let pk: i64 = r.get(0)?;
        let title: Option<String> = r.get(1).ok().flatten();
        let modified = r.get::<_, Option<f64>>(2).ok().flatten().and_then(cocoa);
        // A dangling folder id joins to no row, so it lands in "Notes" like a note with no folder.
        let folder = r.get::<_, Option<String>>(3).ok().flatten().unwrap_or_else(|| "Notes".into());
        if r.get::<_, Option<i64>>(4).ok().flatten() == Some(1) {
            locked_n += 1;
            continue;
        }
        let data: Option<Vec<u8>> = r.get(5).ok().flatten();
        let Some((text, runs)) = data.and_then(|d| decode(&d)) else {
            unreadable += 1;
            continue;
        };
        let title = title.unwrap_or_default();
        let (key, dir) = (safe_name(&folder), format!("{}-{pk}", safe_name(&title)));
        let note_dir = out.join(&key).join(&dir);
        let mut n = 0;
        let body = render(&text, &runs, &mut |a| {
            n += 1;
            att.draw(a, n, pk, &note_dir)
        });
        att.copies.check()?;
        let page = env.get_template("note.html")?.render(context! {
            title => &title, folder => &folder, modified => local(modified), body => &body,
        })?;
        let f = write(&note_dir.join("index.html"), &page)?;
        if let Some(t) = modified {
            f.set_times(std::fs::FileTimes::new().set_modified(SystemTime::from(t)))?;
        }
        let note = Note {
            title: &title,
            folder: &folder,
            modified: rfc3339(modified),
            text: text.replace('\u{FFFC}', ""),
            html: body,
            attachments: mem::take(&mut att.drawn),
        };
        write_json(&note_dir.join("note.json"), &note)?;
        listed.push(Listed { folder: (folder, key), dir, title, modified, pk });
    }
    // Folders by name, then notes newest modified first.
    listed.sort_by(|a, b| a.folder.1.cmp(&b.folder.1).then(b.modified.cmp(&a.modified)).then(a.pk.cmp(&b.pk)));
    let mut folders: Vec<(&(String, String), Vec<minijinja::Value>)> = vec![];
    let mut json: Vec<Folder> = vec![];
    for l in &listed {
        let note = context! {
            folder => href(&l.folder.1), dir => href(&l.dir), title => &l.title, modified => local(l.modified),
        };
        let entry = Listing {
            title: &l.title,
            path: format!("{}/{}/note.json", l.folder.1, l.dir),
            modified: rfc3339(l.modified),
        };
        match (folders.last_mut(), json.last_mut()) {
            (Some((f, notes)), Some(j)) if f.1 == l.folder.1 => {
                notes.push(note);
                j.notes.push(entry);
            }
            _ => {
                folders.push((&l.folder, vec![note]));
                json.push(Folder { name: &l.folder.0, notes: vec![entry] });
            }
        }
    }
    let folders: Vec<_> = folders.into_iter().map(|(f, notes)| context! { name => &f.0, notes => notes }).collect();
    write(&out.join("index.html"), &env.get_template("notes-index.html")?.render(context! { folders => folders })?)?;
    write_json(&out.join("index.json"), &Index { folders: json })?;
    Ok(format!(
        "{} notes, {} attachments ({} missing, {} failed), {locked_n} locked (skipped), {unreadable} unreadable (skipped)",
        listed.len(),
        att.count,
        att.copies.missing,
        att.copies.failed
    ))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    /// One length-delimited protobuf field.
    fn pb(field: u8, body: &[u8]) -> Vec<u8> {
        assert!(body.len() < 128);
        [&[field << 3 | 2, body.len() as u8], body].concat()
    }

    fn note_text(gzipped: &[u8]) -> Option<String> {
        decode(gzipped).map(|n| n.0)
    }

    fn gzip(raw: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(raw).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn note_text_reads_nested_field() {
        let raw = pb(2, &pb(3, &pb(2, "Plan\nstep 1".as_bytes())));
        assert_eq!(note_text(&gzip(&raw)).as_deref(), Some("Plan\nstep 1"));
        assert_eq!(note_text(b"not gzip"), None);
        // Valid protobuf without the path.
        assert_eq!(note_text(&gzip(&pb(1, b"x"))), None);
    }

    #[test]
    fn note_text_survives_broken_protobuf() {
        // Length runs past the end.
        assert_eq!(note_text(&gzip(&[2 << 3 | 2, 50, 1, 2])), None);
        // Varint that never ends, as a tag and as a length.
        assert_eq!(note_text(&gzip(&[0xff, 0xff])), None);
        assert_eq!(note_text(&gzip(&[2 << 3 | 2, 0xff, 0xff])), None);
        // A varint of 13 bytes would shift past 64 bits.
        assert_eq!(note_text(&gzip(&[[0xff; 12].as_slice(), &[1]].concat())), None);
        // Length that overflows usize arithmetic.
        let mut huge = vec![2 << 3 | 2];
        huge.extend([0xff; 9]);
        huge.push(0x01);
        assert_eq!(note_text(&gzip(&huge)), None);
        // Wrong wire type and a field before the wanted one are skipped, not misread.
        let raw = [&[1 << 3, 5][..], &[3 << 3 | 5, 0, 0, 0, 0], &pb(2, &pb(3, &pb(2, b"ok")))].concat();
        assert_eq!(note_text(&gzip(&raw)).as_deref(), Some("ok"));
        // Text that is not UTF-8.
        assert_eq!(note_text(&gzip(&pb(2, &pb(3, &pb(2, &[0xff, 0xfe]))))), None);
    }

    fn varint_field(field: u8, v: u64) -> Vec<u8> {
        let mut out = vec![field << 3];
        let mut v = v;
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
        out
    }

    #[test]
    fn fields_in_order_with_every_wire_type() {
        let buf = [
            varint_field(1, 300),
            vec![3 << 3 | 5, 0, 0, 0x80, 0x3f],
            vec![4 << 3 | 1, 1, 2, 3, 4, 5, 6, 7, 8],
            pb(5, b"a"),
            pb(5, b"b"),
        ]
        .concat();
        let got: Vec<_> = fields(&buf).collect();
        assert_eq!(
            got,
            [
                (1, Field::Varint(300)),
                (3, Field::Fixed32(1f32.to_bits())),
                (4, Field::Fixed64),
                (5, Field::Bytes(b"a")),
                (5, Field::Bytes(b"b")),
            ]
        );
        // Cut inside a fixed32, a fixed64 and a length: the fields before it, then nothing. No panic.
        for cut in [vec![3 << 3 | 5, 0, 0], vec![4 << 3 | 1, 1], vec![5 << 3 | 2, 9, 1]] {
            let buf = [pb(5, b"a"), cut].concat();
            let got: Vec<_> = fields(&buf).collect();
            assert_eq!(got, [(5, Field::Bytes(b"a"))]);
        }
        // A group wire type stops the walk.
        assert_eq!(fields(&[1 << 3 | 3, 0]).count(), 0);
    }

    fn run(len: usize) -> Run {
        Run { len, ..Run::default() }
    }

    fn html(text: &str, runs: &[Run]) -> String {
        render(text, runs, &mut |a| format!("[{}]", a.map_or("none", |a| &a.uti)))
    }

    #[test]
    fn inline_styles() {
        assert_eq!(html("hi", &[Run { weight: 3, ..run(2) }]), "<p><b><i>hi</i></b></p>");
        assert_eq!(
            html("a b", &[Run { weight: 1, ..run(1) }, run(1), Run { weight: 2, ..run(1) }]),
            "<p><b>a</b> <i>b</i></p>"
        );
        assert_eq!(html("u", &[Run { underline: true, ..run(1) }]), "<p><u>u</u></p>");
        assert_eq!(html("s", &[Run { strike: true, ..run(1) }]), "<p><s>s</s></p>");
        assert_eq!(html("x2", &[run(1), Run { sup: 1, ..run(1) }]), "<p>x<sup>2</sup></p>");
        assert_eq!(html("x2", &[run(1), Run { sup: -1, ..run(1) }]), "<p>x<sub>2</sub></p>");
        assert_eq!(
            html("red", &[Run { color: Some((255, 0, 10)), ..run(3) }]),
            "<p><span style=\"color:rgb(255,0,10)\">red</span></p>"
        );
        // Text past the last run is plain. Markup in the text is escaped.
        assert_eq!(html("<x>&\"", &[]), "<p>&lt;x&gt;&amp;&quot;</p>");
    }

    #[test]
    fn utf16_lengths() {
        // The emoji is two UTF-16 units: the bold run covers "a😀b".
        assert_eq!(html("a😀b c", &[Run { weight: 1, ..run(4) }]), "<p><b>a😀b</b> c</p>");
        // A run longer than the text stops at its end.
        assert_eq!(html("ab", &[Run { weight: 1, ..run(9) }]), "<p><b>ab</b></p>");
    }

    #[test]
    fn links_only_for_safe_schemes() {
        let link = |url: &str| html("x", &[Run { link: Some(url.into()), ..run(1) }]);
        assert_eq!(link("https://e.x/?a=1&b"), "<p><a href=\"https:&#x2f;&#x2f;e.x&#x2f;?a=1&amp;b\">x</a></p>");
        assert_eq!(link("HTTP://e.x"), "<p><a href=\"HTTP:&#x2f;&#x2f;e.x\">x</a></p>");
        assert_eq!(link("mailto:a@e.x"), "<p><a href=\"mailto:a@e.x\">x</a></p>");
        assert_eq!(link("tel:+15550100"), "<p><a href=\"tel:+15550100\">x</a></p>");
        assert_eq!(link("javascript:alert(1)"), "<p>x</p>");
        assert_eq!(link("file:///etc/passwd"), "<p>x</p>");
    }

    #[test]
    fn paragraph_styles() {
        let st = |s: i64, len: usize| Run { style: Some(s), ..run(len) };
        assert_eq!(html("T\nH\nS\nbody", &[st(0, 2), st(1, 2), st(2, 2)]), "<h1>T</h1><h2>H</h2><h3>S</h3><p>body</p>");
        assert_eq!(html("a\nb\n", &[st(102, 2), st(102, 2)]), "<ol><li>a</li><li>b</li></ol>");
        assert_eq!(html("a\nb", &[st(100, 2), st(101, 1)]), "<ul><li>a</li><li>b</li></ul>");
        let check = |done| Run { done: Some(done), ..st(103, 5) };
        assert_eq!(
            html("Milk\nEggs\n", &[check(true), check(false)]),
            "<ul class=\"checklist\"><li>☑ Milk</li><li>☐ Eggs</li></ul>"
        );
        // Lines of one style stay in one block; a new style closes it.
        assert_eq!(html("a\nb\nc", &[st(4, 2), st(4, 2), run(1)]), "<pre>a\nb</pre><p>c</p>");
        assert_eq!(html("a\nb", &[st(100, 2), st(102, 1)]), "<ul><li>a</li></ul><ol><li>b</li></ol>");
        assert_eq!(html("q", &[Run { quote: true, ..run(1) }]), "<blockquote><p>q</p></blockquote>");
        assert_eq!(html("c", &[Run { align: 1, ..run(1) }]), "<p style=\"text-align:center\">c</p>");
        assert_eq!(html("r", &[Run { align: 2, ..run(1) }]), "<p style=\"text-align:right\">r</p>");
        assert_eq!(html("j", &[Run { align: 3, ..run(1) }]), "<p style=\"text-align:justify\">j</p>");
        assert_eq!(html("i", &[Run { indent: 2, ..st(100, 1) }]), "<ul><li style=\"margin-left:3em\">i</li></ul>");
        // An empty line keeps its height.
        assert_eq!(html("a\n\nb", &[]), "<p>a</p><p><br></p><p>b</p>");
    }

    #[test]
    fn run_fields() {
        let f32f = |n: u8, v: f32| [&[n << 3 | 5][..], &v.to_le_bytes()].concat();
        let checklist = pb(5, &[pb(1, b"u"), varint_field(2, 1)].concat());
        let para =
            [varint_field(1, 103), varint_field(2, 1), varint_field(4, 2), checklist, varint_field(8, 1)].concat();
        let color = [f32f(1, 1.0), f32f(2, 0.5), f32f(3, 0.25), f32f(4, 1.0)].concat();
        let attach = [pb(1, b"ID"), pb(2, b"public.png")].concat();
        let buf = [
            varint_field(1, 3),
            pb(2, &para),
            pb(3, b"font"),
            varint_field(5, 3),
            varint_field(6, 1),
            varint_field(7, 1),
            // -1 as an int32: ten bytes, sign-extended.
            varint_field(8, u64::MAX),
            pb(9, b"https://e.x"),
            pb(10, &color),
            pb(12, &attach),
        ]
        .concat();
        let r = super::run(&buf);
        assert_eq!((r.len, r.style, r.align, r.indent, r.done, r.quote), (3, Some(103), 1, 2, Some(true), true));
        assert_eq!((r.weight, r.underline, r.strike, r.sup), (3, true, true, -1));
        assert_eq!(r.link.as_deref(), Some("https://e.x"));
        assert_eq!(r.color, Some((255, 128, 64)));
        assert_eq!(r.attachment, Some(Attach { id: "ID".into(), uti: "public.png".into() }));
        // style_type -1 is a plain paragraph; a checklist without `done` is not done.
        let plain = super::run(&pb(2, &[varint_field(1, u64::MAX), pb(5, &pb(1, b"u"))].concat()));
        assert_eq!((plain.style, plain.done), (None, Some(false)));
    }

    #[test]
    fn attachments_in_text_order() {
        let a = |uti: &str| Run { attachment: Some(Attach { id: "x".into(), uti: uti.into() }), ..run(1) };
        assert_eq!(
            html("see \u{FFFC}\u{FFFC}\u{FFFC}", &[run(4), a("public.jpeg"), a("public.url"), run(1)]),
            "<p>see [public.jpeg][public.url][none]</p>"
        );
    }

    #[test]
    fn first_present_column() {
        let cols: Vec<String> = ["Z_PK", "ZTITLE", "ZCREATIONDATE1"].map(String::from).into();
        assert_eq!(pick(&cols, &["ZTITLE1", "ZTITLE"]), Some("ZTITLE"));
        assert_eq!(pick(&cols, &["ZCREATIONDATE3", "ZCREATIONDATE1", "ZCREATIONDATE"]), Some("ZCREATIONDATE1"));
        assert_eq!(pick(&cols, &["ZNOPE"]), None);
    }
}
