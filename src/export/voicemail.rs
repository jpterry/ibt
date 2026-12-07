//! Voicemail as the audio files plus one CSV list.

use std::{io::Write as _, os::unix::fs::OpenOptionsExt, path::Path};

use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use rusqlite::{Connection, types::Value};

use super::{Data, Names, csv_row, safe_name};
use crate::source::Source;

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Integer(i) => Some(*i as f64),
        Value::Real(f) => Some(*f),
        _ => None,
    }
}

pub fn export(src: &Source, out: &Path, names: &Names) -> Result<String> {
    let Some(path) = src.sqlite(Data::Voicemail.db())? else { return Ok("not in this backup".into()) };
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
    let (mut missing, mut failed) = (0, 0);
    for (date, id, number, secs, trashed) in &list {
        let local = date.map(|d| d.with_timezone(&Local));
        let name = names.get(number).unwrap_or_default();
        let file = format!(
            "{}-{}-{id}.amr",
            local.map_or("unknown-date".into(), |d| d.format("%Y-%m-%d_%H%M").to_string()),
            safe_name(if name.is_empty() { number } else { name })
        );
        let copied = match src.copy_to(&format!("HomeDomain/Library/Voicemail/{id}.amr"), &out.join(&file)) {
            Ok(true) => true,
            Ok(false) => {
                missing += 1;
                false
            }
            Err(e) => {
                // The error text can hold a path, so print only its kind.
                let kind = e.root_cause().downcast_ref::<std::io::Error>().map(|e| format!("{:?}", e.kind()));
                eprintln!("voicemail: audio {id}: {}", kind.as_deref().unwrap_or("cannot read or decrypt"));
                failed += 1;
                false
            }
        };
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
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(out.join("voicemail.csv"))?;
    f.write_all(csv.as_bytes())?;
    let undated = list.iter().filter(|v| v.0.is_none()).count();
    let undated = if undated > 0 { format!(", {undated} without a date") } else { String::new() };
    Ok(format!("{} voicemails ({missing} missing, {failed} failed{undated})", list.len()))
}
