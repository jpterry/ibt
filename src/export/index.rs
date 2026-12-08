//! `OUT/index.html` and `OUT/index.json`: one page that links every export in OUT, with its counts.

use std::{collections::BTreeMap, fs, io::Read, path::Path};

use anyhow::Result;
use clap::ValueEnum;
use minijinja::{Environment, Value as Html, context};
use serde::Serialize;
use serde_json::Value;

use super::{Data, href, write, write_json};

/// The page's first line. `export` replaces only an `index.html` that starts with it.
const MARK: &str = "<!-- ibt export index -->";

#[derive(Serialize)]
struct Export {
    #[serde(rename = "type")]
    kind: &'static str,
    path: String,
    counts: BTreeMap<&'static str, usize>,
    /// Calendar `.ics` files: the page links each one.
    #[serde(skip)]
    files: Vec<String>,
}

#[derive(Serialize)]
struct Index {
    exports: Vec<Export>,
}

/// Rewrites the index from every type folder in OUT, not only this run's.
/// Leaves OUT alone when it has no type folder, or an index that `export` did not write.
pub(super) fn write_index(out: &Path) -> Result<()> {
    let exports: Vec<_> = Data::value_variants()
        .iter()
        .filter(|d| out.join(d.exporter().name()).is_dir())
        .map(|d| entry(*d, &out.join(d.exporter().name())))
        .collect();
    if exports.is_empty() {
        return Ok(());
    }
    let (html, json) = (out.join("index.html"), out.join("index.json"));
    // Only the first bytes: an unknown index.html can be large.
    let mut head = vec![0; MARK.len()];
    let ours = fs::File::open(&html).and_then(|mut f| f.read_exact(&mut head)).is_ok() && head == MARK.as_bytes();
    // symlink_metadata: a dangling link is still someone else's file.
    let exists = |p: &Path| p.symlink_metadata().is_ok();
    // JSON has no comment for a marker, so ours is a plain file with our shape. Without this,
    // a user's index.json beside an old page of ours would be deleted.
    let json_ours = match json.symlink_metadata() {
        Err(_) => true,
        Ok(m) => {
            m.is_file()
                && fs::read(&json)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .is_some_and(|v| v["version"] == 1 && v["exports"].is_array())
        }
    };
    let ours = ours && json_ours;
    if !ours && (exists(&html) || exists(&json)) {
        eprintln!("index: not written: OUT has an index file that export did not write");
        return Ok(());
    }
    if ours {
        for p in [&html, &json] {
            match fs::remove_file(p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
    }
    let mut env = Environment::new();
    // The `.html` name turns auto-escape on.
    env.add_template("out-index.html", include_str!("templates/out-index.html"))?;
    let rows: Vec<_> = exports
        .iter()
        .map(|e| {
            let counts: Vec<_> = e.counts.iter().map(|(k, n)| format!("{n} {}", k.replace('_', " "))).collect();
            // `href` already encoded what auto-escape would; escaping again would also turn `/` into `&#x2f;`.
            let files: Vec<_> = e
                .files
                .iter()
                .map(|f| context! { name => f, href => Html::from_safe_string(format!("{}{}", e.path, href(f))) })
                .collect();
            context! { name => e.kind, href => Html::from_safe_string(e.path.clone()), counts => counts.join(", "), files }
        })
        .collect();
    write(&html, &env.get_template("out-index.html")?.render(context! { exports => rows })?)?;
    write_json(&json, &Index { exports })
}

/// The main file and the counts of one type folder, from the JSON its exporter wrote.
/// A JSON file that is missing or cannot be read counts as empty.
fn entry(d: Data, dir: &Path) -> Export {
    let name = d.exporter().name();
    let json = |f: &str| -> Value {
        fs::read(dir.join(f)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    };
    let len = |v: &Value| v.as_array().map_or(0, Vec::len);
    let items = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let mut files = vec![];
    let (main, counts) = match d {
        Data::Contacts => ("contacts.vcf", vec![("contacts", len(&json("contacts.json")["contacts"]))]),
        Data::Messages | Data::Whatsapp => {
            let c = items(&json("index.json")["conversations"]);
            let messages = c.iter().map(|c| c["messages"].as_u64().unwrap_or(0) as usize).sum();
            ("index.html", vec![("conversations", c.len()), ("messages", messages)])
        }
        Data::Calendar | Data::Reminders => {
            // One `<stem>.json` beside each `<stem>.ics`. Sorted, so the page does not depend on the file system.
            let mut stems: Vec<_> = fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| e.file_name().to_str()?.strip_suffix(".json").map(String::from))
                .collect();
            stems.sort();
            let (lists, items) = match d {
                Data::Calendar => ("calendars", "events"),
                _ => ("lists", "reminders"),
            };
            let events = stems.iter().map(|s| len(&json(&format!("{s}.json"))[items])).sum();
            files = stems.iter().map(|s| format!("{s}.ics")).filter(|f| dir.join(f).is_file()).collect();
            ("", vec![(lists, stems.len()), (items, events)])
        }
        Data::Calls => ("calls.csv", vec![("calls", len(&json("calls.json")["calls"]))]),
        Data::Voicemail => ("voicemail.csv", vec![("voicemails", len(&json("voicemail.json")["voicemails"]))]),
        Data::Notes => {
            let notes = items(&json("index.json")["folders"]).iter().map(|f| len(&f["notes"])).sum();
            ("index.html", vec![("notes", notes)])
        }
        Data::VoiceMemos => ("voice-memos.csv", vec![("voice_memos", len(&json("voice-memos.json")["voice_memos"]))]),
        Data::Safari => {
            let b = json("bookmarks.json");
            let (mut marks, mut folders) = (0, 0);
            let mut todo = items(&b["bookmarks"]);
            while let Some(n) = todo.pop() {
                match n.get("children") {
                    Some(c) => {
                        folders += 1;
                        todo.extend(items(c));
                    }
                    None => marks += 1,
                }
            }
            let mut counts =
                vec![("bookmarks", marks), ("folders", folders), ("reading_list", len(&b["reading_list"]))];
            if dir.join("history.json").is_file() {
                counts.push(("history_visits", len(&json("history.json")["visits"])));
            }
            ("bookmarks.html", counts)
        }
        Data::Health => {
            // A type file can be hundreds of MB: count its samples without keeping them.
            #[derive(serde::Deserialize)]
            struct Samples {
                samples: Vec<serde::de::IgnoredAny>,
            }
            let count = |p: &Path| -> Option<usize> {
                let f = std::io::BufReader::new(fs::File::open(p).ok()?);
                serde_json::from_reader::<_, Samples>(f).ok().map(|s| s.samples.len())
            };
            let per_type: Vec<_> = fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.extension().is_some_and(|x| x == "json")
                        && !matches!(p.file_stem().and_then(|s| s.to_str()), Some("daily" | "workouts"))
                })
                .collect();
            let samples = per_type.iter().filter_map(|p| count(p)).sum();
            let counts = vec![
                ("samples", samples),
                ("types", per_type.len()),
                ("workouts", len(&json("workouts.json")["workouts"])),
            ];
            ("daily.csv", counts)
        }
        Data::Passwords => ("passwords.csv", vec![("passwords", len(&json("passwords.json")["passwords"]))]),
        Data::Photos => {
            let p = items(&json("photos.json")["photos"]);
            let videos = p.iter().filter(|p| p["kind"] == "video").count();
            ("photos.csv", vec![("photos", p.len() - videos), ("videos", videos)])
        }
    };
    Export { kind: name, path: format!("{name}/{main}"), counts: counts.into_iter().collect(), files }
}
