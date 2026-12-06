//! MYbloXX ad blocker (net.myxxdev) leftovers that survive restores. Rules from
//! https://gist.github.com/beer-psi/9bc6ea49bb3d7076990e46fe473c8a9a

use anyhow::Result;
use crabapple::Backup;
use crabapple::backup::models::file::BackupFileEntry;
use plist::Value;

use crate::repack::{KeyEdit, Plan};

/// Managed Preferences survive "Reset Network Settings" and full restores.
const MANAGED_SYSCONFIG: &str = "ManagedPreferencesDomain/mobile/com.apple.SystemConfiguration.plist";
const MANAGED_WEBFILTER: &str = "ManagedPreferencesDomain/mobile/com.apple.webcontentfilter.plist";
const CLOUD_CONFIG: &str = "SysSharedContainerDomain-systemgroup.com.apple.configurationprofiles/Library/ConfigurationProfiles/CloudConfigurationDetails.plist";
const MARKERS: [&str; 3] = ["mybloxx", "myxxdev", "speedyads"];

pub fn detect(backup: &Backup, entries: &[BackupFileEntry], plan: &mut Plan) -> Result<()> {
    for e in entries {
        let name = format!("{}/{}", e.domain, e.relative_path);
        let read = || backup.decrypt_entry(e).ok();

        if name == MANAGED_SYSCONFIG || name == MANAGED_WEBFILTER {
            let Some(data) = read() else { continue };
            let text = String::from_utf8_lossy(&data).to_ascii_lowercase();
            let marked = MARKERS.iter().any(|m| text.contains(m));
            println!("{} {name}", if marked { "FOUND" } else { "seen " });
            if let Ok(v) = plist::from_bytes::<Value>(&data) {
                print_proxy_keys(&v, "");
            }
            // Only delete when it's clearly MYbloXX: real MDM profiles write here too.
            if marked {
                plan.deletes.push(name);
            }
        } else if name == CLOUD_CONFIG {
            let Some(data) = read() else { continue };
            let sup = plist::from_bytes::<Value>(&data)
                .ok()
                .and_then(|v| v.as_dictionary()?.get("IsSupervised")?.as_boolean());
            println!("{} {name}: IsSupervised = {sup:?}", if sup == Some(true) { "FOUND" } else { "seen " });
            if sup == Some(true) {
                plan.edits.push(KeyEdit { file: name, key: "IsSupervised".into(), value: Some(Value::Boolean(false)) });
            }
        } else if e.domain == "HomeDomain"
            && (e.relative_path.starts_with("Library/Preferences/net.myxxdev.")
                || e.relative_path == "Library/Preferences/com.p2kdev.safariblocker.plist")
        {
            println!("FOUND {name}");
            plan.deletes.push(name);
        }
    }
    Ok(())
}

fn print_proxy_keys(v: &Value, path: &str) {
    if let Value::Dictionary(d) = v {
        for (k, child) in d {
            let kp = if path.is_empty() { k.clone() } else { format!("{path}/{k}") };
            if k.contains("Proxy") || k.contains("PAC") {
                println!("        {kp} = {child:?}");
            }
            print_proxy_keys(child, &kp);
        }
    }
}
