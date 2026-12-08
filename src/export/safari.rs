//! Safari bookmarks as a Netscape bookmark file plus JSON, with the Reading List as one folder,
//! and the browsing history as CSV and JSON.

use std::{collections::HashMap, path::Path};

use anyhow::Result;
use chrono::Local;
use rusqlite::Connection;
use serde::Serialize;

use super::notes::safe_url;
use super::{Exporter, Names, cocoa, csv_row, rfc3339, write, write_json};
use crate::source::Source;

const DB: &str = "HomeDomain/Library/Safari/Bookmarks.db";
const HISTORY: &str = "HomeDomain/Library/Safari/History.db";

#[derive(Serialize, Clone)]
struct Node {
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    children: Option<Vec<Node>>,
}

#[derive(Serialize)]
struct ReadingItem {
    title: String,
    url: String,
    read: bool,
}

#[derive(Serialize)]
struct BookmarksFile {
    bookmarks: Vec<Node>,
    reading_list: Vec<ReadingItem>,
}

#[derive(Serialize)]
struct Visit {
    date: Option<String>,
    title: String,
    url: String,
    loaded: bool,
}

#[derive(Serialize)]
struct HistoryFile {
    visits: Vec<Visit>,
}

/// Writes `history.csv` and `history.json`. None when the backup has no `History.db`.
fn history(src: &Source, out: &Path) -> Result<Option<usize>> {
    let Some(path) = src.sqlite(HISTORY)? else { return Ok(None) };
    let db = Connection::open(path)?;
    let mut q = db.prepare(
        "SELECT v.visit_time, v.title, i.url, v.load_successful FROM history_visits v
         JOIN history_items i ON i.id = v.history_item ORDER BY v.visit_time, v.id",
    )?;
    let mut csv = csv_row(&["date", "title", "url", "loaded"]);
    csv.push('\n');
    let mut visits = Vec::new();
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let when = r.get::<_, Option<f64>>(0)?.and_then(cocoa);
        let title = r.get::<_, Option<String>>(1)?.unwrap_or_default();
        let url = r.get::<_, Option<String>>(2)?.unwrap_or_default();
        let loaded = r.get::<_, Option<i64>>(3)?.unwrap_or(0) != 0;
        let date = when.map(|d| d.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
        csv.push_str(&csv_row(&[&date, &title, &url, if loaded { "yes" } else { "no" }]));
        csv.push('\n');
        visits.push(Visit { date: rfc3339(when), title, url, loaded });
    }
    write(&out.join("history.csv"), &csv)?;
    let n = visits.len();
    write_json(&out.join("history.json"), &HistoryFile { visits })?;
    Ok(Some(n))
}

struct Row {
    id: i64,
    special: i64,
    folder: bool,
    title: String,
    url: String,
    hidden: bool,
    read: bool,
}

/// Counts bookmarks and folders as it builds the tree.
fn build(kids: &HashMap<i64, Vec<Row>>, id: i64, counts: &mut (usize, usize)) -> Vec<Node> {
    walk(kids, id, counts, &mut vec![id])
}

/// `path` holds the folders above this one: a corrupt parent loop must not recurse forever.
fn walk(kids: &HashMap<i64, Vec<Row>>, id: i64, counts: &mut (usize, usize), path: &mut Vec<i64>) -> Vec<Node> {
    let mut out = Vec::new();
    for r in kids.get(&id).into_iter().flatten() {
        if path.contains(&r.id) {
            continue;
        }
        if !r.folder {
            if r.url.is_empty() {
                continue;
            }
            counts.0 += 1;
            out.push(Node { title: r.title.clone(), url: Some(r.url.clone()), children: None });
            continue;
        }
        path.push(r.id);
        let children = walk(kids, r.id, counts, path);
        path.pop();
        // An unknown special folder with nothing in it is Safari's own scaffolding.
        if r.special > 2 && children.is_empty() {
            continue;
        }
        counts.1 += 1;
        out.push(Node { title: r.title.clone(), url: None, children: Some(children) });
    }
    out
}

fn html(nodes: &[Node], depth: usize, s: &mut String) {
    let pad = "    ".repeat(depth);
    s.push_str(&format!("{pad}<DL><p>\n"));
    for n in nodes {
        match (&n.children, &n.url) {
            (Some(c), _) => {
                s.push_str(&format!("{pad}    <DT><H3>{}</H3>\n", esc(&n.title)));
                html(c, depth + 1, s);
            }
            // A javascript: URL is data, not a link a browser would run on import.
            (_, Some(u)) if !safe_url(u) => s.push_str(&format!("{pad}    <DT>{} ({})\n", esc(&n.title), esc(u))),
            (_, Some(u)) => s.push_str(&format!("{pad}    <DT><A HREF=\"{}\">{}</A>\n", esc(u), esc(&n.title))),
            _ => {}
        }
    }
    s.push_str(&format!("{pad}</DL><p>\n"));
}

/// Not `notes::esc`: that one turns every `/` into an entity, which makes URLs unreadable.
pub(super) fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

pub struct Safari;

impl Exporter for Safari {
    fn name(&self) -> &'static str {
        "safari"
    }

    fn db(&self) -> &'static str {
        DB
    }

    fn reads(&self) -> &'static [&'static str] {
        &[DB, HISTORY]
    }

    fn export(&self, src: &Source, out: &Path, _: &Names) -> Result<String> {
        let Some(path) = src.sqlite(DB)? else { return Ok("not in this backup".into()) };
        let db = Connection::open(path)?;
        let mut q = db.prepare(
            "SELECT id, parent, special_id, type, title, url, hidden, read FROM bookmarks
             WHERE COALESCE(deleted, 0) = 0 AND parent IS NOT NULL ORDER BY order_index, id",
        )?;
        let mut kids: HashMap<i64, Vec<Row>> = HashMap::new();
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let text = |i| r.get::<_, Option<String>>(i).ok().flatten().unwrap_or_default();
            let int = |i| r.get::<_, Option<i64>>(i).ok().flatten().unwrap_or(0);
            let row = Row {
                id: int(0),
                special: int(2),
                folder: int(3) == 1,
                title: text(4),
                url: text(5),
                hidden: int(6) != 0,
                read: int(7) != 0,
            };
            // Hidden folders are Safari's internals unless they are one of its special folders.
            if row.folder && row.hidden && row.special == 0 {
                continue;
            }
            kids.entry(int(1)).or_default().push(row);
        }
        // Reading List items come out of the tree and go into their own list.
        let reading_id = kids.get(&0).and_then(|v| v.iter().find(|r| r.folder && r.special == 3)).map(|r| r.id);
        let reading_list: Vec<ReadingItem> = reading_id
            .and_then(|id| kids.get(&id))
            .into_iter()
            .flatten()
            .filter(|r| !r.folder && !r.url.is_empty())
            .map(|r| ReadingItem { title: r.title.clone(), url: r.url.clone(), read: r.read })
            .collect();
        if let Some(v) = kids.get_mut(&0) {
            v.retain(|r| Some(r.id) != reading_id);
            for r in v.iter_mut() {
                match r.special {
                    1 => r.title = "Favorites".into(),
                    2 => r.title = "Bookmarks Menu".into(),
                    _ => {}
                }
            }
        }
        let mut counts = (0, 0);
        let bookmarks = build(&kids, 0, &mut counts);

        let mut page = String::from(
            "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n<TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n",
        );
        let mut all = bookmarks.clone();
        all.push(Node {
            title: "Reading List".into(),
            url: None,
            children: Some(
                reading_list
                    .iter()
                    .map(|r| Node { title: r.title.clone(), url: Some(r.url.clone()), children: None })
                    .collect(),
            ),
        });
        html(&all, 0, &mut page);
        write(&out.join("bookmarks.html"), &page)?;
        let n = reading_list.len();
        write_json(&out.join("bookmarks.json"), &BookmarksFile { bookmarks, reading_list })?;
        let mut line = format!("{} bookmarks in {} folders, {n} in the Reading List", counts.0, counts.1);
        if let Some(v) = history(src, out)? {
            line.push_str(&format!(", {v} history visits"));
        }
        Ok(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64, folder: bool) -> Row {
        Row { id, special: 0, folder, title: format!("t{id}"), url: "https://x/".into(), hidden: false, read: false }
    }

    /// Row 0 is the child of row 5 and row 5 is the child of row 0: a corrupt database.
    #[test]
    fn parent_cycle_ends() {
        let mut kids = HashMap::new();
        kids.insert(0, vec![row(5, true), row(6, false)]);
        kids.insert(5, vec![row(0, true)]);
        let mut counts = (0, 0);
        let nodes = build(&kids, 0, &mut counts);
        assert_eq!(counts, (1, 1));
        assert_eq!(nodes.len(), 2);
    }
}
