//! Voicemail as the audio files plus one CSV list.

use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, Local};
use rusqlite::{Connection, types::Value};

use super::{Copies, Exporter, Names, csv_row, safe_name, write};
use crate::source::Source;

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Integer(i) => Some(*i as f64),
        Value::Real(f) => Some(*f),
        _ => None,
    }
}

const DB: &str = "HomeDomain/Library/Voicemail/voicemail.db";

pub struct Voicemail;

impl Exporter for Voicemail {
    fn name(&self) -> &'static str {
        "voicemail"
    }

    fn db(&self) -> &'static str {
        DB
    }

    fn reads(&self) -> &'static [&'static str] {
        &["HomeDomain/Library/Voicemail/"]
    }

    fn export(&self, src: &Source, out: &Path, names: &Names) -> Result<String> {
        export(src, out, names)
    }
}

pub fn export(src: &Source, out: &Path, names: &Names) -> Result<String> {
    let Some(path) = src.sqlite(DB)? else { return Ok("not in this backup".into()) };
    let db = Connection::open(path)?;
    let mut q = db.prepare("SELECT ROWID, date, sender, duration, trashed_date FROM voicemail")?;
    let mut rows = q.query([])?;
    let mut list = Vec::new();
    while let Some(r) = rows.next()? {
        let v = |i| r.get::<_, Value>(i).unwrap_or(Value::Null);
        let date = num(&v(1)).and_then(|s| DateTime::from_timestamp(s.floor() as i64, 0));
        let sender = match v(2) {
            Value::Text(t) => t,
            _ => String::new(),
        };
        let trashed = num(&v(4)).is_some_and(|n| n != 0.0);
        list.push((date, num(&v(0)).unwrap_or(0.0) as i64, sender, num(&v(3)).unwrap_or(0.0), trashed));
    }
    list.sort_by_key(|(d, id, ..)| (d.is_none(), *d, *id));
    let mut csv = csv_row(&["date", "number", "name", "duration_s", "trashed", "file"]);
    csv.push('\n');
    // ponytail: audio is copied as AMR and transcripts are skipped. Upgrade path: read `voicemail.transcript` if present.
    let mut copies = Copies::default();
    for (date, id, number, secs, trashed) in &list {
        let local = date.map(|d| d.with_timezone(&Local));
        let name = names.get(number).unwrap_or_default();
        let file = format!(
            "{}-{}-{id}.amr",
            local.map_or("unknown-date".into(), |d| d.format("%Y-%m-%d_%H%M").to_string()),
            safe_name(if name.is_empty() { number } else { name })
        );
        let from = format!("HomeDomain/Library/Voicemail/{id}.amr");
        let copied = copies.copy(src, Some(&from), &out.join(&file), format_args!("voicemail: audio {id}"));
        csv.push_str(&csv_row(&[
            &local.map_or(String::new(), |d| d.format("%Y-%m-%d %H:%M:%S").to_string()),
            number,
            name,
            &(secs.max(0.0).floor() as i64).to_string(),
            if *trashed { "yes" } else { "no" },
            if copied { &file } else { "" },
        ]));
        csv.push('\n');
    }
    write(&out.join("voicemail.csv"), &csv)?;
    let undated = list.iter().filter(|v| v.0.is_none()).count();
    let undated = if undated > 0 { format!(", {undated} without a date") } else { String::new() };
    Ok(format!("{} voicemails ({} missing, {} failed{undated})", list.len(), copies.missing, copies.failed))
}
