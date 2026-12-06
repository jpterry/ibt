//! Report settings and files that change how the device behaves and survive a restore:
//! proxies, VPN and DNS configs, content filters, profiles, supervision, trusted root
//! certificates, keychain item classes, jailbreak traces, disabled system services and orphan app data.
//! Read only. Each finding names the DOMAIN/PATH (and key path) to pass to `repack`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use crabapple::Backup;
use plist::Value;

use crate::{FLAG_FILE, scan::short};

const SYSCONFIG: &str = "SystemPreferencesDomain/SystemConfiguration/preferences.plist";
const NETEXT: &str = "SystemPreferencesDomain/com.apple.networkextension.plist";
const PROFILES: &str =
    "SysSharedContainerDomain-systemgroup.com.apple.configurationprofiles/Library/ConfigurationProfiles/";
const KEYCHAIN: &str = "KeychainDomain/keychain-backup.plist";
const LAUNCHD_DISABLED: &str = "DatabaseDomain/com.apple.xpc.launchd/disabled.plist";
const TRUST_STORES: [&str; 2] =
    ["KeychainDomain/TrustStore.sqlite3", "ProtectedDomain/trustd/private/TrustStore.sqlite3"];

/// Profile payloads that redirect, filter or inspect traffic, or hand control to someone else.
const RISKY_PAYLOADS: [&str; 9] = [
    "com.apple.mdm",
    "com.apple.security.root",
    "com.apple.security.pem",
    "com.apple.proxy.http.global",
    "com.apple.vpn.managed",
    "com.apple.vpn.managed.applayer",
    "com.apple.webcontent-filter",
    "com.apple.dnsSettings.managed",
    "com.apple.dnsProxy.managed",
];

/// Bundle-ID prefixes of jailbreak tools, package managers, sideloaders and tweak authors.
/// ponytail: a fixed list catches the common names only. Upgrade path: load a community list.
const JAILBREAK: [&str; 24] = [
    "com.saurik.",
    "org.coolstar.",
    "xyz.willy.",
    "com.opa334.",
    "com.tigisoftware.",
    "com.rileytestut.",
    "com.sidestore.",
    "org.thebigboss.",
    "me.nepeta.",
    "net.myxxdev.",
    "com.p2kdev.",
    "com.creaturecoding.",
    "com.julioverne.",
    "com.rpetrich.",
    "com.cpdigitaldarkroom.",
    "com.ichitaso.",
    "com.level3tjg.",
    "com.ex.substitute",
    "com.ex.libhooker",
    "jp.akusio.",
    "org.swift.libswift",
    "kr.xsf1re.",
    "com.electrapolis.",
    "science.xnu.",
];
/// Path parts that only a jailbreak creates.
const JAILBREAK_PATHS: [&str; 4] = ["MobileSubstrate", "/var/jb", "TweakInject", "ElleKit"];

/// launchd services a jailbreak or "OTA blocker" disables to stop iOS updates.
/// Lowercase: matched against the lowercased service name.
const UPDATE_SERVICES: [&str; 3] = ["softwareupdate", "otataskingagent", "mobileassetd"];

/// One backup entry, from a backup's manifest or an export's index.tsv.
struct Entry {
    domain: String,
    path: String,
    file: bool,
    size: u64,
}

/// Returns the bytes of a DOMAIN/PATH, decrypted.
type Reader<'a> = Box<dyn Fn(&str) -> Option<Vec<u8>> + 'a>;

struct Audit<'a> {
    read: Reader<'a>,
    count: [usize; 2],
}

impl Audit<'_> {
    fn warn(&mut self, area: &str, target: &str, detail: impl AsRef<str>) {
        self.count[0] += 1;
        println!("warn  {area:<10} {target}\n      {}", detail.as_ref());
    }
    fn info(&mut self, area: &str, target: &str, detail: impl AsRef<str>) {
        self.count[1] += 1;
        println!("info  {area:<10} {target}\n      {}", detail.as_ref());
    }
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        (self.read)(name)
    }
    fn plist(&self, name: &str) -> Option<Value> {
        plist::from_bytes(&self.read(name)?).ok()
    }
}

/// Audit a backup.
pub fn audit(backup: &Backup, dir: &Path, all: bool) -> Result<()> {
    let raw = backup.entries()?;
    let entries = raw
        .iter()
        .map(|e| Entry {
            domain: e.domain.clone(),
            path: e.relative_path.clone(),
            file: e.flags == FLAG_FILE,
            size: e.metadata.size,
        })
        .collect::<Vec<_>>();
    let by_name: HashMap<String, _> = raw.iter().map(|e| (crate::name(e), e)).collect();
    let read = move |name: &str| by_name.get(name).and_then(|e| backup.decrypt_entry(e).ok());
    run(Audit { read: Box::new(read), count: [0, 0] }, &entries, Some(dir), all)
}

/// Audit an `extract` output folder: the same files, already decrypted, listed in index.tsv.
pub fn audit_export(dir: &Path, all: bool) -> Result<()> {
    let index = std::fs::read_to_string(dir.join("index.tsv"))?;
    let entries = index
        .lines()
        .skip(1)
        .filter_map(|l| {
            // status kind size actual mtime mode file_id domain path
            let f: Vec<&str> = l.splitn(9, '\t').collect();
            (f.len() == 9).then(|| Entry {
                domain: f[7].into(),
                path: crate::tsv_unescape(f[8]),
                file: f[1] == "file",
                size: f[2].parse().unwrap_or(0),
            })
        })
        .collect::<Vec<_>>();
    // Older exports have the domains at the top level, without `files/`.
    let root = if dir.join("files").is_dir() { dir.join("files") } else { dir.to_path_buf() };
    let read = move |name: &str| std::fs::read(root.join(name)).ok();
    let manifest = dir.join("Manifest.plist").exists().then_some(dir);
    run(Audit { read: Box::new(read), count: [0, 0] }, &entries, manifest, all)
}

fn run(mut a: Audit, entries: &[Entry], dir: Option<&Path>, all: bool) -> Result<()> {
    let a = &mut a;
    network(a, entries, all);
    managed(a, entries);
    profiles(a, entries);
    // A trust store in an unknown format must not stop the rest of the report.
    if let Err(e) = certificates(a) {
        a.info("cert", "", format!("cannot read the trust store: {e:#}"));
    }
    keychain(a, all);
    jailbreak(a, entries);
    launchd(a, all);
    if let Some(dir) = dir {
        apps(a, entries, dir, all);
    }
    if all {
        inventory(a, entries);
    }
    println!("\n{} warnings, {} notes{}", a.count[0], a.count[1], if all { "" } else { ". --all lists everything." });
    Ok(())
}

/// Proxies, VPN services, NetworkExtension configs (VPN, DNS, content filter, relay).
fn network(a: &mut Audit, entries: &[Entry], all: bool) {
    if let Some(Value::Dictionary(p)) = a.plist(SYSCONFIG) {
        let services = p.get("NetworkServices").and_then(Value::as_dictionary).cloned().unwrap_or_default();
        for (id, s) in &services {
            let Some(s) = s.as_dictionary() else { continue };
            let name = s.get("UserDefinedName").and_then(Value::as_string).unwrap_or("?");
            let inactive = if s.contains_key("__INACTIVE__") { " (inactive)" } else { "" };
            if let Some(px) = s.get("Proxies").and_then(Value::as_dictionary) {
                let on: Vec<&str> =
                    px.iter().filter(|(k, v)| k.ends_with("Enable") && truthy(v)).map(|(k, _)| k.as_str()).collect();
                if !on.is_empty() || px.contains_key("ProxyAutoConfigURLString") {
                    let pac = px.get("ProxyAutoConfigURLString").and_then(Value::as_string).unwrap_or("");
                    a.warn(
                        "proxy",
                        &format!("{SYSCONFIG}:NetworkServices/{id}/Proxies"),
                        format!("{name}{inactive}: {} {pac}", on.join(", ")),
                    );
                }
            }
            if s.contains_key("VPN") {
                a.info(
                    "vpn",
                    &format!("{SYSCONFIG}:NetworkServices/{id}"),
                    format!("VPN service \"{name}\"{inactive}"),
                );
            } else if all {
                let kind = s.get("Interface").and_then(|i| i.as_dictionary()?.get("Type")?.as_string()).unwrap_or("?");
                a.info("network", &format!("{SYSCONFIG}:NetworkServices/{id}"), format!("{kind} service \"{name}\""));
            }
        }
    }
    // A settings file per device model this backup was migrated through.
    for name in entries.iter().map(|e| format!("{}/{}", e.domain, e.path)) {
        if let Some(model) = name
            .strip_prefix("SystemPreferencesDomain/SystemConfiguration/preferences-")
            .and_then(|m| m.strip_suffix(".plist"))
        {
            a.info("cruft", &name, format!("network settings of an older device model ({model})"));
        }
        if name.starts_with("SystemPreferencesDomain/SystemConfiguration/VPN-") {
            a.info("vpn", &name, "VPN plugin settings");
        }
    }

    // NetworkExtension configs live in an NSKeyedArchiver plist: objects reference each other by UID.
    let Some(Value::Dictionary(ne)) = a.plist(NETEXT) else { return };
    let objs = ne.get("$objects").and_then(Value::as_array).cloned().unwrap_or_default();
    let get = |v: &Value| -> Value {
        match v {
            Value::Uid(u) => objs.get(u.get() as usize).cloned().unwrap_or(Value::Boolean(false)),
            v => v.clone(),
        }
    };
    let set = |v: Option<&Value>| v.map(get).is_some_and(|v| v.as_string() != Some("$null"));
    for o in objs.iter().filter_map(Value::as_dictionary) {
        let Some(name) = o.get("Name").map(get).and_then(|v| v.into_string()) else { continue };
        if !o.contains_key("Grade") {
            continue;
        }
        let app = o.get("Application").map(get).and_then(|v| v.into_string()).filter(|s| s != "$null");
        let kinds: Vec<&str> =
            ["VPN", "AppVPN", "AlwaysOnVPN", "DNSSettings", "DNSProxy", "ContentFilter", "RelayConfiguration"]
                .into_iter()
                .filter(|k| set(o.get(k)))
                .collect();
        let detail = format!("\"{name}\" from {}: {}", app.as_deref().unwrap_or("iOS"), kinds.join(", "));
        let intercepts =
            kinds.iter().any(|k| ["DNSSettings", "DNSProxy", "ContentFilter", "RelayConfiguration"].contains(k));
        if intercepts {
            a.warn("netext", NETEXT, detail);
        } else if !kinds.is_empty() {
            a.info("netext", NETEXT, detail);
        } else if all {
            a.info("netext", NETEXT, format!("\"{name}\" from {}", app.as_deref().unwrap_or("iOS")));
        }
    }
}

/// Managed Preferences come from profiles or Screen Time and survive restores.
fn managed(a: &mut Audit, entries: &[Entry]) {
    for e in entries.iter().filter(|e| e.domain == "ManagedPreferencesDomain" && e.file) {
        let name = format!("{}/{}", e.domain, e.path);
        let Some(Value::Dictionary(d)) = a.plist(&name) else {
            a.info("managed", &name, "managed settings (not a readable plist)");
            continue;
        };
        let mut hits = proxy_keys(&Value::Dictionary(d.clone()));
        if name.ends_with("com.apple.webcontentfilter.plist") {
            for k in ["restrictWeb", "useContentFilter", "limitWebProxies", "whitelistEnabled"] {
                if d.get(k).is_some_and(truthy) {
                    hits.push(format!("{k} = true"));
                }
            }
        }
        if hits.is_empty() {
            a.info("managed", &name, format!("{} managed settings", d.len()));
        } else {
            a.warn("managed", &name, hits.join("\n      "));
        }
    }
}

/// Installed configuration profiles, and the supervision flag.
fn profiles(a: &mut Audit, entries: &[Entry]) {
    for e in entries.iter().filter(|e| e.file) {
        let name = format!("{}/{}", e.domain, e.path);
        let Some(file) = name.strip_prefix(PROFILES) else { continue };
        if file == "CloudConfigurationDetails.plist" {
            let Some(Value::Dictionary(d)) = a.plist(&name) else { continue };
            if d.get("IsSupervised").is_some_and(truthy) {
                a.warn(
                    "supervised",
                    &format!("{name}:IsSupervised"),
                    "the device says it is supervised (managed by an organization)",
                );
            }
        } else if file.starts_with("profile-") && file.ends_with(".stub") {
            let Some(Value::Dictionary(d)) = a.plist(&name) else { continue };
            let s = |k: &str| d.get(k).and_then(Value::as_string).unwrap_or("?").to_string();
            let payloads: Vec<String> = d
                .get("PayloadContent")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|p| Some(p.as_dictionary()?.get("PayloadType")?.as_string()?.to_string()))
                .collect();
            let date = d
                .get("InstallDate")
                .and_then(Value::as_date)
                .map(|t| format!(", installed {}", t.to_xml_format()))
                .unwrap_or_default();
            let detail = format!(
                "profile \"{}\" by {} ({}){date}: {}",
                s("PayloadDisplayName"),
                s("PayloadOrganization"),
                s("PayloadIdentifier"),
                payloads.join(", ")
            );
            // Carrier profiles from iOS itself are com.apple.<carrier>.
            if payloads.iter().any(|p| RISKY_PAYLOADS.contains(&p.as_str()))
                || !s("PayloadIdentifier").starts_with("com.apple.")
            {
                a.warn("profile", &name, detail);
            } else {
                a.info("profile", &name, detail);
            }
        }
    }
}

/// Certificates the user (or a profile) told iOS to trust. A trusted root can read HTTPS traffic
/// from any server that its owner impersonates.
fn certificates(a: &mut Audit) -> Result<()> {
    for store in TRUST_STORES {
        let Some(data) = a.read(store) else { continue };
        // The current process has its own private temp folder (see main), so this name is safe.
        let tmp = std::env::temp_dir().join("audit-truststore.sqlite3");
        std::fs::write(&tmp, data)?;
        type Row = (Vec<u8>, Vec<u8>, Option<Vec<u8>>);
        let rows: Vec<Row> = {
            let db = rusqlite::Connection::open(&tmp)?;
            // Older stores key certificates by SHA-1, newer ones by SHA-256.
            let has256 = db.prepare("SELECT * FROM tsettings")?.column_names().any(|c| c == "sha256");
            let hash = if has256 { "sha256" } else { "sha1" };
            let mut q = db.prepare(&format!("SELECT {hash}, subj, tset FROM tsettings"))?;
            q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?
        };
        std::fs::remove_file(&tmp)?;
        for (hash, subj, tset) in rows {
            // No trust settings, or result 1 (TrustRoot) / 2 (TrustAsRoot), means fully trusted.
            let results: Vec<i64> = tset
                .and_then(|t| plist::from_bytes::<Value>(&t).ok())
                .and_then(|v| v.into_array())
                .into_iter()
                .flatten()
                .filter_map(|d| d.as_dictionary()?.get("kSecTrustSettingsResult")?.as_signed_integer())
                .collect();
            let trusted = results.is_empty() || results.iter().any(|r| *r == 1 || *r == 2);
            let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
            let detail = format!("certificate \"{}\" ({hex})", printable(&subj));
            if trusted {
                a.warn("cert", store, format!("{detail} is a trusted root"));
            } else {
                a.info("cert", store, format!("{detail} has custom trust settings"));
            }
        }
    }
    Ok(())
}

/// Count keychain items by protection class. The class is in plain text at the start of each
/// item, so no key is needed. Items marked "this device only" have class keys locked to the
/// device's UID, which an erase does not change: they restore to the same device only, and a
/// restore to another device drops them. That is why some apps ask for a new login after such a restore.
fn keychain(a: &mut Audit, all: bool) {
    let Some(Value::Dictionary(kc)) = a.plist(KEYCHAIN) else { return };
    // Item header: u32 version, u32 class (little-endian).
    let mut by_class: BTreeMap<u32, BTreeMap<&str, usize>> = BTreeMap::new();
    for (table, kind) in [("genp", "passwords"), ("inet", "web passwords"), ("cert", "certificates"), ("keys", "keys")]
    {
        for item in kc.get(table).and_then(Value::as_array).into_iter().flatten() {
            let Some(d) = item.as_dictionary().and_then(|d| d.get("v_Data")).and_then(Value::as_data) else { continue };
            let Some(c) = d.get(4..8) else { continue };
            *by_class.entry(u32::from_le_bytes(c.try_into().unwrap())).or_default().entry(kind).or_default() += 1;
        }
    }
    let total = |c: &BTreeMap<&str, usize>| c.values().sum::<usize>();
    let only: usize = by_class.iter().filter(|(c, _)| device_only(**c)).map(|(_, m)| total(m)).sum();
    let all_items: usize = by_class.values().map(total).sum();
    a.info(
        "keychain",
        KEYCHAIN,
        format!(
            "{all_items} items. {only} are \"this device only\": they come back only on this same device, erased or not. \
             Class 12 items and Secure Enclave keys are never in a backup."
        ),
    );
    if all {
        for (class, kinds) in &by_class {
            let list = kinds.iter().map(|(k, n)| format!("{n} {k}")).collect::<Vec<_>>().join(", ");
            a.info("keychain", KEYCHAIN, format!("class {class} ({}): {list}", class_name(*class)));
        }
    }
}

// Keychain class numbers from Apple's keystore: 6-8 move to a new device, 9-12 do not.
fn device_only(class: u32) -> bool {
    (9..=12).contains(&class)
}

fn class_name(class: u32) -> &'static str {
    match class {
        6 => "when unlocked",
        7 => "after first unlock",
        8 => "always",
        9 => "when unlocked, this device only",
        10 => "after first unlock, this device only",
        11 => "always, this device only",
        12 => "when passcode set, this device only",
        _ => "unknown",
    }
}

fn jailbreak(a: &mut Audit, entries: &[Entry]) {
    let mut seen = HashSet::new();
    for e in entries {
        let id = e.domain.split_once('-').map_or("", |(_, id)| id).to_ascii_lowercase();
        let file = e.path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
        let pref = e.path.starts_with("Library/Preferences/");
        let in_domain = JAILBREAK.iter().find(|p| id.starts_with(*p));
        let in_file = JAILBREAK.iter().find(|p| pref && file.starts_with(*p));
        let in_path = JAILBREAK_PATHS.iter().find(|p| e.path.contains(*p));
        // Report a whole app domain once, not every file in it.
        let (target, why) = match (in_domain, in_file.or(in_path)) {
            (Some(p), _) => (e.domain.clone(), p),
            (None, Some(p)) => (format!("{}/{}", e.domain, e.path), p),
            (None, None) => continue,
        };
        if seen.insert(target.clone()) {
            a.warn("jailbreak", &target, format!("matches \"{why}\""));
        }
    }
}

fn launchd(a: &mut Audit, all: bool) {
    let Some(Value::Dictionary(d)) = a.plist(LAUNCHD_DISABLED) else { return };
    for (svc, v) in &d {
        if !truthy(v) {
            continue;
        }
        let target = format!("{LAUNCHD_DISABLED}:{svc}");
        if UPDATE_SERVICES.iter().any(|u| svc.to_ascii_lowercase().contains(u)) {
            a.warn("launchd", &target, "system service disabled; this blocks iOS updates");
        } else if all {
            a.info("launchd", &target, "system service disabled");
        }
    }
}

/// App data for apps that the backup's app list (Manifest.plist) does not have. iOS can't
/// download those apps again, so their data just takes space.
fn apps(a: &mut Audit, entries: &[Entry], dir: &Path, all: bool) {
    let installed: HashSet<String> = plist::from_file::<_, Value>(dir.join("Manifest.plist"))
        .ok()
        .and_then(|v| Some(v.as_dictionary()?.get("Applications")?.as_dictionary()?.keys().cloned().collect()))
        .unwrap_or_default();
    if installed.is_empty() {
        return;
    }
    let mut size: BTreeMap<&str, u64> = BTreeMap::new();
    for e in entries.iter().filter(|e| e.domain.starts_with("AppDomain-")) {
        *size.entry(&e.domain).or_default() += e.size;
    }
    for (domain, bytes) in size {
        let id = &domain["AppDomain-".len()..];
        if !installed.contains(id) {
            a.info("orphan", domain, format!("data of an app that is not installed, {}", mb(bytes)));
        } else if all {
            a.info("app", domain, mb(bytes));
        }
    }
}

/// --all: every domain with its file count and size.
fn inventory(a: &mut Audit, entries: &[Entry]) {
    let mut doms: BTreeMap<&str, (usize, u64)> = BTreeMap::new();
    for e in entries.iter().filter(|e| e.file) {
        let d = doms.entry(&e.domain).or_default();
        d.0 += 1;
        d.1 += e.size;
    }
    for (d, (n, bytes)) in doms {
        a.info("domain", d, format!("{n} files, {}", mb(bytes)));
    }
}

fn truthy(v: &Value) -> bool {
    v.as_boolean().unwrap_or(false) || v.as_signed_integer().is_some_and(|n| n != 0)
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

/// The readable parts of a DER-encoded certificate subject.
fn printable(der: &[u8]) -> String {
    der.split(|b| !(0x20..0x7f).contains(b))
        .filter(|s| s.len() >= 3)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Every key named like a proxy or PAC setting, as "KEY/PATH = value".
pub fn proxy_keys(v: &Value) -> Vec<String> {
    let mut hits = vec![];
    keys_matching(v, "", &mut |kp, v| {
        let k = kp.rsplit('/').next().unwrap_or(kp);
        if k.contains("Proxy") || k.contains("PAC") {
            hits.push(format!("{kp} = {}", short(v)));
        }
    });
    hits
}

fn keys_matching(v: &Value, path: &str, hit: &mut dyn FnMut(&str, &Value)) {
    if let Value::Dictionary(d) = v {
        for (k, child) in d {
            let kp = if path.is_empty() { k.clone() } else { format!("{path}/{k}") };
            hit(&kp, child);
            keys_matching(child, &kp, hit);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn printable_subject() {
        // SEQUENCE { SET { SEQUENCE { OID 2.5.4.3, UTF8String "10.0.0.1" } } }
        let der = b"\x30\x13\x31\x11\x30\x0f\x06\x03\x55\x04\x03\x0c\x0810.0.0.1";
        assert_eq!(super::printable(der), "10.0.0.1");
    }
}
