//! Messages as HTML: one folder per conversation, with its attachments beside it.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::Write as _,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use anyhow::Result;
use chrono::Local;
use imessage_database::{
    message_types::variants::{Tapback, TapbackAction, Variant},
    tables::{
        attachment::{Attachment, MediaType},
        capabilities::Capabilities,
        chat::Chat,
        chat_handle::ChatToHandle,
        handle::{Handle, HandleGroups},
        messages::Message,
        table::get_connection,
    },
    util::query_context::QueryContext,
};
use minijinja::{Environment, Value, context};

use super::{Data, Names, safe_name};
use crate::source::Source;

/// One conversation's page, before rendering.
struct Conversation {
    folder: String,
    title: String,
    people: Vec<String>,
    /// Raw date of the newest message, for the index order.
    last: i64,
    messages: Vec<Value>,
}

pub fn export(src: &Source, out: &Path, names: &Names) -> Result<String> {
    let Some(path) = src.sqlite(Data::Messages.db())? else { return Ok("not in this backup".into()) };
    let db = get_connection(&path)?;
    let caps = Capabilities::determine(&db)?;
    let handles = Handle::load(&db)?;
    let groups = HandleGroups::from_rows(&handles).finalize();
    let ids = Handle::ids_by_rowid(handles);
    let chats = Chat::by_rowid(&db)?;
    let members = ChatToHandle::participants_by_chat(&db)?;
    // Merge the chats of one conversation (iMessage and SMS, split rows) the way imessage-exporter does.
    let merged = ChatToHandle::dedupe(&members, &ChatToHandle::get_chat_lookup_map(&db)?, &groups, &chats);
    // The lowest chat rowid stands for its merged conversation. A chat dedupe left out stands for itself.
    let mut lowest: HashMap<i32, i32> = HashMap::new();
    for (&chat, &conv) in &merged {
        let l = lowest.entry(conv).or_insert(chat);
        *l = (*l).min(chat);
    }
    let rep = |chat: i32| merged.get(&chat).and_then(|c| lowest.get(c)).copied().unwrap_or(chat);
    let mut group: BTreeMap<i32, BTreeSet<i32>> = BTreeMap::new();
    for &chat in chats.keys() {
        group.entry(rep(chat)).or_default().insert(chat);
    }
    // The conversation of a message: `None` when it has no chat, or its chat id has no `chat` row.
    let conv_of = |m: &Message| m.chat_rowid().map(rep).and_then(|r| group.get_key_value(&r));

    let who = |handle: i32| -> String {
        let id = ids.get(&handle).map_or("", String::as_str);
        names.get(id).unwrap_or(id).to_string()
    };
    let sender = |m: &Message| if m.is_from_me() { "Me".to_string() } else { who(m.handle_id.unwrap_or(0)) };

    let query = QueryContext::default();
    let mut stmt = Message::stream_rows(&db, &caps, &query)?;
    let mut msgs = Message::rows(&mut stmt, [])?.collect::<Result<Vec<_>, _>>()?;
    // The query sorts by date only. Rowid breaks ties, so a backup and its extract agree.
    msgs.sort_by_key(|m| (m.date, m.rowid));
    // A row joined to two chats of one merged conversation comes twice, side by side after the sort. Keep one.
    msgs.dedup_by(|a, b| a.rowid == b.rowid && conv_of(a) == conv_of(b));

    // Tapbacks by target GUID, in date order: a removal cancels the earlier add.
    let mut reactions: HashMap<String, Vec<String>> = HashMap::new();
    for m in &msgs {
        let (Variant::Tapback(_, action, kind), Some((_, target))) = (m.variant(), m.clean_associated_guid()) else {
            continue;
        };
        let r = format!("{} {}", emoji(&kind), sender(m));
        let list = reactions.entry(target.to_string()).or_default();
        match action {
            TapbackAction::Added => list.push(r),
            TapbackAction::Removed => list.retain(|x| *x != r),
        }
    }

    // `None` holds the messages with no known chat, as imessage-exporter's "Orphaned" does.
    let mut convs: BTreeMap<Option<i32>, Conversation> = BTreeMap::new();
    let (mut count, mut attached, mut missing, mut failed) = (0, 0, 0, 0);
    for m in msgs.iter().filter(|m| !m.is_tapback()) {
        let found = conv_of(m);
        let conv = convs.entry(found.map(|(&id, _)| id)).or_insert_with(|| {
            let Some((id, chats_in)) = found else {
                let title = "Orphaned".to_string();
                return Conversation { folder: safe_name(&title), title, people: vec![], last: 0, messages: vec![] };
            };
            let people = people(chats_in, &members, &who);
            let title = title(chats_in, &chats, &people);
            Conversation { folder: format!("{}-{id}", safe_name(&title)), title, people, last: 0, messages: vec![] }
        });
        let mut files = vec![];
        for a in Attachment::from_message(&db, m, &caps)? {
            let name = a
                .filename()
                .and_then(|f| Path::new(f).file_name())
                .map_or("attachment".into(), |n| n.to_string_lossy());
            let file = format!("{}-{}", a.rowid, safe_name(&name));
            let dest = out.join(&conv.folder).join("attachments").join(&file);
            attached += 1;
            let copied = match a.filename.as_deref().and_then(source_name).map(|from| src.copy_to(&from, &dest)) {
                Some(Ok(true)) => true,
                Some(Err(e)) => {
                    // The error text can hold a path, so print only its kind.
                    let kind = e.root_cause().downcast_ref::<std::io::Error>().map(|e| format!("{:?}", e.kind()));
                    eprintln!(
                        "messages: attachment {}: {}",
                        a.rowid,
                        kind.as_deref().unwrap_or("cannot read or decrypt")
                    );
                    failed += 1;
                    false
                }
                _ => {
                    missing += 1;
                    false
                }
            };
            let kind = match a.mime_type() {
                MediaType::Image(_) => "image",
                MediaType::Video(_) => "video",
                MediaType::Audio(_) => "audio",
                _ => "other",
            };
            files.push(context! { href => href(&file), name => name, kind => kind, missing => !copied });
        }
        // U+FFFC marks where an attachment sits in the text; the attachment shows below instead.
        let text = m.text.as_deref().unwrap_or("").replace('\u{FFFC}', "");
        conv.last = conv.last.max(m.date);
        conv.messages.push(context! {
            date => local(m),
            from_me => m.is_from_me(),
            sender => sender(m),
            text => text.trim(),
            // ponytail: an edited message shows its final text only, not its history.
            unsent => m.is_fully_unsent(),
            reactions => reactions.get(&m.guid).cloned().unwrap_or_default(),
            attachments => files,
        });
        count += 1;
    }

    // ponytail: templates are built in. Upgrade path: a `--templates DIR` flag that loads these two names from DIR.
    let mut env = Environment::new();
    env.add_template("conversation.html", include_str!("templates/conversation.html"))?;
    env.add_template("index.html", include_str!("templates/index.html"))?;
    let mut index: Vec<&Conversation> = convs.values().collect();
    index.sort_by(|a, b| b.last.cmp(&a.last).then(a.folder.cmp(&b.folder)));
    let mut rows = vec![];
    for c in &index {
        let page = env.get_template("conversation.html")?.render(context! {
            title => &c.title, participants => &c.people, messages => &c.messages,
        })?;
        write(&out.join(&c.folder).join("index.html"), &page)?;
        let last = c.messages.last().and_then(|m| m.get_attr("date").ok()).unwrap_or_default();
        rows.push(context! { href => href(&c.folder), title => &c.title, count => c.messages.len(), last => last });
    }
    write(&out.join("index.html"), &env.get_template("index.html")?.render(context! { conversations => rows })?)?;
    Ok(format!(
        "{} conversations, {count} messages, {attached} attachments ({missing} missing, {failed} failed)",
        convs.len()
    ))
}

/// Participant names of the merged chats, sorted, each once.
fn people(chats_in: &BTreeSet<i32>, members: &HashMap<i32, BTreeSet<i32>>, who: &dyn Fn(i32) -> String) -> Vec<String> {
    let all: BTreeSet<String> =
        chats_in.iter().flat_map(|c| members.get(c).into_iter().flatten().map(|&h| who(h))).collect();
    all.into_iter().filter(|p| !p.is_empty()).collect()
}

/// The first display name among the merged chats, else the participants, else the chat identifier.
fn title(chats_in: &BTreeSet<i32>, chats: &HashMap<i32, Chat>, people: &[String]) -> String {
    if let Some(n) = chats_in.iter().find_map(|c| chats.get(c)?.display_name()) {
        return n.to_string();
    }
    match people.is_empty() {
        false => people.join(", "),
        true => chats_in.iter().find_map(|c| chats.get(c)).map_or(String::new(), |c| c.name().to_string()),
    }
}

/// DOMAIN/PATH of an attachment. iOS stores it under the home folder, which is MediaDomain in a backup.
fn source_name(filename: &str) -> Option<String> {
    let rest = filename.strip_prefix("~/").or_else(|| filename.strip_prefix("/var/mobile/"))?;
    Some(format!("MediaDomain/{rest}"))
}

/// A path component as a relative URL. `safe_name` already removed `/`; these are the characters
/// that would end the URL or the attribute early. Encoding them also leaves auto-escape nothing to do.
fn href(name: &str) -> String {
    let mut s = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            '%' | '#' | '?' | '"' | '\'' | '<' | '>' | '&' => s.push_str(&format!("%{:02X}", c as u32)),
            _ => s.push(c),
        }
    }
    s
}

fn emoji(t: &Tapback) -> String {
    match t {
        Tapback::Loved => "❤️".into(),
        Tapback::Liked => "👍".into(),
        Tapback::Disliked => "👎".into(),
        Tapback::Laughed => "😂".into(),
        Tapback::Emphasized => "‼️".into(),
        Tapback::Questioned => "❓".into(),
        Tapback::Emoji(Some(e)) => e.to_string(),
        Tapback::Emoji(None) => "emoji".into(),
        Tapback::Sticker => "sticker".into(),
    }
}

/// Local time, minutes precision.
fn local(m: &Message) -> String {
    m.date().map(|d| d.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

/// Plaintext: owner only, and never over an existing file.
fn write(path: &Path, s: &str) -> Result<()> {
    std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    f.write_all(s.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_paths() {
        assert_eq!(source_name("~/Library/SMS/a.jpg").as_deref(), Some("MediaDomain/Library/SMS/a.jpg"));
        assert_eq!(source_name("/var/mobile/Library/SMS/a.jpg").as_deref(), Some("MediaDomain/Library/SMS/a.jpg"));
        assert_eq!(source_name("/private/x"), None);
        assert_eq!(href("a b#1?.jpg"), "a b%231%3F.jpg");
        assert_eq!(href("50%\"'<>&"), "50%25%22%27%3C%3E%26");
    }
}
