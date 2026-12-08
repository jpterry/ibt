//! Voice memos as the audio files plus one CSV list and one JSON list.

use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use rusqlite::{Connection, types::Value};
use serde::Serialize;

use super::{Copies, Exporter, Names, cocoa, csv_row, num, plain, rfc3339, safe_name, write, write_json};
use crate::source::Source;

const DIR: &str = "AppDomainGroup-group.com.apple.VoiceMemos.shared/Recordings";

#[derive(Serialize)]
struct Memo {
    date: Option<String>,
    title: String,
    duration_s: i64,
    file: Option<String>,
}

#[derive(Serialize)]
struct MemosFile {
    voice_memos: Vec<Memo>,
}

pub struct VoiceMemos;

/// DOMAIN/PATH of a recording. ZPATH is untrusted: anything but one plain name means no file,
/// never a path outside Recordings/.
fn source_name(p: &str) -> Option<String> {
    plain(p).then(|| format!("{DIR}/{p}"))
}

impl Exporter for VoiceMemos {
    fn name(&self) -> &'static str {
        "voice-memos"
    }

    fn db(&self) -> &'static str {
        "AppDomainGroup-group.com.apple.VoiceMemos.shared/Recordings/CloudRecordings.db"
    }

    fn reads(&self) -> &'static [&'static str] {
        &["AppDomainGroup-group.com.apple.VoiceMemos.shared/Recordings/"]
    }

    fn export(&self, src: &Source, out: &Path, _: &Names) -> Result<String> {
        let Some(path) = src.sqlite(self.db())? else { return Ok("not in this backup".into()) };
        let db = Connection::open(path)?;
        let mut q = db.prepare("SELECT Z_PK, ZDATE, ZDURATION, ZCUSTOMLABEL, ZPATH FROM ZCLOUDRECORDING")?;
        let mut rows = q.query([])?;
        let mut list: Vec<(Option<DateTime<Utc>>, i64, f64, String, Option<String>)> = Vec::new();
        while let Some(r) = rows.next()? {
            let v = |i| r.get::<_, Value>(i).unwrap_or(Value::Null);
            let text = |v| match v {
                Value::Text(t) => Some(t),
                _ => None,
            };
            list.push((
                num(&v(1)).and_then(cocoa),
                num(&v(0)).unwrap_or(0.0) as i64,
                num(&v(2)).unwrap_or(0.0),
                text(v(3)).unwrap_or_default(),
                text(v(4)),
            ));
        }
        list.sort_by_key(|(d, id, ..)| (d.is_none(), *d, *id));
        let mut copies = Copies::default();
        let mut voice_memos = Vec::new();
        for (date, id, secs, title, zpath) in &list {
            let local = date.map(|d| d.with_timezone(&Local));
            let ext = zpath.as_deref().and_then(|p| p.rsplit_once('.')).map_or("m4a", |(_, e)| e);
            let file = format!(
                "{}-{}-{id}.{}",
                local.map_or("unknown-date".into(), |d| d.format("%Y-%m-%d_%H%M").to_string()),
                safe_name(title),
                safe_name(ext)
            );
            let from = zpath.as_deref().and_then(source_name);
            let copied = copies.copy(src, from.as_deref(), &out.join(&file), format_args!("voice-memos: audio {id}"));
            copies.check()?;
            voice_memos.push(Memo {
                date: rfc3339(*date),
                title: title.clone(),
                duration_s: secs.max(0.0).floor() as i64,
                file: copied.then_some(file),
            });
        }
        let mut csv = csv_row(&["date", "title", "duration_s", "file"]);
        csv.push('\n');
        for ((date, ..), m) in list.iter().zip(&voice_memos) {
            let when =
                date.map(|d| d.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
            csv.push_str(&csv_row(&[&when, &m.title, &m.duration_s.to_string(), m.file.as_deref().unwrap_or("")]));
            csv.push('\n');
        }
        write(&out.join("voice-memos.csv"), &csv)?;
        write_json(&out.join("voice-memos.json"), &MemosFile { voice_memos })?;
        Ok(format!("{} voice memos ({} missing, {} failed)", list.len(), copies.missing, copies.failed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_name_rejects_only_unsafe_components() {
        assert_eq!(source_name("a.m4a").as_deref(), Some(format!("{DIR}/a.m4a").as_str()));
        assert_eq!(source_name("a..m4a").as_deref(), Some(format!("{DIR}/a..m4a").as_str()));
        for bad in ["", ".", "..", "../a.m4a", "x/a.m4a", "/a.m4a"] {
            assert_eq!(source_name(bad), None, "{bad:?}");
        }
    }
}
