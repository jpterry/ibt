//! Reminders as iCalendar: one .ics file of VTODOs per list.

use std::{collections::HashSet, path::Path};

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::Serialize;

use super::{Exporter, Names, cocoa, escape_text, fold, rfc3339, safe_name, write, write_json};
use crate::source::Source;

const STAMP: &str = "%Y%m%dT%H%M%SZ";

/// One store per account, with a random name.
const STORES: &str = "AppDomainGroup-group.com.apple.reminders/Container_v1/Stores/Data-";

struct Todo {
    uid: String,
    title: String,
    notes: String,
    due: Option<DateTime<Utc>>,
    all_day: bool,
    start: Option<DateTime<Utc>>,
    completed: bool,
    completed_date: Option<DateTime<Utc>>,
    created: Option<DateTime<Utc>>,
    priority: i64,
    flagged: bool,
    parent: Option<String>,
}

#[derive(Serialize)]
struct JsonTodo<'a> {
    title: &'a str,
    notes: &'a str,
    due: Option<String>,
    all_day: bool,
    start: Option<String>,
    completed: bool,
    completed_date: Option<String>,
    created: Option<String>,
    priority: i64,
    flagged: bool,
    parent: Option<&'a str>,
}

#[derive(Serialize)]
struct ListFile<'a> {
    list: &'a str,
    reminders: Vec<JsonTodo<'a>>,
}

impl Todo {
    fn ics(&self, body: &mut String) {
        let mut line = |l: String| body.push_str(&fold(&l));
        let date = |d: DateTime<Utc>| match self.all_day {
            true => format!(";VALUE=DATE:{}", d.format("%Y%m%d")),
            false => format!(":{}", d.format(STAMP)),
        };
        line("BEGIN:VTODO".into());
        line(format!("UID:{}", escape_text(&self.uid)));
        // Not the export time, so the same backup gives the same bytes.
        let stamp = self.created.or(self.due).or(self.completed_date).unwrap_or(DateTime::UNIX_EPOCH);
        line(format!("DTSTAMP:{}", stamp.format(STAMP)));
        line(format!("SUMMARY:{}", escape_text(&self.title)));
        if !self.notes.is_empty() {
            line(format!("DESCRIPTION:{}", escape_text(&self.notes)));
        }
        if let Some(d) = self.due {
            line(format!("DUE{}", date(d)));
        }
        if let Some(d) = self.start {
            line(format!("DTSTART{}", date(d)));
        }
        line(format!("STATUS:{}", if self.completed { "COMPLETED" } else { "NEEDS-ACTION" }));
        if let Some(d) = self.completed_date.filter(|_| self.completed) {
            line(format!("COMPLETED:{}", d.format(STAMP)));
        }
        if let Some(d) = self.created {
            line(format!("CREATED:{}", d.format(STAMP)));
        }
        if matches!(self.priority, 1..=9) {
            line(format!("PRIORITY:{}", self.priority));
        }
        if let Some(p) = &self.parent {
            line(format!("RELATED-TO:{}", escape_text(p)));
        }
        line("END:VTODO".into());
    }

    fn json(&self) -> JsonTodo<'_> {
        // All-day values are dates, as in the calendar export.
        let when = |d: Option<DateTime<Utc>>| match self.all_day {
            true => d.map(|d| d.format("%Y-%m-%d").to_string()),
            false => rfc3339(d),
        };
        JsonTodo {
            title: &self.title,
            notes: &self.notes,
            due: when(self.due),
            all_day: self.all_day,
            start: when(self.start),
            completed: self.completed,
            completed_date: rfc3339(self.completed_date.filter(|_| self.completed)),
            created: rfc3339(self.created),
            priority: self.priority,
            flagged: self.flagged,
            parent: self.parent.as_deref(),
        }
    }
}

pub struct Reminders;

impl Exporter for Reminders {
    fn name(&self) -> &'static str {
        "reminders"
    }

    fn db(&self) -> &'static str {
        STORES
    }

    fn reads(&self) -> &'static [&'static str] {
        &[STORES]
    }

    fn export(&self, src: &Source, out: &Path, _names: &Names) -> Result<String> {
        export(src, out)
    }
}

/// The stores in the backup, sorted so a backup and its extract give the same files.
fn stores(src: &Source) -> Vec<String> {
    let mut v: Vec<_> = src
        .entries()
        .iter()
        .filter(|e| e.kind == "file")
        .map(|e| format!("{}/{}", e.domain, e.path))
        .filter(|n| n.starts_with(STORES) && n.ends_with(".sqlite"))
        .collect();
    v.sort();
    v
}

fn export(src: &Source, out: &Path) -> Result<String> {
    let (mut lists, mut total, mut done) = (0, 0, 0);
    // Lowercase: a folder on a case-insensitive disk would clash on `Work` and `work`.
    let mut used = HashSet::new();
    for store in stores(src) {
        let Some(path) = src.sqlite(&store)? else { continue };
        let db = Connection::open(path)?;
        // Entity numbers differ between stores, so look them up. Smart lists are a different entity.
        let mut q = db.prepare(
            "SELECT Z_PK, ZNAME FROM ZREMCDBASELIST
             WHERE Z_ENT = (SELECT Z_ENT FROM Z_PRIMARYKEY WHERE Z_NAME = 'REMCDList')
               AND coalesce(ZMARKEDFORDELETION, 0) = 0
             ORDER BY Z_PK",
        )?;
        let found: Vec<(i64, String)> = q
            .query_map([], |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())))?
            .collect::<Result<_, _>>()?;
        let mut q = db.prepare(
            "SELECT r.ZTITLE, r.ZNOTES, r.ZDUEDATE, r.ZALLDAY, r.ZSTARTDATE, r.ZCOMPLETED, r.ZCOMPLETIONDATE,
                    r.ZCREATIONDATE, r.ZPRIORITY, r.ZFLAGGED,
                    coalesce(r.ZCKIDENTIFIER, 'reminder-' || r.Z_PK),
                    coalesce(p.ZCKIDENTIFIER, 'reminder-' || p.Z_PK)
             FROM ZREMCDREMINDER r
             LEFT JOIN ZREMCDREMINDER p ON p.Z_PK = r.ZPARENTREMINDER
             WHERE r.ZLIST = ?1 AND coalesce(r.ZMARKEDFORDELETION, 0) = 0
             ORDER BY r.Z_PK",
        )?;
        for (id, title) in found {
            let todos: Vec<Todo> = q
                .query_map([id], |r| {
                    let date = |i| r.get::<_, Option<f64>>(i).map(|v| v.and_then(cocoa));
                    let flag = |i| r.get::<_, Option<i64>>(i).map(|v| v == Some(1));
                    Ok(Todo {
                        title: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                        notes: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        due: date(2)?,
                        all_day: flag(3)?,
                        start: date(4)?,
                        completed: flag(5)?,
                        completed_date: date(6)?,
                        created: date(7)?,
                        priority: r.get::<_, Option<i64>>(8)?.unwrap_or(0),
                        flagged: flag(9)?,
                        uid: r.get(10)?,
                        parent: r.get(11)?,
                    })
                })?
                .collect::<Result<_, _>>()?;
            let mut stem = safe_name(&title);
            let mut n = 1;
            while !used.insert(stem.to_lowercase()) {
                n += 1;
                stem = format!("{}-{n}", safe_name(&title));
            }
            let mut ics = fold("BEGIN:VCALENDAR");
            ics.push_str(&fold("VERSION:2.0"));
            ics.push_str(&fold("PRODID:-//ibt//export//EN"));
            ics.push_str(&fold(&format!("X-WR-CALNAME:{}", escape_text(&title))));
            todos.iter().for_each(|t| t.ics(&mut ics));
            ics.push_str(&fold("END:VCALENDAR"));
            write(&out.join(format!("{stem}.ics")), &ics)?;
            let reminders = todos.iter().map(Todo::json).collect();
            write_json(&out.join(format!("{stem}.json")), &ListFile { list: &title, reminders })?;
            lists += 1;
            total += todos.len();
            done += todos.iter().filter(|t| t.completed).count();
        }
    }
    Ok(format!("{total} reminders in {lists} lists ({done} completed)"))
}
