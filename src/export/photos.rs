//! Photos and videos: the original files in year folders, named by date, plus one CSV and one JSON list.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
    time::SystemTime,
};

use anyhow::Result;
use chrono::{DateTime, FixedOffset, Local, SecondsFormat, Utc};
use rusqlite::{Connection, types::Value};
use serde::Serialize;

use super::{Copies, Exporter, Names, cocoa, csv_row, num, plain, safe_name, write, write_json};
use crate::source::Source;

const MEDIA: &str = "CameraRollDomain/Media";

#[derive(Serialize)]
struct Photo {
    date: Option<String>,
    file: Option<String>,
    original_name: String,
    kind: &'static str,
    latitude: Option<f64>,
    longitude: Option<f64>,
    albums: Vec<String>,
    hidden: bool,
    deleted: bool,
}

#[derive(Serialize)]
struct PhotosFile {
    photos: Vec<Photo>,
}

/// `deleted`: also export the photos in Recently Deleted, into their own folder.
pub struct Photos {
    pub deleted: bool,
}

/// The album to asset join table. Its number changes between iOS versions, and other
/// `Z_<n>ASSETS` tables (memories, suggestions) link assets to other things: only the one with a
/// `Z_<n>ALBUMS` column is the album join. Returns the table and its album and asset columns.
fn album_join(db: &Connection) -> Result<Option<(String, String, String)>> {
    let mut q = db.prepare(
        "SELECT m.name, a.name, b.name FROM sqlite_master m, pragma_table_info(m.name) a, pragma_table_info(m.name) b
         WHERE m.type = 'table' AND m.name GLOB 'Z_[0-9]*ASSETS'
           AND a.name = substr(m.name, 1, length(m.name) - 6) || 'ALBUMS'
           AND b.name GLOB 'Z_[0-9]*ASSETS' ORDER BY m.name LIMIT 1",
    )?;
    let mut rows = q.query([])?;
    let Some(r) = rows.next()? else { return Ok(None) };
    let names: (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
    // The names go into SQL text below. GLOB `*` matches anything, so allow only plain identifiers.
    let plain = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    Ok((plain(&names.0) && plain(&names.1) && plain(&names.2)).then_some(names))
}

/// DOMAIN/PATH of an original. The database is untrusted: a step out of `Media/`, or a name that is
/// not one plain component, means no file.
fn source_name(dir: Option<&str>, file: Option<&str>) -> Option<String> {
    let (dir, file) = (dir?, file?);
    (dir.split('/').all(plain) && plain(file)).then(|| format!("{MEDIA}/{dir}/{file}"))
}

impl Exporter for Photos {
    fn name(&self) -> &'static str {
        "photos"
    }

    fn db(&self) -> &'static str {
        "CameraRollDomain/Media/PhotoData/Photos.sqlite"
    }

    fn reads(&self) -> &'static [&'static str] {
        &["CameraRollDomain/Media/DCIM/", "CameraRollDomain/Media/PhotoData/Photos.sqlite"]
    }

    fn export(&self, src: &Source, out: &Path, _: &Names) -> Result<String> {
        let Some(path) = src.sqlite(self.db())? else { return Ok("not in this backup".into()) };
        let db = Connection::open(path)?;

        let mut albums: HashMap<i64, Vec<String>> = HashMap::new();
        if let Some((table, album, asset)) = album_join(&db)? {
            let mut q = db.prepare(&format!(
                "SELECT j.\"{asset}\", g.ZTITLE FROM \"{table}\" j JOIN ZGENERICALBUM g ON g.Z_PK = j.\"{album}\"
                 WHERE g.ZKIND = 2 AND g.ZTITLE IS NOT NULL AND IFNULL(g.ZTRASHEDSTATE, 0) = 0 ORDER BY g.ZTITLE"
            ))?;
            let mut rows = q.query([])?;
            while let Some(r) = rows.next()? {
                albums.entry(r.get(0)?).or_default().push(r.get(1)?);
            }
        }

        let mut q = db.prepare(
            "SELECT a.Z_PK, a.ZKIND, a.ZDIRECTORY, a.ZFILENAME, a.ZDATECREATED, a.ZLATITUDE, a.ZLONGITUDE,
                a.ZTRASHEDSTATE, a.ZHIDDEN, x.ZORIGINALFILENAME, x.ZTIMEZONEOFFSET
             FROM ZASSET a LEFT JOIN ZADDITIONALASSETATTRIBUTES x ON x.ZASSET = a.Z_PK",
        )?;
        let mut rows = q.query([])?;
        struct Row {
            id: i64,
            video: bool,
            from: Option<String>,
            zfile: Option<String>,
            date: Option<DateTime<Utc>>,
            lat: Option<f64>,
            lon: Option<f64>,
            hidden: bool,
            deleted: bool,
            original: Option<String>,
            offset: Option<FixedOffset>,
        }
        let (mut list, mut trashed) = (Vec::new(), 0);
        while let Some(r) = rows.next()? {
            let v = |i| r.get::<_, Value>(i).unwrap_or(Value::Null);
            let text = |v| match v {
                Value::Text(t) => Some(t),
                _ => None,
            };
            let deleted = num(&v(7)).unwrap_or(0.0) != 0.0;
            if deleted {
                trashed += 1;
                if !self.deleted {
                    continue;
                }
            }
            let zfile = text(v(3));
            // -180 is Photos' "no location".
            let place = |i| num(&v(i)).filter(|d| *d != -180.0);
            list.push(Row {
                id: num(&v(0)).unwrap_or(0.0) as i64,
                video: num(&v(1)) == Some(1.0),
                from: source_name(text(v(2)).as_deref(), zfile.as_deref()),
                zfile,
                date: num(&v(4)).and_then(cocoa),
                lat: place(5),
                lon: place(6),
                hidden: num(&v(8)).unwrap_or(0.0) != 0.0,
                deleted,
                original: text(v(9)),
                offset: num(&v(10)).and_then(|s| FixedOffset::east_opt(s as i32)),
            });
        }
        list.sort_by_key(|r| (r.date.is_none(), r.date, r.id));

        let mut copies = Copies::default();
        let (mut used, mut photos, mut csv) = (HashSet::new(), Vec::new(), String::new());
        csv.push_str(&csv_row(&[
            "date",
            "file",
            "original_name",
            "kind",
            "latitude",
            "longitude",
            "albums",
            "hidden",
            "deleted",
        ]));
        csv.push('\n');
        for r in &list {
            // The photo's own wall clock when iOS kept its offset, else this computer's.
            let when = r.date.map(|d| match r.offset {
                Some(o) => d.with_timezone(&o),
                None => d.with_timezone(&Local).fixed_offset(),
            });
            let base = safe_name(r.original.as_deref().or(r.zfile.as_deref()).unwrap_or("photo"));
            let (mut year, stamp) = when.map_or(("unknown-date".into(), "unknown-date".into()), |d| {
                (d.format("%Y").to_string(), d.format("%Y-%m-%d_%H%M%S").to_string())
            });
            // Deleted photos stay out of the year folders, so they never mix with the library.
            if r.deleted {
                year = format!("deleted/{year}");
            }
            // `copy_to` replaces an existing file, so a name must never be used twice. APFS is
            // usually case-insensitive: compare lowercased. Each clash adds `-<id>` once more, so
            // the name grows until it is free.
            let mut name = base.clone();
            while !used.insert(format!("{year}/{stamp}-{name}").to_lowercase()) {
                name = match name.rsplit_once('.') {
                    Some((stem, ext)) => format!("{stem}-{}.{ext}", r.id),
                    None => format!("{name}-{}", r.id),
                };
            }
            let file = format!("{year}/{stamp}-{name}");
            let dest = out.join(&file);
            let copied = copies.copy(src, r.from.as_deref(), &dest, format_args!("photos: asset {}", r.id));
            copies.check()?;
            if let (true, Some(d)) = (copied, r.date) {
                // The bytes are what matter: a file that keeps its copy time is not a failure.
                let set = fs::File::options().write(true).open(&dest).and_then(|f| f.set_modified(SystemTime::from(d)));
                if let Err(e) = set {
                    eprintln!("photos: asset {}: set time: {:?}", r.id, e.kind());
                }
            }
            let p = Photo {
                date: when.map(|d| d.to_rfc3339_opts(SecondsFormat::Secs, false)),
                file: copied.then_some(file),
                original_name: r.original.clone().unwrap_or_default(),
                kind: if r.video { "video" } else { "photo" },
                latitude: r.lat,
                longitude: r.lon,
                albums: albums.remove(&r.id).unwrap_or_default(),
                hidden: r.hidden,
                deleted: r.deleted,
            };
            let n = |x: Option<f64>| x.map(|x| x.to_string()).unwrap_or_default();
            csv.push_str(&csv_row(&[
                &when.map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default(),
                p.file.as_deref().unwrap_or(""),
                &p.original_name,
                p.kind,
                &n(p.latitude),
                &n(p.longitude),
                &p.albums.join("; "),
                if p.hidden { "yes" } else { "no" },
                if p.deleted { "yes" } else { "no" },
            ]));
            csv.push('\n');
            photos.push(p);
        }
        write(&out.join("photos.csv"), &csv)?;
        write_json(&out.join("photos.json"), &PhotosFile { photos })?;
        let videos = list.iter().filter(|r| r.video).count();
        Ok(format!(
            "{} photos, {videos} videos ({} missing, {} failed), {trashed} deleted{}",
            list.len() - videos,
            copies.missing,
            copies.failed,
            if self.deleted { "" } else { " skipped" }
        ))
    }
}
