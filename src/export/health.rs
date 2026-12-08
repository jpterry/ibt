//! Health: one CSV and JSON pair per sample type, daily totals, workouts, and workout routes as GPX.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    io::{BufWriter, Write as _},
    path::Path,
};

use anyhow::Result;
use chrono::{DateTime, Local, NaiveDate, SecondsFormat, Utc};
use rusqlite::Connection;
use serde::Serialize;

use super::{Exporter, Names, cocoa, csv_row, rfc3339, safari::esc, write, write_json};
use crate::source::Source;

const DB: &str = "HealthDomain/Health/healthdb_secure.sqlite";
const SOURCES: &str = "HealthDomain/Health/healthdb.sqlite";

enum Kind {
    /// The factor from the stored unit to the unit written.
    Quantity(f64),
    /// Value names, by stored value.
    Category(&'static [&'static str]),
}

/// HealthKit's internal `samples.data_type` numbers, with the file name, the unit written and the
/// kind. The numbers are not public API. Each one was checked on a real backup by row count, value
/// range and daily totals, and the stored unit against `original_quantity` where iOS kept one.
/// A type that is not here is counted and skipped.
const TYPES: &[(i64, &str, &str, Kind)] = &[
    (7, "steps", "count", Kind::Quantity(1.0)),
    (8, "distance", "m", Kind::Quantity(1.0)),
    (10, "active_energy", "kcal", Kind::Quantity(1.0)),
    (9, "resting_energy", "kcal", Kind::Quantity(1.0)),
    (12, "flights_climbed", "count", Kind::Quantity(1.0)),
    (75, "exercise_minutes", "min", Kind::Quantity(1.0)),
    (70, "stand_hours", "", Kind::Category(&["stood", "idle"])),
    // Stored as count/s.
    (5, "heart_rate", "count/min", Kind::Quantity(60.0)),
    (118, "resting_heart_rate", "count/min", Kind::Quantity(1.0)),
    (137, "walking_heart_rate_average", "count/min", Kind::Quantity(1.0)),
    (139, "heart_rate_variability", "ms", Kind::Quantity(1.0)),
    (124, "vo2_max", "mL/(kg*min)", Kind::Quantity(1.0)),
    // Stored as a fraction.
    (14, "blood_oxygen", "%", Kind::Quantity(100.0)),
    // Stored as count/s.
    (61, "respiratory_rate", "count/min", Kind::Quantity(60.0)),
    (3, "body_mass", "kg", Kind::Quantity(1.0)),
    (2, "height", "m", Kind::Quantity(1.0)),
    (63, "sleep", "", Kind::Category(&["in_bed", "asleep", "awake", "core", "deep", "REM"])),
    (99, "mindful_minutes", "", Kind::Category(&["mindful"])),
];

/// Workout and workout route samples. They go to `workouts.csv` and `routes/`, so they are not unknown.
const WORKOUT: i64 = 79;
const ROUTE: i64 = 102;

/// The `daily.csv` sums, in column order: steps, distance, active energy, flights, exercise minutes.
const DAILY: [i64; 5] = [7, 8, 10, 12, 75];
const RESTING_HR: i64 = 118;

/// HKWorkoutActivityType, which is public API. The index is the stored number.
const ACTIVITIES: [&str; 85] = [
    "",
    "american_football",
    "archery",
    "australian_football",
    "badminton",
    "baseball",
    "basketball",
    "bowling",
    "boxing",
    "climbing",
    "cricket",
    "cross_training",
    "curling",
    "cycling",
    "dance",
    "dance_inspired_training",
    "elliptical",
    "equestrian_sports",
    "fencing",
    "fishing",
    "functional_strength_training",
    "golf",
    "gymnastics",
    "handball",
    "hiking",
    "hockey",
    "hunting",
    "lacrosse",
    "martial_arts",
    "mind_and_body",
    "mixed_metabolic_cardio_training",
    "paddle_sports",
    "play",
    "preparation_and_recovery",
    "racquetball",
    "rowing",
    "rugby",
    "running",
    "sailing",
    "skating_sports",
    "snow_sports",
    "soccer",
    "softball",
    "squash",
    "stair_climbing",
    "surfing_sports",
    "swimming",
    "table_tennis",
    "tennis",
    "track_and_field",
    "traditional_strength_training",
    "volleyball",
    "walking",
    "water_fitness",
    "water_polo",
    "water_sports",
    "wrestling",
    "yoga",
    "barre",
    "core_training",
    "cross_country_skiing",
    "downhill_skiing",
    "flexibility",
    "high_intensity_interval_training",
    "jump_rope",
    "kickboxing",
    "pilates",
    "snowboarding",
    "stairs",
    "step_training",
    "wheelchair_walk_pace",
    "wheelchair_run_pace",
    "tai_chi",
    "mixed_cardio",
    "hand_cycling",
    "disc_sports",
    "fitness_gaming",
    "cardio_dance",
    "social_dance",
    "pickleball",
    "cooldown",
    "",
    "swim_bike_run",
    "transition",
    "underwater_diving",
];

fn activity(n: Option<i64>) -> String {
    match n {
        Some(3000) => "other".into(),
        Some(n) => usize::try_from(n)
            .ok()
            .and_then(|i| ACTIVITIES.get(i))
            .filter(|s| !s.is_empty())
            .map_or_else(|| n.to_string(), |s| s.to_string()),
        None => "unknown".into(),
    }
}

#[derive(Serialize)]
struct Sample<'a> {
    start: Option<String>,
    end: Option<String>,
    value: serde_json::Value,
    source: &'a str,
}

#[derive(Serialize)]
struct DayRow {
    date: String,
    steps: Option<f64>,
    distance_m: Option<f64>,
    active_energy_kcal: Option<f64>,
    flights: Option<f64>,
    exercise_min: Option<f64>,
    resting_heart_rate: Option<f64>,
}

#[derive(Serialize)]
struct DailyFile {
    days: Vec<DayRow>,
}

#[derive(Serialize)]
struct Workout {
    start: Option<String>,
    end: Option<String>,
    duration_s: Option<f64>,
    activity: String,
    distance_m: Option<f64>,
    energy_kcal: Option<f64>,
    source: String,
    indoor: bool,
    route: Option<String>,
}

#[derive(Serialize)]
struct WorkoutsFile {
    workouts: Vec<Workout>,
}

/// Per local day: each daily sum by source id, and the resting heart rate sum and count.
#[derive(Default)]
struct Day {
    sums: [HashMap<i64, f64>; 5],
    hr: (f64, u32),
}

/// Six decimals: enough for any Health value, and no float noise such as 71.99999999999999.
fn round(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

fn local(d: Option<DateTime<Utc>>, fmt: &str) -> String {
    d.map(|d| d.with_timezone(&Local).format(fmt).to_string()).unwrap_or_default()
}

/// The sample file pair of one type, opened at its first row. The JSON is written as it streams,
/// in the layout of `write_json`: a large type does not fit in memory as one string.
struct Files {
    csv: BufWriter<File>,
    json: BufWriter<File>,
    n: usize,
}

/// Writes `<name>.csv` and `<name>.json` when the type has rows, and adds to `days`. Returns the row count.
fn samples(
    db: &Connection,
    out: &Path,
    (id, name, unit, kind): &(i64, &str, &str, Kind),
    sources: &HashMap<i64, String>,
    days: &mut BTreeMap<NaiveDate, Day>,
) -> Result<usize> {
    let (table, col) = match kind {
        Kind::Quantity(_) => ("quantity_samples", "quantity"),
        Kind::Category(_) => ("category_samples", "value"),
    };
    let mut q = db.prepare(&format!(
        "SELECT s.start_date, s.end_date, v.{col}, p.source_id FROM samples s
         JOIN {table} v ON v.data_id = s.data_id
         LEFT JOIN objects o ON o.data_id = s.data_id LEFT JOIN data_provenances p ON p.ROWID = o.provenance
         WHERE s.data_type = ?1 ORDER BY s.start_date, s.data_id"
    ))?;
    let mut rows = q.query([id])?;
    let mut files: Option<Files> = None;
    let daily = DAILY.iter().position(|d| d == id);
    while let Some(r) = rows.next()? {
        let start = r.get::<_, Option<f64>>(0)?.and_then(cocoa);
        let end = r.get::<_, Option<f64>>(1)?.and_then(cocoa);
        let src_id = r.get::<_, Option<i64>>(3)?;
        let source = src_id.and_then(|s| sources.get(&s)).map_or("", String::as_str);
        let (text, value) = match kind {
            Kind::Quantity(f) => {
                let Some(v) = r.get::<_, Option<f64>>(2)? else { continue };
                let v = round(v * f);
                if let Some(day) = start.map(|d| d.with_timezone(&Local).date_naive()) {
                    if let Some(i) = daily {
                        *days.entry(day).or_default().sums[i].entry(src_id.unwrap_or(-1)).or_default() += v;
                    } else if *id == RESTING_HR {
                        let hr = &mut days.entry(day).or_default().hr;
                        *hr = (hr.0 + v, hr.1 + 1);
                    }
                }
                (v.to_string(), serde_json::Value::from(v))
            }
            Kind::Category(names) => {
                let Some(v) = r.get::<_, Option<i64>>(2)? else { continue };
                // A value with no name stays a number, in the JSON too.
                match usize::try_from(v).ok().and_then(|i| names.get(i)) {
                    Some(n) => (n.to_string(), serde_json::Value::from(*n)),
                    None => (v.to_string(), serde_json::Value::from(v)),
                }
            }
        };
        let f = match &mut files {
            Some(f) => f,
            None => files.insert(Files {
                csv: BufWriter::new(write(&out.join(format!("{name}.csv")), "start,end,value,unit,source\n")?),
                json: BufWriter::new(write(
                    &out.join(format!("{name}.json")),
                    &format!(
                        "{{\n  \"version\": 1,\n  \"type\": {},\n  \"unit\": {},\n  \"samples\": [",
                        serde_json::to_string(name)?,
                        serde_json::to_string(unit)?
                    ),
                )?),
                n: 0,
            }),
        };
        let fmt = "%Y-%m-%d %H:%M:%S";
        writeln!(f.csv, "{}", csv_row(&[&local(start, fmt), &local(end, fmt), &text, unit, source]))?;
        let s = Sample { start: rfc3339(start), end: rfc3339(end), value, source };
        let item = serde_json::to_string_pretty(&s)?.replace('\n', "\n    ");
        write!(f.json, "{}\n    {item}", if f.n == 0 { "" } else { "," })?;
        f.n += 1;
    }
    let Some(mut f) = files else { return Ok(0) };
    f.json.write_all(b"\n  ]\n}\n")?;
    f.csv.flush()?;
    f.json.flush()?;
    Ok(f.n)
}

fn daily(out: &Path, days: BTreeMap<NaiveDate, Day>) -> Result<()> {
    let mut csv = csv_row(&[
        "date",
        "steps",
        "distance_m",
        "active_energy_kcal",
        "flights",
        "exercise_min",
        "resting_heart_rate",
    ]);
    csv.push('\n');
    let mut rows = Vec::new();
    for (date, d) in days {
        // ponytail: the source with the highest total that day, so a phone and a watch that both count
        // steps do not add up. Health merges by source priority per time slot. Ceiling: a day split
        // between two devices is low. Upgrade: merge overlapping samples by source priority.
        let s: Vec<Option<f64>> = d.sums.iter().map(|m| m.values().copied().reduce(f64::max).map(round)).collect();
        let hr = (d.hr.1 > 0).then(|| round(d.hr.0 / d.hr.1 as f64));
        let n = |v: Option<f64>| v.map(|v| v.to_string()).unwrap_or_default();
        let date = date.format("%Y-%m-%d").to_string();
        csv.push_str(&csv_row(&[&date, &n(s[0]), &n(s[1]), &n(s[2]), &n(s[3]), &n(s[4]), &n(hr)]));
        csv.push('\n');
        rows.push(DayRow {
            date,
            steps: s[0],
            distance_m: s[1],
            active_energy_kcal: s[2],
            flights: s[3],
            exercise_min: s[4],
            resting_heart_rate: hr,
        });
    }
    write(&out.join("daily.csv"), &csv)?;
    write_json(&out.join("daily.json"), &DailyFile { days: rows })
}

/// GPX 1.1 track of one route series, in time order.
fn gpx(db: &Connection, path: &Path, name: &str, series: i64) -> Result<()> {
    let mut f = BufWriter::new(write(
        path,
        &format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<gpx version=\"1.1\" creator=\"ibt\" xmlns=\"http://www.topografix.com/GPX/1/1\">\n  <trk>\n    <name>{}</name>\n    <trkseg>\n",
            esc(name)
        ),
    )?);
    let mut q = db.prepare(
        "SELECT timestamp, latitude, longitude, altitude FROM location_series_data
         WHERE series_identifier = ?1 ORDER BY timestamp",
    )?;
    let mut rows = q.query([series])?;
    while let Some(r) = rows.next()? {
        // A point without a position is not a track point.
        let (Some(lat), Some(lon)) = (r.get::<_, Option<f64>>(1)?, r.get::<_, Option<f64>>(2)?) else { continue };
        write!(f, "      <trkpt lat=\"{lat}\" lon=\"{lon}\">")?;
        if let Some(ele) = r.get::<_, Option<f64>>(3)? {
            write!(f, "<ele>{ele}</ele>")?;
        }
        if let Some(t) = r.get::<_, Option<f64>>(0)?.and_then(cocoa) {
            write!(f, "<time>{}</time>", t.to_rfc3339_opts(SecondsFormat::Secs, true))?;
        }
        writeln!(f, "</trkpt>")?;
    }
    f.write_all(b"    </trkseg>\n  </trk>\n</gpx>\n")?;
    f.flush()?;
    Ok(())
}

/// Writes `workouts.csv`, `workouts.json` and, with `with_routes`, `routes/`. Returns the workout and route counts.
fn workouts(db: &Connection, out: &Path, sources: &HashMap<i64, String>, with_routes: bool) -> Result<(usize, usize)> {
    // A route sample is the source of an association whose destination is its workout.
    let mut routes = HashMap::new();
    if with_routes {
        let mut q = db.prepare(&format!(
            "SELECT a.destination_object_id, d.hfd_key FROM associations a
             JOIN samples r ON r.data_id = a.source_object_id AND r.data_type = {ROUTE}
             JOIN data_series d ON d.data_id = a.source_object_id ORDER BY a.ROWID"
        ))?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            routes.entry(r.get::<_, i64>(0)?).or_insert(r.get::<_, i64>(1)?);
        }
    }
    let stat = |types: &str| {
        format!(
            "(SELECT sum(x.quantity) FROM workout_statistics x JOIN workout_activities y ON y.ROWID = x.workout_activity_id
              WHERE y.owner_id = w.data_id AND x.data_type IN ({types}))"
        )
    };
    // Distance: walking and running (8) or cycling (83) statistics in m. Else `total_distance`, which is in km.
    let mut q = db.prepare(&format!(
        "SELECT w.data_id, s.start_date, s.end_date, a.activity_type, a.location_type, a.duration,
            COALESCE({}, w.total_distance * 1000), {}, p.source_id
         FROM workouts w JOIN samples s ON s.data_id = w.data_id
         LEFT JOIN workout_activities a ON a.ROWID =
            (SELECT ROWID FROM workout_activities WHERE owner_id = w.data_id ORDER BY is_primary_activity DESC, ROWID LIMIT 1)
         LEFT JOIN objects o ON o.data_id = w.data_id LEFT JOIN data_provenances p ON p.ROWID = o.provenance
         ORDER BY s.start_date, w.data_id",
        stat("8, 83"),
        stat("10")
    ))?;
    let mut csv =
        csv_row(&["start", "end", "duration_s", "activity", "distance_m", "energy_kcal", "source", "indoor", "route"]);
    csv.push('\n');
    let (mut list, mut used, mut n_routes) = (Vec::new(), HashSet::new(), 0);
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let start = r.get::<_, Option<f64>>(1)?.and_then(cocoa);
        let end = r.get::<_, Option<f64>>(2)?.and_then(cocoa);
        let activity = activity(r.get(3)?);
        let duration = r.get::<_, Option<f64>>(5)?.or_else(|| Some((end? - start?).num_seconds() as f64));
        let mut route = None;
        if let Some(&series) = routes.get(&id) {
            let stamp = start.map_or("unknown-date".into(), |d| local(Some(d), "%Y-%m-%d_%H%M%S"));
            let mut file = format!("routes/{stamp}-{activity}.gpx");
            // Two workouts can start in the same second.
            if !used.insert(file.clone()) {
                file = format!("routes/{stamp}-{activity}-{id}.gpx");
            }
            gpx(db, &out.join(&file), &activity, series)?;
            n_routes += 1;
            route = Some(file);
        }
        let w = Workout {
            start: rfc3339(start),
            end: rfc3339(end),
            duration_s: duration.map(round),
            activity,
            distance_m: r.get::<_, Option<f64>>(6)?.map(round),
            energy_kcal: r.get::<_, Option<f64>>(7)?.map(round),
            source: r.get::<_, Option<i64>>(8)?.and_then(|s| sources.get(&s)).cloned().unwrap_or_default(),
            // HKWorkoutSessionLocationType: 2 is indoor, 3 outdoor. It matches HKIndoorWorkout on real data.
            indoor: r.get::<_, Option<i64>>(4)? == Some(2),
            route,
        };
        let n = |v: Option<f64>| v.map(|v| v.to_string()).unwrap_or_default();
        let fmt = "%Y-%m-%d %H:%M:%S";
        csv.push_str(&csv_row(&[
            &local(start, fmt),
            &local(end, fmt),
            &n(w.duration_s),
            &w.activity,
            &n(w.distance_m),
            &n(w.energy_kcal),
            &w.source,
            if w.indoor { "yes" } else { "no" },
            w.route.as_deref().unwrap_or(""),
        ]));
        csv.push('\n');
        list.push(w);
    }
    write(&out.join("workouts.csv"), &csv)?;
    let n = list.len();
    write_json(&out.join("workouts.json"), &WorkoutsFile { workouts: list })?;
    Ok((n, n_routes))
}

pub struct Health;

impl Exporter for Health {
    fn name(&self) -> &'static str {
        "health"
    }

    fn db(&self) -> &'static str {
        DB
    }

    fn reads(&self) -> &'static [&'static str] {
        &[DB, SOURCES]
    }

    fn export(&self, src: &Source, out: &Path, _: &Names) -> Result<String> {
        let Some(path) = src.sqlite(DB)? else { return Ok("not in this backup".into()) };
        let db = Connection::open(path)?;
        let mut sources = HashMap::new();
        if let Some(p) = src.sqlite(SOURCES)? {
            let s = Connection::open(p)?;
            let mut q = s.prepare("SELECT ROWID, name FROM sources WHERE name IS NOT NULL")?;
            let mut rows = q.query([])?;
            while let Some(r) = rows.next()? {
                sources.insert(r.get::<_, i64>(0)?, r.get::<_, String>(1)?);
            }
        }
        // ponytail: series points inside a sample (heart rate during a workout) are not exported.
        // Upgrade: read `quantity_sample_series` and write them beside the sample.
        let mut days = BTreeMap::new();
        let (mut total, mut types) = (0, 0);
        for t in TYPES {
            let n = samples(&db, out, t, &sources, &mut days)?;
            total += n;
            types += (n > 0) as usize;
        }
        daily(out, days)?;
        // Older iOS versions do not have every table.
        let has = |tables: &[&str]| -> Result<bool> {
            let q = "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1";
            for t in tables {
                if db.query_row(q, [t], |r| r.get::<_, i64>(0))? == 0 {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        let w = match has(&["workouts", "workout_activities", "workout_statistics"])? {
            true => Some(workouts(&db, out, &sources, has(&["associations", "data_series", "location_series_data"])?)?),
            false => None,
        };
        let known: Vec<String> = TYPES.iter().map(|t| t.0).chain([WORKOUT, ROUTE]).map(|i| i.to_string()).collect();
        let unknown: i64 = db.query_row(
            &format!("SELECT count(DISTINCT data_type) FROM samples WHERE data_type NOT IN ({})", known.join(", ")),
            [],
            |r| r.get(0),
        )?;
        Ok(match w {
            Some((w, r)) => {
                format!("{total} samples in {types} types, {w} workouts ({r} routes), {unknown} unknown types skipped")
            }
            None => format!(
                "{total} samples in {types} types, {unknown} unknown types skipped, workouts not in this backup"
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The numbers seen on a real backup, with the statistics that confirm them: walking has
    /// walking distance and routes, cycling has cycling distance, strength has no distance.
    #[test]
    fn activity_names() {
        let names: Vec<_> = [13, 37, 50, 52, 61, 84, 81, 3000, 9999].map(|n| activity(Some(n))).into();
        assert_eq!(
            names,
            [
                "cycling",
                "running",
                "traditional_strength_training",
                "walking",
                "downhill_skiing",
                "underwater_diving",
                "81",
                "other",
                "9999"
            ]
        );
        let mut ids: Vec<_> = TYPES.iter().map(|t| t.0).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), TYPES.len(), "a type number is in the table twice");
    }
}
