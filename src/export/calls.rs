//! Call history as one CSV file.

use std::{io::Write as _, os::unix::fs::OpenOptionsExt, path::Path};

use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use rusqlite::{Connection, types::Value};

use super::{Exporter, Names, cocoa, csv_row};
use crate::source::Source;

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Integer(i) => Some(*i as f64),
        Value::Real(f) => Some(*f),
        _ => None,
    }
}

const DB: &str = "HomeDomain/Library/CallHistoryDB/CallHistory.storedata";

pub struct Calls;

impl Exporter for Calls {
    fn name(&self) -> &'static str {
        "calls"
    }

    fn db(&self) -> &'static str {
        DB
    }

    fn reads(&self) -> &'static [&'static str] {
        &["HomeDomain/Library/CallHistoryDB/CallHistory.storedata"]
    }

    fn export(&self, src: &Source, out: &Path, names: &Names) -> Result<String> {
        export(src, out, names)
    }
}

pub fn export(src: &Source, out: &Path, names: &Names) -> Result<String> {
    let Some(path) = src.sqlite(DB)? else { return Ok("not in this backup".into()) };
    let db = Connection::open(path)?;
    let mut q =
        db.prepare("SELECT Z_PK, ZDATE, ZDURATION, ZORIGINATED, ZANSWERED, ZCALLTYPE, ZADDRESS FROM ZCALLRECORD")?;
    let mut rows = q.query([])?;
    let mut calls: Vec<(Option<DateTime<Utc>>, i64, String)> = Vec::new();
    while let Some(r) = rows.next()? {
        let v = |i| r.get::<_, Value>(i).unwrap_or(Value::Null);
        let (pk, date) = (num(&v(0)).unwrap_or(0.0) as i64, num(&v(1)).and_then(cocoa));
        let flag = |i, on: &'static str, off: &'static str| if num(&v(i)) == Some(1.0) { on } else { off };
        let kind = match num(&v(5)).map(|n| n as i64) {
            Some(1) => "phone".into(),
            Some(8) => "facetime-video".into(),
            Some(16) => "facetime-audio".into(),
            Some(n) => n.to_string(),
            None => String::new(),
        };
        let number = match v(6) {
            Value::Text(t) => t,
            Value::Blob(b) => String::from_utf8_lossy(&b).into_owned(),
            _ => String::new(),
        };
        let when = date.map(|d| d.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
        // ponytail: ZANSWERED is read as 0/1. Other values count as not answered.
        let row = csv_row(&[
            &when,
            flag(3, "out", "in"),
            flag(4, "yes", "no"),
            &(num(&v(2)).filter(|d| *d >= 0.0).unwrap_or(0.0).floor() as i64).to_string(),
            &kind,
            &number,
            names.get(&number).unwrap_or_default(),
        ]);
        calls.push((date, pk, row));
    }
    // A call with no usable date goes last: a fake date would put it in the wrong place.
    calls.sort_by_key(|(d, pk, _)| (d.is_none(), *d, *pk));
    let undated = calls.iter().filter(|c| c.0.is_none()).count();
    let mut csv = csv_row(&["date", "direction", "answered", "duration_s", "type", "number", "name"]);
    csv.push('\n');
    for (_, _, row) in &calls {
        csv.push_str(row);
        csv.push('\n');
    }
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(out.join("calls.csv"))?;
    f.write_all(csv.as_bytes())?;
    Ok(match undated {
        0 => format!("{} calls", calls.len()),
        n => format!("{} calls ({n} without a date)", calls.len()),
    })
}
