//! Calendars as iCalendar: one .ics file per calendar.

use std::{collections::BTreeMap, io::Write as _, os::unix::fs::OpenOptionsExt, path::Path};

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use rusqlite::Connection;
use serde::Serialize;

use super::{Exporter, Names, cocoa, escape_text, fold, rfc3339, safe_name, write_json};
use crate::source::Source;

const STAMP: &str = "%Y%m%dT%H%M%SZ";

const DB: &str = "HomeDomain/Library/Calendar/Calendar.sqlitedb";

struct Rule {
    frequency: &'static str,
    interval: i64,
    count: Option<i64>,
    until: Option<DateTime<Utc>>,
}

struct Event {
    uid: String,
    summary: String,
    description: String,
    location: String,
    url: String,
    all_day: bool,
    start: DateTime<Utc>,
    end: Option<DateTime<Utc>>,
    /// The day after `end`, which iCalendar wants for an all-day event.
    all_day_end: Option<DateTime<Utc>>,
    recurrence_id: Option<DateTime<Utc>>,
    recurrence: Option<Rule>,
}

#[derive(Serialize)]
struct JsonRule {
    frequency: &'static str,
    interval: i64,
    count: Option<i64>,
    until: Option<String>,
}

#[derive(Serialize)]
struct JsonEvent<'a> {
    uid: &'a str,
    summary: &'a str,
    description: &'a str,
    location: &'a str,
    url: &'a str,
    all_day: bool,
    start: Option<String>,
    end: Option<String>,
    recurrence_id: Option<String>,
    recurrence: Option<JsonRule>,
}

#[derive(Serialize)]
struct CalendarFile<'a> {
    calendar: &'a str,
    events: Vec<JsonEvent<'a>>,
}

impl Event {
    fn ics(&self, body: &mut String) {
        let mut line = |l: String| body.push_str(&fold(&l));
        let t = escape_text;
        line("BEGIN:VEVENT".into());
        line(format!("UID:{}", t(&self.uid)));
        if let Some(d) = self.recurrence_id {
            // RECURRENCE-ID has the type of DTSTART.
            match self.all_day {
                true => line(format!("RECURRENCE-ID;VALUE=DATE:{}", d.format("%Y%m%d"))),
                false => line(format!("RECURRENCE-ID:{}", d.format(STAMP))),
            }
        }
        // The start, not the export time, so the same backup gives the same bytes.
        line(format!("DTSTAMP:{}", self.start.format(STAMP)));
        if self.all_day {
            line(format!("DTSTART;VALUE=DATE:{}", self.start.format("%Y%m%d")));
            if let Some(e) = self.all_day_end {
                line(format!("DTEND;VALUE=DATE:{}", e.format("%Y%m%d")));
            }
        } else {
            line(format!("DTSTART:{}", self.start.format(STAMP)));
            if let Some(e) = self.end {
                line(format!("DTEND:{}", e.format(STAMP)));
            }
        }
        line(format!("SUMMARY:{}", t(&self.summary)));
        if !self.description.is_empty() {
            line(format!("DESCRIPTION:{}", t(&self.description)));
        }
        if !self.location.is_empty() {
            line(format!("LOCATION:{}", t(&self.location)));
        }
        if !self.url.is_empty() {
            // A URL is a URI, not TEXT: escaping would corrupt a comma in it.
            line(format!("URL:{}", self.url.replace(['\r', '\n'], "")));
        }
        if let Some(r) = &self.recurrence {
            let mut rule = format!("RRULE:FREQ={};INTERVAL={}", r.frequency.to_uppercase(), r.interval);
            if let Some(n) = r.count {
                rule.push_str(&format!(";COUNT={n}"));
            }
            if let Some(u) = r.until {
                // UNTIL has the type of DTSTART.
                rule.push_str(&format!(";UNTIL={}", u.format(if self.all_day { "%Y%m%d" } else { STAMP })));
            }
            line(rule);
        }
        line("END:VEVENT".into());
    }

    fn json(&self) -> JsonEvent<'_> {
        // All-day values are dates. `end` is the last day as iOS stores it, not the iCalendar day after.
        let when = |d: Option<DateTime<Utc>>| match self.all_day {
            true => d.map(|d| d.format("%Y-%m-%d").to_string()),
            false => rfc3339(d),
        };
        JsonEvent {
            uid: &self.uid,
            summary: &self.summary,
            description: &self.description,
            location: &self.location,
            url: &self.url,
            all_day: self.all_day,
            start: when(Some(self.start)),
            end: when(self.end),
            recurrence_id: when(self.recurrence_id),
            recurrence: self.recurrence.as_ref().map(|r| JsonRule {
                frequency: r.frequency,
                interval: r.interval,
                count: r.count,
                until: when(r.until),
            }),
        }
    }
}

pub struct Calendar;

impl Exporter for Calendar {
    fn name(&self) -> &'static str {
        "calendar"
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

fn export(src: &Source, out: &Path, _names: &Names) -> Result<String> {
    let Some(path) = src.sqlite(DB)? else { return Ok("not in this backup".into()) };
    let db = Connection::open(path)?;
    // Older databases have no `hidden` column.
    let has_hidden: i64 =
        db.query_row("SELECT count(*) FROM pragma_table_info('CalendarItem') WHERE name = 'hidden'", [], |r| r.get(0))?;
    let visible = if has_hidden > 0 { "AND coalesce(i.hidden, 0) = 0" } else { "" };
    // The parent's UID goes on a moved occurrence. An event with no Calendar row still comes out, in Orphaned.ics.
    let mut q = db.prepare(&format!(
        "SELECT c.ROWID, c.title, i.summary, i.description, l.title, l.address, i.url, i.start_date, i.end_date,
                i.all_day, coalesce(p.unique_identifier, i.unique_identifier), CASE WHEN i.orig_item_id > 0 THEN i.orig_date END, r.frequency, r.interval,
                r.count, r.end_date
         FROM CalendarItem i
         LEFT JOIN Calendar c ON c.ROWID = i.calendar_id
         LEFT JOIN Location l ON l.ROWID = i.location_id
         LEFT JOIN CalendarItem p ON p.ROWID = i.orig_item_id AND i.orig_item_id > 0
         LEFT JOIN Recurrence r ON r.owner_id = i.ROWID
            AND r.rowid = (SELECT min(rowid) FROM Recurrence WHERE owner_id = i.ROWID)
         WHERE 1 {visible}
         ORDER BY i.start_date, i.ROWID"
    ))?;
    let mut rows = q.query([])?;
    // By calendar ROWID (None: no Calendar row): its title and its VEVENTs in start order.
    let mut cals: BTreeMap<Option<i64>, (String, Vec<Event>)> = BTreeMap::new();
    let (mut events, mut skipped) = (0, 0);
    while let Some(r) = rows.next()? {
        let text = |i| r.get::<_, Option<String>>(i).map(Option::unwrap_or_default);
        let date = |i| r.get::<_, Option<f64>>(i).map(|v| v.and_then(cocoa));
        let all_day = r.get::<_, Option<i64>>(9)?.unwrap_or(0) == 1;
        // No start, no event: a fake date would put it in the wrong place.
        let Some(start) = date(7)? else {
            skipped += 1;
            continue;
        };
        let end = date(8)?;
        // iOS stores an all-day event's last day; iCalendar wants the day after. Past chrono's range it is no date.
        let all_day_end = match end.filter(|_| all_day).map(|e| e.checked_add_signed(Duration::days(1))) {
            Some(None) => {
                skipped += 1;
                continue;
            }
            e => e.flatten(),
        };
        let id: Option<i64> = r.get(0)?;
        let place = [text(4)?, text(5)?];
        let recurrence = match r.get::<_, Option<i64>>(12)? {
            // ponytail: Recurrence.specifier (BYDAY, BYMONTHDAY...) is not translated. Parse it into BY* parts to fix.
            Some(f @ 1..=4) => {
                let count = r.get::<_, Option<i64>>(14)?.filter(|n| *n > 0);
                Some(Rule {
                    frequency: ["daily", "weekly", "monthly", "yearly"][f as usize - 1],
                    interval: r.get::<_, Option<i64>>(13)?.unwrap_or(1).max(1),
                    count,
                    // RFC 5545: COUNT and UNTIL MUST NOT both be set. iOS can store both; COUNT wins.
                    until: r.get::<_, Option<f64>>(15)?.filter(|v| count.is_none() && *v > 0.0).and_then(cocoa),
                })
            }
            _ => None,
        };
        cals.entry(id)
            .or_insert_with(|| (id.map_or("Orphaned".into(), |_| text(1).unwrap_or_default()), Vec::new()))
            .1
            .push(Event {
                uid: text(10)?,
                summary: text(2)?,
                description: text(3)?,
                location: place.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", "),
                url: text(6)?,
                all_day,
                start,
                end,
                all_day_end,
                recurrence_id: date(11)?,
                recurrence,
            });
        events += 1;
    }
    for (id, (title, list)) in &cals {
        let mut body = String::new();
        for e in list {
            e.ics(&mut body);
        }
        let stem = id.map_or("Orphaned".into(), |id| format!("{}-{id}", safe_name(title)));
        let mut ics = fold("BEGIN:VCALENDAR");
        ics.push_str(&fold("VERSION:2.0"));
        ics.push_str(&fold("PRODID:-//ibt//export//EN"));
        ics.push_str(&fold(&format!("X-WR-CALNAME:{}", escape_text(title))));
        ics.push_str(&body);
        ics.push_str(&fold("END:VCALENDAR"));
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(out.join(format!("{stem}.ics")))?;
        f.write_all(ics.as_bytes())?;
        let events: Vec<_> = list.iter().map(Event::json).collect();
        write_json(&out.join(format!("{stem}.json")), &CalendarFile { calendar: title, events })?;
    }
    Ok(format!("{} calendars, {events} events, {skipped} skipped", cals.len()))
}
