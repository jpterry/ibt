//! The page and JSON writer that chat exports share.

use std::path::Path;

use anyhow::Result;
use chrono::DateTime;
use minijinja::{Environment, context};
use serde::Serialize;

use super::{href, write, write_json};

/// One conversation: its `conversation.json`, and the data of its page.
#[derive(Serialize)]
pub(super) struct Conversation {
    #[serde(skip)]
    pub(super) folder: String,
    pub(super) title: String,
    pub(super) participants: Vec<String>,
    /// Raw date of the newest message, for the index order.
    #[serde(skip)]
    pub(super) last: i64,
    pub(super) messages: Vec<Msg>,
}

/// The templates format `date` and `path` for display with the `local` and `href` filters,
/// so the same record is the JSON and the page data.
#[derive(Serialize)]
pub(super) struct Msg {
    pub(super) date: Option<String>,
    pub(super) from_me: bool,
    pub(super) sender: String,
    pub(super) text: String,
    pub(super) unsent: bool,
    pub(super) system: bool,
    pub(super) reactions: Vec<Reaction>,
    pub(super) attachments: Vec<File>,
}

#[derive(Serialize, Clone, PartialEq)]
pub(super) struct Reaction {
    pub(super) emoji: String,
    pub(super) sender: String,
}

#[derive(Serialize)]
pub(super) struct File {
    /// `None` when the file was not copied, so the JSON never points at a file that is not there.
    pub(super) path: Option<String>,
    pub(super) name: String,
    pub(super) kind: &'static str,
    pub(super) missing: bool,
}

#[derive(Serialize)]
struct Index<'a> {
    conversations: Vec<IndexRow<'a>>,
}

#[derive(Serialize)]
struct IndexRow<'a> {
    title: &'a str,
    path: String,
    messages: usize,
    last: Option<String>,
}

/// Writes each conversation's page and conversation.json, then index.html and index.json.
pub(super) fn write_chats(out: &Path, convs: Vec<Conversation>, pages: (&str, &str)) -> Result<()> {
    // ponytail: templates are built in. Upgrade path: a `--templates DIR` flag that loads these two names from DIR.
    let mut env = Environment::new();
    env.add_filter("local", local);
    // `href` encodes every character auto-escape would, and auto-escape would also turn `/` into `&#x2f;`.
    env.add_filter("href", |s: String| minijinja::Value::from_safe_string(href(&s)));
    env.add_template("conversation.html", pages.0)?;
    env.add_template("index.html", pages.1)?;
    let mut index: Vec<&Conversation> = convs.iter().collect();
    index.sort_by(|a, b| b.last.cmp(&a.last).then(a.folder.cmp(&b.folder)));
    let (mut rows, mut json) = (vec![], vec![]);
    for c in &index {
        let page = env.get_template("conversation.html")?.render(minijinja::value::Serde(c))?;
        write(&out.join(&c.folder).join("index.html"), &page)?;
        write_json(&out.join(&c.folder).join("conversation.json"), c)?;
        let last = c.messages.last().and_then(|m| m.date.clone());
        rows.push(context! { href => href(&c.folder), title => &c.title, count => c.messages.len(), last => local(last.clone()) });
        json.push(IndexRow {
            title: &c.title,
            path: format!("{}/conversation.json", c.folder),
            messages: c.messages.len(),
            last,
        });
    }
    write(&out.join("index.html"), &env.get_template("index.html")?.render(context! { conversations => rows })?)?;
    write_json(&out.join("index.json"), &Index { conversations: json })?;
    Ok(())
}

/// An RFC 3339 local time shown to the minute, as the pages show it.
fn local(d: Option<String>) -> String {
    let d = d.and_then(|d| DateTime::parse_from_rfc3339(&d).ok());
    d.map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}
