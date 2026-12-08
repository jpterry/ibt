//! Calendars as iCalendar: one .ics file per calendar.

use std::{collections::BTreeMap, io::Write as _, os::unix::fs::OpenOptionsExt, path::Path};

use anyhow::Result;
use chrono::Duration;
use rusqlite::Connection;

use super::{Exporter, Names, cocoa, escape_text, fold, safe_name};
use crate::source::Source;

const STAMP: &str = "%Y%m%dT%H%M%SZ";

const DB: &str = "HomeDomain/Library/Calendar/Calendar.sqlitedb";

pub struct Calendar;

impl Exporter for Calendar {
    fn name(&self) -> &'static str {
        "calendar"
    }

    fn db(&self) -> &'static str {
        DB
    }

    fn reads(&self) -> &'static [&'static str] {
        &["HomeDomain/Library/Calendar/Calendar.sqlitedb"]
    }

    fn export(&self, src: &Source, out: &Path, names: &Names) -> Result<String> {
        export(src, out, names)
    }
}

pub fn export(src: &Source, out: &Path, _names: &Names) -> Result<String> {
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
    let mut cals: BTreeMap<Option<i64>, (String, String)> = BTreeMap::new();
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
        let body = &mut cals
            .entry(id)
            .or_insert_with(|| (id.map_or("Orphaned".into(), |_| text(1).unwrap_or_default()), String::new()))
            .1;
        let mut line = |l: String| body.push_str(&fold(&l));
        let t = escape_text;
        line("BEGIN:VEVENT".into());
        line(format!("UID:{}", t(&text(10)?)));
        if let Some(d) = date(11)? {
            // RECURRENCE-ID has the type of DTSTART.
            match all_day {
                true => line(format!("RECURRENCE-ID;VALUE=DATE:{}", d.format("%Y%m%d"))),
                false => line(format!("RECURRENCE-ID:{}", d.format(STAMP))),
            }
        }
        // The start, not the export time, so the same backup gives the same bytes.
        line(format!("DTSTAMP:{}", start.format(STAMP)));
        if all_day {
            line(format!("DTSTART;VALUE=DATE:{}", start.format("%Y%m%d")));
            if let Some(e) = all_day_end {
                line(format!("DTEND;VALUE=DATE:{}", e.format("%Y%m%d")));
            }
        } else {
            line(format!("DTSTART:{}", start.format(STAMP)));
            if let Some(e) = end {
                line(format!("DTEND:{}", e.format(STAMP)));
            }
        }
        line(format!("SUMMARY:{}", t(&text(2)?)));
        let desc = text(3)?;
        if !desc.is_empty() {
            line(format!("DESCRIPTION:{}", t(&desc)));
        }
        let (place, addr) = (text(4)?, text(5)?);
        let place = [place, addr].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
        if !place.is_empty() {
            line(format!("LOCATION:{}", t(&place)));
        }
        let url = text(6)?;
        if !url.is_empty() {
            // A URL is a URI, not TEXT: escaping would corrupt a comma in it.
            line(format!("URL:{}", url.replace(['\r', '\n'], "")));
        }
        if let Some(freq) = r.get::<_, Option<i64>>(12)? {
            // ponytail: Recurrence.specifier (BYDAY, BYMONTHDAY...) is not translated. Parse it into BY* parts to fix.
            let name = match freq {
                1 => "DAILY",
                2 => "WEEKLY",
                3 => "MONTHLY",
                4 => "YEARLY",
                _ => "",
            };
            if !name.is_empty() {
                let mut rule =
                    format!("RRULE:FREQ={name};INTERVAL={}", r.get::<_, Option<i64>>(13)?.unwrap_or(1).max(1));
                let count = r.get::<_, Option<i64>>(14)?.filter(|n| *n > 0);
                if let Some(n) = count {
                    rule.push_str(&format!(";COUNT={n}"));
                }
                // RFC 5545: COUNT and UNTIL MUST NOT both be set. iOS can store both; COUNT wins.
                let until = r.get::<_, Option<f64>>(15)?.filter(|v| count.is_none() && *v > 0.0).and_then(cocoa);
                if let Some(u) = until {
                    // UNTIL has the type of DTSTART.
                    rule.push_str(&format!(";UNTIL={}", u.format(if all_day { "%Y%m%d" } else { STAMP })));
                }
                line(rule);
            }
        }
        line("END:VEVENT".into());
        events += 1;
    }
    for (id, (title, body)) in &cals {
        let mut ics = fold("BEGIN:VCALENDAR");
        ics.push_str(&fold("VERSION:2.0"));
        ics.push_str(&fold("PRODID:-//ibt//export//EN"));
        ics.push_str(&fold(&format!("X-WR-CALNAME:{}", escape_text(title))));
        ics.push_str(body);
        ics.push_str(&fold("END:VCALENDAR"));
        let name = id.map_or("Orphaned.ics".into(), |id| format!("{}-{id}.ics", safe_name(title)));
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(out.join(name))?;
        f.write_all(ics.as_bytes())?;
    }
    Ok(format!("{} calendars, {events} events, {skipped} skipped", cals.len()))
}
