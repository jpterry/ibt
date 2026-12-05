use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use crabapple::{Authentication, Backup, backup::crypto::aes_encrypt_cbc_with_padding};

mod detect;
mod device;
mod repack;
mod scan;

/// Manifest.db flag values for each entry kind.
const FLAG_FILE: u32 = 1;
const FLAG_DIR: u32 = 2;

#[derive(Parser)]
struct Cli {
    /// Backup folder (the one named by the device UDID).
    #[arg(short, long, default_value = ".")]
    backup: PathBuf,
    /// Where crabapple puts the decrypted Manifest.db. Keep it inside the vault.
    #[arg(long, env = "IBT_TMPDIR", global = true)]
    tmp: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print device info and entry counts.
    Info,
    /// List entries. Filter matches domain or path (substring).
    Ls { filter: Option<String> },
    /// Decrypt everything into OUT/<domain>/<path>, plus OUT/index.tsv.
    /// Point OUT inside an encrypted disk image: output is plaintext.
    Extract { out: PathBuf, filter: Option<String> },
    /// Check that ibt can rewrite this backup: re-encrypt Manifest.db and compare it with
    /// the original. Run it before `repack`. It also confirms the password.
    #[command(alias = "roundtrip")]
    CheckRepack,
    /// Search decrypted file contents (case-insensitive). Plists print exact key paths.
    Scan {
        patterns: Vec<String>,
        /// Only domains containing this text.
        #[arg(long)]
        domain: Option<String>,
        /// Skip files bigger than this (settings are small; photos are not).
        #[arg(long, default_value_t = 16 << 20)]
        max_size: u64,
    },
    /// List connected devices. --query reads name, iOS, encryption and Find My state.
    Devices {
        #[arg(long)]
        query: bool,
    },
    /// Make a full encrypted backup into ROOT/<UDID>/ (no Finder needed).
    Backup {
        root: PathBuf,
        #[arg(long)]
        udid: Option<String>,
        /// If encryption is off, turn it on with the password from IBT_PASSWORD,
        /// IBT_PASSWORD_FILE, or a prompt (asked twice).
        #[arg(long, conflicts_with = "generate_password")]
        set_password: bool,
        /// If encryption is off, turn it on with a random password saved to
        /// IBT_PASSWORD_FILE (must not exist yet; put it on an encrypted volume).
        #[arg(long)]
        generate_password: bool,
    },
    /// Restore a backup folder onto the device. Erases the device. Find My must be off.
    Restore {
        dir: PathBuf,
        #[arg(long)]
        udid: Option<String>,
    },
    /// Run detection rules and print the repack that would fix what they find.
    Detect {
        #[arg(required = true, value_enum)]
        rules: Vec<detect::Rule>,
    },
    /// Write a cleaned copy of the backup to OUT and verify it.
    Repack {
        out: PathBuf,
        /// What to delete. Repeatable. DOMAIN/FILE deletes one file. DOMAIN/DIR deletes
        /// the folder and everything in it. DOMAIN alone deletes the whole domain.
        #[arg(long)]
        delete: Vec<String>,
        /// FILE:KEY to remove, or FILE:KEY=VALUE to set. Repeatable.
        #[arg(long)]
        edit: Vec<String>,
        /// Also apply the fixes from these detection rules. Repeatable.
        #[arg(long, value_enum)]
        detect: Vec<detect::Rule>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    // crabapple writes the decrypted Manifest.db to temp_dir(). Keep that plaintext
    // off the system disk: --tmp, else inside the extract output.
    let tmp = match (&cli.tmp, &cli.cmd) {
        (Some(t), _) => Some(t.clone()),
        (None, Cmd::Extract { out, .. }) => Some(out.join(".ibt-tmp")),
        _ => None,
    };
    let tmp = match tmp {
        Some(t) => {
            fs::create_dir_all(&t)?;
            // SAFETY: single-threaded; nothing else reads the environment yet.
            unsafe { std::env::set_var("TMPDIR", &t) };
            t
        }
        None => {
            if !matches!(cli.cmd, Cmd::Devices { .. } | Cmd::Restore { .. }) {
                eprintln!("warning: no --tmp/IBT_TMPDIR; decrypted Manifest.db goes to the system temp dir");
            }
            std::env::temp_dir()
        }
    };
    // Device commands don't open a backup with crabapple.
    let rt = || tokio::runtime::Builder::new_current_thread().enable_all().build();
    match &cli.cmd {
        Cmd::Devices { query } => return rt()?.block_on(device::devices(*query)),
        Cmd::Backup { root, udid, set_password, generate_password } => {
            let generate = *generate_password;
            let new_pw: Option<Box<dyn FnOnce() -> Result<String>>> = match set_password | generate {
                true => Some(Box::new(move || new_password(generate))),
                false => None,
            };
            let dir = rt()?.block_on(device::backup(udid.as_deref(), root, new_pw))?;
            // Catch a wrong or forgotten password now, not halfway through a restore.
            match stored_password() {
                Some(pw) => {
                    let b = Backup::open(&dir, &Authentication::Password(pw?)).context("open new backup")?;
                    check_repack(&b, &dir)?;
                }
                None => println!("set IBT_PASSWORD or IBT_PASSWORD_FILE to check the password after backup"),
            }
            return Ok(());
        }
        Cmd::Restore { dir, udid } => {
            let pw = password()?;
            return rt()?.block_on(device::restore(udid.as_deref(), dir, pw));
        }
        _ => {}
    }
    let backup = open(&cli.backup)?;

    match cli.cmd {
        Cmd::Info => {
            let l = backup.lockdown();
            println!("device:    {} (iOS {})", l.device_name, l.product_version);
            println!("encrypted: {}", backup.is_encrypted());
            println!("entries:   {}", backup.entries()?.len());
            println!("domains:   {}", backup.query_all_domains()?.len());
        }
        Cmd::Ls { filter } => {
            for e in matching(&backup, filter.as_deref())? {
                println!("{} {} {}/{}", e.file_id, e.flags, e.domain, e.relative_path);
            }
        }
        Cmd::Extract { out, filter } => extract(&backup, &out, filter.as_deref())?,
        Cmd::Scan { patterns, domain, max_size } => scan::scan(&backup, &patterns, domain.as_deref(), max_size)?,
        Cmd::Detect { rules } => {
            let plan = detect::detect(&backup, &rules)?;
            println!("plan: delete {:?}", plan.deletes);
            for ed in &plan.edits {
                println!("plan: set {}:{} = {:?}", ed.file, ed.key, ed.value);
            }
        }
        Cmd::Repack { out, delete, edit, detect: rules } => {
            let mut plan = repack::Plan {
                deletes: delete,
                edits: edit.iter().map(|s| repack::KeyEdit::parse(s)).collect::<Result<_>>()?,
            };
            if !rules.is_empty() {
                let found = detect::detect(&backup, &rules)?;
                plan.deletes.extend(found.deletes);
                plan.edits.extend(found.edits);
            }
            if plan.deletes.is_empty() && plan.edits.is_empty() {
                bail!("nothing to change");
            }
            ensure!(!out.exists(), "{} already exists", out.display());
            let key = backup.decryption_key_hex().context("no derived key")?;
            let res = repack::repack(&backup, &out, &plan, &tmp);
            // Both Backups share crabapple's fixed temp-file name; release the first.
            drop(backup);
            let res = res.and_then(|_| repack::verify(&out, key, &plan));
            if res.is_err() {
                // A half-written or unverified backup must never be restored.
                if let Err(e) = fs::remove_dir_all(&out) {
                    eprintln!("warning: could not remove {}: {e}; delete it by hand", out.display());
                }
            }
            return res;
        }
        Cmd::Devices { .. } | Cmd::Backup { .. } | Cmd::Restore { .. } => unreachable!("handled above"),
        Cmd::CheckRepack => check_repack(&backup, &cli.backup)?,
    }
    Ok(())
}

/// Outcome of writing one file entry.
enum Written {
    Exact,
    /// Decrypted fine, but length differs from the manifest's (stale) Size.
    SizeDiff(u64),
    /// Backup holds no bytes: iCloud Drive files that were evicted from the device.
    NotLocal,
}

fn extract(backup: &Backup, out: &Path, filter: Option<&str>) -> Result<()> {
    let entries = matching(backup, filter)?;
    let mut index = io::BufWriter::new(fs::File::create(out.join("index.tsv"))?);
    writeln!(index, "status\tkind\tsize\tactual\tmtime\tmode\tfile_id\tdomain\tpath")?;
    let mut counts = std::collections::BTreeMap::<&str, usize>::new();

    for (i, e) in entries.iter().enumerate() {
        let m = &e.metadata;
        let dest = out.join(&e.domain).join(&e.relative_path);
        let kind = match e.flags {
            FLAG_FILE => "file",
            FLAG_DIR => "dir",
            _ => "link", // crabapple doesn't expose link targets; recorded in index only
        };
        let result = match e.flags {
            FLAG_FILE => write_file(backup, e, &dest),
            FLAG_DIR => fs::create_dir_all(&dest).map(|_| Written::Exact).map_err(Into::into),
            _ => Ok(Written::Exact),
        };
        let (status, actual) = match &result {
            Ok(Written::Exact) => ("ok", m.size),
            Ok(Written::SizeDiff(n)) => ("size-diff", *n),
            Ok(Written::NotLocal) => ("not-local", 0),
            Err(err) => {
                eprintln!("FAIL {}/{}: {err:#}", e.domain, e.relative_path);
                ("fail", 0)
            }
        };
        *counts.entry(status).or_default() += 1;
        writeln!(
            index,
            "{status}\t{kind}\t{}\t{actual}\t{}\t{:o}\t{}\t{}\t{}",
            m.size, m.last_modified, m.mode, e.file_id, e.domain, e.relative_path
        )?;
        if i % 1000 == 0 {
            eprintln!("{i}/{}", entries.len());
        }
    }
    println!("done -> {}: {counts:?}", out.display());
    Ok(())
}

fn write_file(
    backup: &Backup,
    e: &crabapple::backup::models::file::BackupFileEntry,
    dest: &Path,
) -> Result<Written> {
    // An empty blob can't hold even one padded AES block. iOS records evicted
    // iCloud files this way, with Size 0 in the manifest too.
    if fs::metadata(backup.backup_path.join(e.source()))?.len() == 0 {
        return Ok(Written::NotLocal);
    }
    fs::create_dir_all(dest.parent().unwrap())?;
    let mut src = backup.decrypt_entry_stream(e)?;
    let mut f = fs::File::create(dest)?;
    let n = io::copy(&mut src, &mut f)?;
    f.set_modified(UNIX_EPOCH + Duration::from_secs(e.metadata.last_modified))?;
    // Owner-only bits: phone uid/gid are meaningless here, and we must keep read access.
    let mode = (e.metadata.mode as u32 & 0o700) | 0o600;
    f.set_permissions(fs::Permissions::from_mode(mode))?;
    // Live SQLite DBs change between iOS recording Size and copying the bytes, so the
    // manifest size can be stale. PKCS7 padding already verified the content decrypted.
    Ok(if n == e.metadata.size { Written::Exact } else { Written::SizeDiff(n) })
}

fn open(path: &PathBuf) -> Result<Backup> {
    Backup::open(path, &Authentication::Password(password()?)).context("open backup")
}

/// Re-encrypt the decrypted Manifest.db and require byte-identical output.
fn check_repack(backup: &Backup, dir: &Path) -> Result<()> {
    // Proves we can write a Manifest.db the device will accept: zero-IV CBC is
    // deterministic, so re-encrypting unchanged plaintext must give identical bytes.
    // Not backup.decryption_key(): that is the password-derived key, not the
    // per-file key that Manifest.db is actually encrypted with.
    let hex = backup.manifest_db.decryption_key.as_ref().context("backup is not encrypted")?;
    let key = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect::<Result<Vec<u8>, _>>()?
        .into();
    let plain = fs::read(backup.manifest_db_path())?;
    let ours = aes_encrypt_cbc_with_padding(&plain, &key)?;
    let orig = fs::read(dir.join("Manifest.db"))?;
    if ours != orig {
        let diff: Vec<usize> = (0..ours.len().min(orig.len()) / 16)
            .filter(|b| ours[b * 16..b * 16 + 16] != orig[b * 16..b * 16 + 16])
            .collect();
        bail!(
            "mismatch: {} of {} blocks differ; first {:?}, last {:?}",
            diff.len(),
            orig.len() / 16,
            diff.first().map(|b| b * 16),
            diff.last().map(|b| b * 16)
        );
    }
    println!("OK: ibt can rewrite this backup (re-encrypted Manifest.db is byte-identical, {} bytes)", orig.len());
    Ok(())
}

/// A password file lets non-interactive runs work without the secret
/// appearing in shell history or command lines.
fn password() -> Result<String> {
    stored_password().unwrap_or_else(|| Ok(rpassword::prompt_password("Backup password: ")?))
}

/// IBT_PASSWORD, then IBT_PASSWORD_FILE. None if neither is set.
fn stored_password() -> Option<Result<String>> {
    if let Ok(p) = std::env::var("IBT_PASSWORD") {
        return Some(Ok(p));
    }
    let f = std::env::var("IBT_PASSWORD_FILE").ok()?;
    Some(fs::read_to_string(f).map(|s| s.trim_end_matches('\n').to_string()).map_err(Into::into))
}

/// Password for turning encryption on. Generated ones go to IBT_PASSWORD_FILE first,
/// so the password exists on disk before the device starts using it.
fn new_password(generate: bool) -> Result<String> {
    if generate {
        let path = std::env::var("IBT_PASSWORD_FILE").context("--generate-password needs IBT_PASSWORD_FILE")?;
        let mut raw = [0u8; 24];
        io::Read::read_exact(&mut fs::File::open("/dev/urandom")?, &mut raw)?;
        let pw: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true) // never overwrite a password that may protect older backups
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("create {path}"))?;
        f.write_all(pw.as_bytes())?;
        println!("saved new backup password to {path}");
        return Ok(pw);
    }
    if let Some(p) = stored_password() {
        return p;
    }
    let a = rpassword::prompt_password("New backup password: ")?;
    ensure!(a == rpassword::prompt_password("Repeat password: ")?, "passwords differ");
    Ok(a)
}

fn matching(
    backup: &Backup,
    filter: Option<&str>,
) -> Result<Vec<crabapple::backup::models::file::BackupFileEntry>> {
    let all = backup.entries()?;
    Ok(match filter {
        None => all,
        Some(f) => all
            .into_iter()
            .filter(|e| e.domain.contains(f) || e.relative_path.contains(f))
            .collect(),
    })
}
