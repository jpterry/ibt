//! `du`: file sizes rolled up by domain and folder, from the manifest alone.

use std::collections::HashMap;

use anyhow::{Result, bail};

use crate::{human, source::Source};

/// Print each folder and file down to `depth` levels below each PATH, biggest first, then the total.
/// ponytail: PATHs that overlap are counted twice in the total, as macOS `du` does (GNU `du` counts them once).
pub fn du(src: &Source, paths: &[String], depth: Option<usize>, bytes: bool) -> Result<()> {
    let roots: Vec<&str> = match paths.is_empty() {
        true => vec![""],
        false => paths.iter().map(|p| p.trim_end_matches('/')).collect(),
    };
    let mut rows: Vec<(u64, String)> = vec![];
    let mut total = 0;
    for root in roots {
        // Whole components only: SMS must not match SMS2.
        let below = |name: &str| -> Option<String> {
            match root {
                "" => Some(name.to_string()),
                _ if name == root => Some(String::new()),
                _ => name.strip_prefix(root)?.strip_prefix('/').map(String::from),
            }
        };
        let names = src.entries().iter().map(|e| format!("{}/{}", e.domain, e.path));
        if !root.is_empty() && !names.into_iter().any(|n| below(&n).is_some()) {
            bail!("no entries match: {root}");
        }
        // Seeded so a PATH with no files under it still gets its line.
        let mut sums: HashMap<String, u64> = HashMap::new();
        if !root.is_empty() {
            sums.insert(root.to_string(), 0);
        }
        for (name, size) in src.files() {
            let Some(rel) = below(&name) else { continue };
            let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
            total += size;
            let first = if root.is_empty() { 1 } else { 0 };
            for k in first..=depth.unwrap_or(usize::MAX).min(parts.len()) {
                let key = [root].into_iter().chain(parts[..k].iter().copied()).filter(|p| !p.is_empty());
                *sums.entry(key.collect::<Vec<_>>().join("/")).or_default() += size;
            }
        }
        rows.extend(sums.into_iter().map(|(k, v)| (v, k)));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let size = |n: u64| if bytes { n.to_string() } else { human(n) };
    for (n, name) in rows {
        println!("{:>10}  {name}", size(n));
    }
    println!("{:>10}  total", size(total));
    Ok(())
}
