//! WhatsApp chats as HTML and JSON, in the same layout as `messages`.

use std::{
    collections::{BTreeSet, HashMap},
    path::{Component, Path},
};

use anyhow::Result;
use rusqlite::{Connection, types::Value};

use super::{
    Copies, Exporter, Names,
    chat::{Conversation, File, Msg, write_chats},
    cocoa, num, rfc3339, safe_name,
};
use crate::source::Source;

const DOMAIN: &str = "AppDomainGroup-group.net.whatsapp.WhatsApp.shared";
const DB: &str = "AppDomainGroup-group.net.whatsapp.WhatsApp.shared/ChatStorage.sqlite";
/// Image, video, audio, document, GIF, sticker: a message of these types with no file shows as missing.
const MEDIA_TYPES: [i64; 6] = [1, 2, 3, 8, 11, 15];

pub struct Whatsapp;

impl Exporter for Whatsapp {
    fn name(&self) -> &'static str {
        "whatsapp"
    }

    fn db(&self) -> &'static str {
        DB
    }

    fn reads(&self) -> &'static [&'static str] {
        &[DB, "AppDomainGroup-group.net.whatsapp.WhatsApp.shared/Message/"]
    }

    fn export(&self, src: &Source, out: &Path, names: &Names) -> Result<String> {
        export(src, out, names)
    }
}

struct Member {
    chat: Option<i64>,
    jid: String,
    contact: Option<String>,
    first: Option<String>,
}

struct Media {
    path: Option<String>,
    title: Option<String>,
    lat: Option<f64>,
    lon: Option<f64>,
    vcard: Option<String>,
}

/// Every row of `sql`, each column as a raw value.
fn rows(db: &Connection, sql: &str) -> Result<Vec<Vec<Value>>> {
    let mut q = db.prepare(sql)?;
    let n = q.column_count();
    let rows = q.query_map([], |r| (0..n).map(|i| r.get::<_, Value>(i)).collect())?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Text or a blob as text. Empty counts as not set.
fn text(v: &Value) -> Option<String> {
    let s = match v {
        Value::Text(t) => t.clone(),
        Value::Blob(b) => String::from_utf8_lossy(b).into_owned(),
        _ => return None,
    };
    (!s.is_empty()).then_some(s)
}

fn int(v: &Value) -> Option<i64> {
    num(v).map(|n| n as i64)
}

fn export(src: &Source, out: &Path, names: &Names) -> Result<String> {
    let Some(path) = src.sqlite(DB)? else { return Ok("not in this backup".into()) };
    let db = Connection::open(path)?;
    let push: HashMap<String, String> = rows(&db, "SELECT ZJID, ZPUSHNAME FROM ZWAPROFILEPUSHNAME")?
        .iter()
        .filter_map(|r| Some((text(&r[0])?, text(&r[1])?)))
        .collect();
    let members: HashMap<i64, Member> =
        rows(&db, "SELECT Z_PK, ZCHATSESSION, ZMEMBERJID, ZCONTACTNAME, ZFIRSTNAME FROM ZWAGROUPMEMBER")?
            .iter()
            .filter_map(|r| {
                let m = Member { chat: int(&r[1]), jid: text(&r[2])?, contact: text(&r[3]), first: text(&r[4]) };
                Some((int(&r[0])?, m))
            })
            .collect();
    let media: HashMap<i64, Media> =
        rows(&db, "SELECT Z_PK, ZMEDIALOCALPATH, ZTITLE, ZLATITUDE, ZLONGITUDE, ZVCARDNAME FROM ZWAMEDIAITEM")?
            .iter()
            .filter_map(|r| {
                let m = Media {
                    path: text(&r[1]),
                    title: text(&r[2]),
                    lat: num(&r[3]),
                    lon: num(&r[4]),
                    vcard: text(&r[5]),
                };
                Some((int(&r[0])?, m))
            })
            .collect();

    // Only a phone JID is looked up in contacts: the digits of an `@lid` id are not a phone number.
    let contact = |jid: &str| Some(names.get(&format!("+{}", jid.strip_suffix("@s.whatsapp.net")?))?.to_string());
    let person = |jid: &str, member: Option<&Member>, msg_push: Option<String>| -> String {
        contact(jid)
            .or_else(|| member.and_then(|m| m.contact.clone().or_else(|| m.first.clone())))
            .or_else(|| push.get(jid).cloned())
            .or(msg_push)
            .unwrap_or_else(|| jid.strip_suffix("@s.whatsapp.net").map_or(jid.to_string(), |n| format!("+{n}")))
    };

    // Chat pk -> (conversation, JID).
    let mut chats: HashMap<i64, (Conversation, String)> = HashMap::new();
    let sessions = "SELECT Z_PK, ZPARTNERNAME, ZCONTACTJID FROM ZWACHATSESSION WHERE IFNULL(ZREMOVED, 0) != 1";
    for r in rows(&db, sessions)? {
        let (Some(pk), partner, jid) = (int(&r[0]), text(&r[1]), text(&r[2]).unwrap_or_default()) else { continue };
        // Status updates and broadcast lists are not chats.
        if ["@status", "@lid.status", "@broadcast"].iter().any(|s| jid.ends_with(s)) {
            continue;
        }
        let group = jid.ends_with("@g.us");
        let (title, participants) = match group {
            true => {
                let people: BTreeSet<String> =
                    members.values().filter(|m| m.chat == Some(pk)).map(|m| person(&m.jid, Some(m), None)).collect();
                (partner.unwrap_or(jid.clone()), people.into_iter().collect())
            }
            false => {
                let name = contact(&jid).or(partner).unwrap_or_else(|| person(&jid, None, None));
                (name.clone(), vec![name])
            }
        };
        let folder = format!("{}-{pk}", safe_name(&title));
        chats.insert(pk, (Conversation { folder, title, participants, last: 0, messages: vec![] }, jid));
    }

    let (mut count, mut attached, mut skipped, mut copies) = (0, 0, 0, Copies::default());
    let sql = "SELECT Z_PK, ZCHATSESSION, ZISFROMME, ZMESSAGEDATE, ZTEXT, ZMESSAGETYPE, ZFROMJID, ZGROUPMEMBER,
                   ZPUSHNAME, ZMEDIAITEM FROM ZWAMESSAGE ORDER BY ZMESSAGEDATE, Z_PK";
    for r in rows(&db, sql)? {
        // A message of a removed or unknown chat belongs to no conversation.
        let Some(chat) = int(&r[1]) else { continue };
        let Some((conv, chat_jid)) = chats.get_mut(&chat) else { continue };
        let kind = int(&r[5]).unwrap_or(0);
        let item_pk = int(&r[9]);
        let item = item_pk.and_then(|k| media.get(&k));
        let mut body = text(&r[4]).unwrap_or_default();
        // Image, video, GIF and sticker keep their caption in ZTITLE. A document keeps its file name there.
        let caption = matches!(kind, 1 | 2 | 11 | 15);
        if caption && body.is_empty() {
            body = item.and_then(|m| m.title.clone()).unwrap_or_default();
        }
        let system = matches!(kind, 6 | 10);
        match kind {
            4 => body = format!("Contact: {}", item.and_then(|m| m.vcard.as_deref()).unwrap_or("")),
            5 => {
                body = match item.map(|m| (m.lat, m.lon, m.title.as_deref())) {
                    Some((Some(lat), Some(lon), Some(place))) => format!("Location: {place} ({lat:.6}, {lon:.6})"),
                    Some((Some(lat), Some(lon), None)) => format!("Location: {lat:.6}, {lon:.6}"),
                    _ => "Location".into(),
                }
            }
            6 if body.is_empty() => body = "group event".into(),
            10 if body.is_empty() => body = "system message".into(),
            _ => {}
        }
        // Link previews and system rows often have a media item with no file: that is no attachment.
        let local = item.and_then(|m| m.path.as_deref());
        let mut files = vec![];
        if local.is_some() || MEDIA_TYPES.contains(&kind) {
            let file = local.and_then(|p| Path::new(p).file_name()).map(|n| n.to_string_lossy().into_owned());
            let title = item.and_then(|m| m.title.clone()).filter(|_| !caption);
            let name = title.or_else(|| file.clone()).unwrap_or("attachment".into());
            let pk = item_pk.unwrap_or(0);
            let saved = format!("{pk}-{}", safe_name(file.as_deref().unwrap_or("attachment")));
            let dest = out.join(&conv.folder).join("attachments").join(&saved);
            attached += 1;
            let from = local.and_then(media_name);
            let copied = copies.copy(src, from.as_deref(), &dest, format_args!("whatsapp: attachment {pk}"));
            copies.check()?;
            let kind = file.as_deref().map_or(
                match kind {
                    1 | 15 => "image",
                    2 | 11 => "video",
                    3 => "audio",
                    _ => "other",
                },
                file_kind,
            );
            files.push(File { path: copied.then(|| format!("attachments/{saved}")), name, kind, missing: !copied });
        }
        let unsent = kind == 14;
        if body.is_empty() && files.is_empty() && !unsent && !system {
            skipped += 1;
            continue;
        }
        let from_me = int(&r[2]) == Some(1);
        let sender = match () {
            _ if system => String::new(),
            _ if from_me => "Me".into(),
            _ if chat_jid.ends_with("@g.us") => {
                let m = int(&r[7]).and_then(|k| members.get(&k));
                // With no member row, ZFROMJID can be the group itself: that names no one.
                match m.map(|m| m.jid.clone()).or_else(|| text(&r[6])).filter(|j| j != chat_jid) {
                    Some(jid) => person(&jid, m, text(&r[8])),
                    None => text(&r[8]).unwrap_or("Unknown".into()),
                }
            }
            _ => conv.title.clone(),
        };
        let date = num(&r[3]).and_then(cocoa);
        conv.last = conv.last.max(date.map_or(0, |d| d.timestamp()));
        conv.messages.push(Msg {
            date: rfc3339(date),
            from_me,
            sender,
            text: body,
            unsent,
            system,
            reactions: vec![],
            attachments: files,
        });
        count += 1;
    }

    // A chat with no messages writes nothing.
    let convs: Vec<Conversation> = chats.into_values().map(|c| c.0).filter(|c| !c.messages.is_empty()).collect();
    let n = convs.len();
    write_chats(
        out,
        convs,
        (include_str!("templates/whatsapp-conversation.html"), include_str!("templates/whatsapp-index.html")),
    )?;
    Ok(format!(
        "{n} chats, {count} messages, {attached} attachments ({} missing, {} failed), {skipped} skipped",
        copies.missing, copies.failed
    ))
}

/// DOMAIN/PATH of a media file. None when the path could leave the `Message/` folder.
fn media_name(local: &str) -> Option<String> {
    let rel = local.trim_start_matches('/');
    let inside = !rel.is_empty() && Path::new(rel).components().all(|c| matches!(c, Component::Normal(_)));
    inside.then(|| format!("{DOMAIN}/Message/{rel}"))
}

fn file_kind(name: &str) -> &'static str {
    let ext = Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "heic" | "webp" => "image",
        "mp4" | "mov" | "m4v" | "3gp" => "video",
        "opus" | "ogg" | "m4a" | "aac" | "mp3" | "caf" | "amr" | "wav" => "audio",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_paths_stay_in_the_domain() {
        let want = Some(format!("{DOMAIN}/Message/Media/a/b.jpg"));
        assert_eq!(media_name("Media/a/b.jpg"), want);
        assert_eq!(media_name("/Media/a/b.jpg"), want);
        assert_eq!(media_name("Media/../../x"), None);
        assert_eq!(media_name(".."), None);
        assert_eq!(media_name(""), None);
    }
}
