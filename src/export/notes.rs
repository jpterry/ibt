//! Notes as one text file per note, in one folder per Notes folder.

use std::{
    fs,
    io::{Read as _, Write as _},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::SystemTime,
};

use anyhow::Result;
use flate2::read::GzDecoder;
use rusqlite::Connection;

use super::{Data, Names, cocoa, safe_name};
use crate::source::Source;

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

/// The body of the first length-delimited field `num` in a protobuf message.
/// None if it is absent or the message is cut short.
fn field(buf: &[u8], num: u64) -> Option<&[u8]> {
    let mut pos = 0;
    while pos < buf.len() {
        let tag = varint(buf, &mut pos)?;
        let skip = match tag & 7 {
            0 => {
                varint(buf, &mut pos)?;
                0
            }
            1 => 8,
            5 => 4,
            2 => {
                let len = usize::try_from(varint(buf, &mut pos)?).ok()?;
                let end = pos.checked_add(len).filter(|&e| e <= buf.len())?;
                if tag >> 3 == num {
                    return Some(&buf[pos..end]);
                }
                len
            }
            _ => return None,
        };
        // A skip past the end just ends the loop.
        pos += skip;
    }
    None
}

/// The note text. `ZDATA` is gzip of NoteStoreProto; the text is at document (2) > note (3) > text (2).
// ponytail: formatting runs and attachments in the Note message are ignored. Upgrade path: read fields 5 (attribute runs).
fn note_text(gzipped: &[u8]) -> Option<String> {
    let mut raw = Vec::new();
    // The cap stops a small file that inflates without end.
    GzDecoder::new(gzipped).take(1 << 28).read_to_end(&mut raw).ok()?;
    String::from_utf8(field(field(field(&raw, 2)?, 3)?, 2)?.to_vec()).ok()
}

pub fn export(src: &Source, out: &Path, _names: &Names) -> Result<String> {
    // ponytail: only the iOS 9+ NoteStore. Older `notes.sqlite` (ZNOTE, HTML bodies) is not read.
    let Some(path) = src.sqlite(Data::Notes.db())? else { return Ok("not in this backup".into()) };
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
    let (mut written, mut locked_n, mut unreadable) = (0, 0, 0);
    while let Some(r) = rows.next()? {
        let pk: i64 = r.get(0)?;
        let title: Option<String> = r.get(1).ok().flatten();
        let modified: Option<f64> = r.get(2).ok().flatten();
        let folder: Option<String> = r.get(3).ok().flatten();
        if r.get::<_, Option<i64>>(4).ok().flatten() == Some(1) {
            locked_n += 1;
            continue;
        }
        let data: Option<Vec<u8>> = r.get(5).ok().flatten();
        let Some(text) = data.and_then(|d| note_text(&d)) else {
            unreadable += 1;
            continue;
        };
        // A dangling folder id joins to no row, so it lands in "Notes" like a note with no folder.
        let dir = out.join(safe_name(folder.as_deref().unwrap_or("Notes")));
        fs::create_dir_all(&dir)?;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(format!("{}-{pk}.txt", safe_name(title.as_deref().unwrap_or("")))))?;
        f.write_all(text.as_bytes())?;
        if let Some(t) = modified.and_then(cocoa) {
            f.set_times(fs::FileTimes::new().set_modified(SystemTime::from(t)))?;
        }
        written += 1;
    }
    Ok(format!("{written} notes, {locked_n} locked (skipped), {unreadable} unreadable (skipped)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One length-delimited protobuf field.
    fn pb(field: u8, body: &[u8]) -> Vec<u8> {
        assert!(body.len() < 128);
        [&[field << 3 | 2, body.len() as u8], body].concat()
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

    #[test]
    fn first_present_column() {
        let cols: Vec<String> = ["Z_PK", "ZTITLE", "ZCREATIONDATE1"].map(String::from).into();
        assert_eq!(pick(&cols, &["ZTITLE1", "ZTITLE"]), Some("ZTITLE"));
        assert_eq!(pick(&cols, &["ZCREATIONDATE3", "ZCREATIONDATE1", "ZCREATIONDATE"]), Some("ZCREATIONDATE1"));
        assert_eq!(pick(&cols, &["ZNOPE"]), None);
    }
}
