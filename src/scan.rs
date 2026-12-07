//! Find text inside backup files without extracting them.

use anyhow::{Result, ensure};
use memchr::memmem;
use plist::Value;

use crate::source::Source;

pub fn scan(src: &Source, patterns: &[String], domain: Option<&str>, max_size: u64) -> Result<()> {
    let pats: Vec<String> = patterns.iter().map(|p| p.to_ascii_lowercase()).collect();
    let in_domain: Vec<_> = src
        .entries()
        .iter()
        .filter(|e| e.kind == "file" && domain.is_none_or(|d| crate::domain_matches(d, &e.domain)))
        .collect();
    // Fail before any decrypt: a wrong --domain would otherwise scan nothing and look like "no match".
    if let Some(d) = domain {
        ensure!(!in_domain.is_empty(), "no files to scan: --domain {d} matches no files");
    }
    let entries: Vec<_> = in_domain.into_iter().filter(|e| e.size > 0 && e.size <= max_size).collect();
    ensure!(!entries.is_empty(), "no files to scan: none under --max-size {max_size}");
    eprintln!("scanning {} files <= {max_size} bytes", entries.len());

    let mut hits = 0;
    for (i, e) in entries.iter().enumerate() {
        if i % 5000 == 0 {
            eprintln!("{i}/{}", entries.len());
        }
        let name = format!("{}/{}", e.domain, e.path);
        // Evicted iCloud files and stale sizes make some entries undecryptable; skip, don't stop.
        let Some(data) = src.read(&name) else { continue };
        let lower = data.to_ascii_lowercase();
        if !pats.iter().any(|p| contains_lower(&lower, p)) {
            continue;
        }
        hits += 1;
        match plist::from_bytes::<Value>(&data) {
            // Plists: print the exact key path, ready to paste into `repack --edit`.
            Ok(v) => walk(&v, String::new(), &pats, &mut |kp, val| println!("{name}:{kp}\t= {val}\t[{}]", e.file_id)),
            Err(_) => println!("{name}\t(binary match)\t[{}]", e.file_id),
        }
    }
    eprintln!("{hits} files matched");
    Ok(())
}

/// Match a lowercase pattern in lowercased bytes, as ASCII/UTF-8 or UTF-16LE
/// (NSString storage in some blobs).
fn contains_lower(hay: &[u8], pat: &str) -> bool {
    let utf16: Vec<u8> = pat.bytes().flat_map(|b| [b, 0]).collect();
    memmem::find(hay, pat.as_bytes()).is_some() || memmem::find(hay, &utf16).is_some()
}

fn walk(v: &Value, path: String, pats: &[String], hit: &mut dyn FnMut(&str, String)) {
    let matches = |s: &str| pats.iter().any(|p| s.to_ascii_lowercase().contains(p));
    let join = |k: &str| if path.is_empty() { k.to_string() } else { format!("{path}/{k}") };
    match v {
        Value::Dictionary(d) => {
            for (k, child) in d {
                let kp = join(k);
                if matches(k) {
                    hit(&kp, short(child));
                }
                walk(child, kp, pats, hit);
            }
        }
        Value::Array(a) => {
            for (i, child) in a.iter().enumerate() {
                walk(child, join(&i.to_string()), pats, hit);
            }
        }
        Value::String(s) if matches(s) => hit(&path, format!("{s:?}")),
        // Prefs often embed whole plists as data blobs; look inside.
        Value::Data(d) => {
            if let Ok(inner) = plist::from_bytes::<Value>(d) {
                walk(&inner, join("<data>"), pats, hit);
            } else if pats.iter().any(|p| contains_lower(&d.to_ascii_lowercase(), p)) {
                hit(&path, format!("<{} bytes data>", d.len()));
            }
        }
        _ => {}
    }
}

pub fn short(v: &Value) -> String {
    match v {
        Value::Dictionary(d) => format!("<dict {} keys>", d.len()),
        Value::Array(a) => format!("<array {}>", a.len()),
        Value::Data(d) => format!("<{} bytes data>", d.len()),
        Value::String(s) => format!("{s:?}"),
        other => format!("{other:?}"),
    }
}
