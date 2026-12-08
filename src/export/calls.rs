//! Call history as one CSV file and one JSON file.

use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use rusqlite::{Connection, types::Value};
use serde::Serialize;

use super::{Exporter, Names, cocoa, csv_row, rfc3339, write, write_json};
use crate::source::Source;

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Integer(i) => Some(*i as f64),
        Value::Real(f) => Some(*f),
        _ => None,
    }
}

const DB: &str = "HomeDomain/Library/CallHistoryDB/CallHistory.storedata";

#[derive(Serialize)]
struct Call {
    date: Option<String>,
    direction: &'static str,
    answered: bool,
    duration_s: i64,
    #[serde(rename = "type")]
    kind: String,
    number: String,
    name: String,
}

#[derive(Serialize)]
struct CallsFile<'a> {
    calls: Vec<&'a Call>,
}

pub struct Calls;

impl Exporter for Calls {
    fn name(&self) -> &'static str {
        "calls"
    }

    fn db(&self) -> &'static str {
        DB
    }

    fn reads(&self) -> &'static [&'static str] {
        &[DB]
    }

    fn export(&self, src: &Source, out: &Path, names: &Names) -> Result<String> {
        export(src, out, names)
    }
}

fn export(src: &Source, out: &Path, names: &Names) -> Result<String> {
    let Some(path) = src.sqlite(DB)? else { return Ok("not in this backup".into()) };
    let db = Connection::open(path)?;
    let mut q =
        db.prepare("SELECT Z_PK, ZDATE, ZDURATION, ZORIGINATED, ZANSWERED, ZCALLTYPE, ZADDRESS FROM ZCALLRECORD")?;
    let mut rows = q.query([])?;
    let mut calls: Vec<(Option<DateTime<Utc>>, i64, Call)> = Vec::new();
    while let Some(r) = rows.next()? {
        let v = |i| r.get::<_, Value>(i).unwrap_or(Value::Null);
        let (pk, date) = (num(&v(0)).unwrap_or(0.0) as i64, num(&v(1)).and_then(cocoa));
        let flag = |i| num(&v(i)) == Some(1.0);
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
        // ponytail: ZANSWERED is read as 0/1. Other values count as not answered.
        let call = Call {
            date: rfc3339(date),
            direction: if flag(3) { "out" } else { "in" },
            answered: flag(4),
            duration_s: num(&v(2)).filter(|d| *d >= 0.0).unwrap_or(0.0).floor() as i64,
            kind,
            name: names.get(&number).unwrap_or_default().to_string(),
            number,
        };
        calls.push((date, pk, call));
    }
    // A call with no usable date goes last: a fake date would put it in the wrong place.
    calls.sort_by_key(|(d, pk, _)| (d.is_none(), *d, *pk));
    let undated = calls.iter().filter(|c| c.0.is_none()).count();
    let mut csv = csv_row(&["date", "direction", "answered", "duration_s", "type", "number", "name"]);
    csv.push('\n');
    for (d, _, c) in &calls {
        let when = d.map(|d| d.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
        let answered = if c.answered { "yes" } else { "no" };
        csv.push_str(&csv_row(&[&when, c.direction, answered, &c.duration_s.to_string(), &c.kind, &c.number, &c.name]));
        csv.push('\n');
    }
    write(&out.join("calls.csv"), &csv)?;
    write_json(&out.join("calls.json"), &CallsFile { calls: calls.iter().map(|c| &c.2).collect() })?;
    Ok(match undated {
        0 => format!("{} calls", calls.len()),
        n => format!("{} calls ({n} without a date)", calls.len()),
    })
}
