use std::{
    fs,
    io::{self, IsTerminal, Write},
    os::{darwin::fs::FileTimesExt, unix::fs::PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum, parser::ValueSource};
use crabapple::{
    Authentication, Backup,
    backup::{crypto::aes_encrypt_cbc_with_padding, models::file::BackupFileEntry},
};
use sha2::Digest;

mod apfs;
mod audit;
mod detect;
mod device;
mod du;
mod export;
mod iokit;
mod keybag;
mod repack;
mod scan;
mod session;
mod source;

/// Manifest.db flag values for each entry kind.
pub const FLAG_FILE: u32 = 1;
const FLAG_DIR: u32 = 2;

#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Backup folder (the one named by the device UDID). info, ls, du, scan, audit and export also take an extract folder.
    /// doctor, devices, backup and restore do not take it.
    #[arg(short, long, env = "IBT_BACKUP", default_value = ".", global = true)]
    backup: PathBuf,
    /// Where crabapple puts the decrypted Manifest.db. Keep it inside the vault. doctor and devices do not take it.
    #[arg(long, env = "IBT_TMPDIR", global = true)]
    tmp: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print device info and entry counts.
    Info,
    /// List entries as DOMAIN/PATH (pipe into `extract --list -`).
    Ls {
        #[command(flatten)]
        filter: Filter,
        /// Also show kind and size.
        #[arg(short, long)]
        long: bool,
    },
    /// Decrypt entries into OUT/files/<domain>/<path>, plus OUT/index.tsv. No filter = everything.
    /// Point OUT inside an encrypted disk image: output is plaintext.
    Extract {
        /// Output folder. Not a backup folder or a folder in one.
        out: PathBuf,
        #[command(flatten)]
        filter: Filter,
    },
    /// Write app data as plain files into OUT/<data>: contacts, messages, calendar, reminders,
    /// calls, voicemail, notes, whatsapp, voice-memos, safari, health, passwords and photos. Name the DATA, or use
    /// --all for every type but health, passwords and photos. -b takes a backup or an extract folder.
    /// passwords needs the backup password, also from an extract folder.
    /// OUT can be an extract folder or a folder in it, such as X/exports, but not its files
    /// folder or a backup folder. Output is plaintext: point OUT inside an encrypted disk image.
    Export {
        /// Output folder. Each data type gets OUT/<data>.
        out: PathBuf,
        data: Vec<export::Data>,
        /// Export every type but health, passwords and photos (millions of rows, every saved
        /// password in plain text, hundreds of GB): name them to export them. The estimate still shows their size. Can be very large.
        #[arg(long, conflicts_with = "data")]
        all: bool,
        /// Print the size estimate and stop. Writes nothing to OUT.
        #[arg(long)]
        estimate: bool,
        /// Also export the photos in Recently Deleted, into photos/deleted. Needs photos.
        #[arg(long)]
        deleted: bool,
        /// Also export the logins that other apps keep, with the app in Notes. Some can be
        /// tokens, not passwords. Needs passwords.
        #[arg(long)]
        app_logins: bool,
    },
    /// Check that ibt can rewrite this backup: re-encrypt Manifest.db and compare it with
    /// the original. Run it before `repack`. It also confirms the password.
    #[command(visible_alias = "roundtrip")]
    CheckRepack,
    /// Check that the backup is complete: every file in the manifest is on disk, and nothing
    /// else is. Then run the check-repack test.
    Verify,
    /// Show the size of each domain and folder, biggest first. Reads only the file list.
    Du {
        /// Domain or DOMAIN/folder to start from. Several are allowed. None: the whole backup.
        paths: Vec<String>,
        /// Levels to show below each PATH. 0: only the total of each PATH. None: every level.
        #[arg(short = 'd', long = "max-depth")]
        depth: Option<usize>,
        /// Print whole bytes, for scripts.
        #[arg(long)]
        bytes: bool,
    },
    /// Search decrypted file contents (case-insensitive). Plists print exact key paths.
    Scan {
        /// Text to find. Any pattern can match. An empty pattern would match every file.
        #[arg(required = true, value_parser = clap::builder::NonEmptyStringValueParser::new())]
        patterns: Vec<String>,
        /// Domain name, exact or glob (e.g. 'AppDomain-*').
        #[arg(long)]
        domain: Option<String>,
        /// Skip files bigger than this (settings are small; photos are not).
        #[arg(long, default_value_t = 16 << 20)]
        max_size: u64,
    },
    /// Check devices and a backup folder before you start: Find My, encryption, link speed,
    /// APFS, clone support, free space.
    Doctor {
        /// Backup folder, or the folder that holds backups. Without it, doctor checks only the devices.
        path: Option<PathBuf>,
    },
    /// List connected devices with UDID, name and USB link speed.
    Devices {
        /// Also read the iOS version, encryption, Find My, lock state, Wi-Fi backups and setup state.
        #[arg(long)]
        query: bool,
    },
    /// Make an encrypted backup into ROOT/<UDID>/ (no Finder needed). The device decides if it
    /// is full or incremental. Turns on backup encryption first (asks for a new backup
    /// password) when it is off.
    Backup {
        /// Folder that holds the backup folders. The backup goes into ROOT/<UDID>.
        root: PathBuf,
        /// Device to back up. Necessary when more than one device is connected.
        #[arg(long)]
        udid: Option<String>,
        /// Back up anyway when encryption is off. The backup leaves out passwords,
        /// Health and more, and repack cannot use it.
        #[arg(long, hide = true)]
        allow_unencrypted: bool,
        /// Back up over Wi-Fi, also when the cable is in.
        #[arg(long)]
        wifi: bool,
        /// Skip the check at the end, and its password prompt. Run `ibt verify` later instead.
        #[arg(long)]
        no_verify: bool,
    },
    /// Restore a backup folder onto the device. Erases the device. Find My must be off.
    Restore {
        /// Backup folder to restore (the one named by the device UDID).
        dir: PathBuf,
        /// Device to restore. Necessary when more than one device is connected.
        #[arg(long)]
        udid: Option<String>,
    },
    /// Report proxies, VPN/DNS/filter configs, profiles, trusted root certificates, jailbreak
    /// traces, disabled services and orphan app data. Read only.
    Audit {
        /// Also list everything else: every network service, app, domain and disabled service.
        #[arg(long)]
        all: bool,
    },
    /// Run detection rules and print the repack that would fix what they find.
    Detect {
        #[arg(required = true, value_enum)]
        rules: Vec<detect::Rule>,
    },
    /// Write a cleaned copy of the backup to OUT and verify it.
    Repack {
        /// Folder for the cleaned copy. Same APFS volume as the backup.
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

/// Global options that a command does not use. clap copies a global option into every
/// subcommand, except one that has an option with the same id. So these commands get a
/// hidden copy, and ibt refuses it when given.
const UNUSED: [(&str, &[&str]); 4] = [
    ("devices", &["backup", "tmp"]),
    ("doctor", &["backup", "tmp"]),
    ("backup", &["backup"]),
    ("restore", &["backup"]),
];

fn main() -> Result<()> {
    let mut command = Cli::command();
    for (name, ids) in UNUSED {
        let hidden: Vec<_> = command
            .get_arguments()
            .filter(|a| ids.contains(&a.get_id().as_str()))
            .map(|a| a.clone().global(false).hide(true))
            .collect();
        command = command.mut_subcommand(name, |s| s.args(hidden));
    }
    let matches = command.get_matches();
    let (cmd_name, sub) = matches.subcommand().expect("a command is required");
    for (_, ids) in UNUSED.iter().filter(|(n, _)| *n == cmd_name) {
        // Only the command line: IBT_BACKUP or IBT_TMPDIR set for other commands is fine.
        if let Some(id) =
            ids.iter().find(|id| [&matches, sub].iter().any(|m| m.value_source(id) == Some(ValueSource::CommandLine)))
        {
            bail!("{cmd_name} does not take {}", if *id == "backup" { "-b" } else { "--tmp" });
        }
    }
    let mut cli = Cli::from_arg_matches(&matches)?;
    // Before the password prompt and before any folder exists. Exports can be tens of GB, so
    // no DATA is an error, not "everything".
    if let Cmd::Export { data, all, deleted, app_logins, .. } = &mut cli.cmd {
        if *all {
            *data = export::Data::value_variants().iter().filter(|d| d.in_all()).copied().collect();
        } else if data.is_empty() {
            let names: Vec<_> = export::Data::value_variants().iter().map(|d| d.exporter().name()).collect();
            bail!("name the data to export, or use --all: {}", names.join(", "));
        }
        if *deleted && !data.contains(&export::Data::Photos) {
            bail!("--deleted needs photos: name photos to export them");
        }
        if *app_logins && !data.contains(&export::Data::Passwords) {
            bail!("--app-logins needs passwords: name passwords to export them");
        }
    }
    // RUST_LOG=idevice::services=debug shows the device protocol messages.
    if std::env::var_os("RUST_LOG").is_some() {
        // The top-level `idevice` target dumps every plist it sends at debug level, and a
        // restore request carries the backup password. Cap it at info, whatever RUST_LOG says.
        let filter = tracing_subscriber::EnvFilter::from_default_env().add_directive("idevice=info".parse()?);
        tracing_subscriber::fmt().with_env_filter(filter).with_writer(io::stderr).init();
    }
    // crabapple writes the decrypted Manifest.db to temp_dir() under a fixed name, so two
    // ibt processes (e.g. `ls | extract --list -`) would share it. Give each process its
    // own folder, under --tmp, else inside the output, else the system temp dir.
    // ponytail: a killed process (Ctrl-C) leaves its ibt-XXXXXX folder behind.
    let dest = match &cli.cmd {
        // An estimate writes nothing, so it makes nothing in OUT.
        Cmd::Export { estimate: true, .. } => None,
        Cmd::Extract { out, .. } | Cmd::Export { out, .. } => Some(out.clone()),
        _ => None,
    };
    let base = match (&cli.tmp, &dest) {
        (Some(t), _) => t.clone(),
        (None, Some(d)) => d.join(".ibt-tmp"),
        _ => std::env::temp_dir(),
    };
    if let Some(t) = &cli.tmp {
        ensure_outside(t, "--tmp")?;
    }
    // Only what this run creates may be removed if it finds nothing to do. Deepest first.
    let mut made = vec![];
    if let Some(d) = &dest {
        // Before anything is created: the temp base comes next.
        if matches!(cli.cmd, Cmd::Extract { .. }) || !cli.backup.join("index.tsv").exists() {
            require_backup(&cli.backup, cli.cmd.name())?;
        }
        ensure_outside(d, "OUT")?;
        made = [&base, d, d.parent().unwrap_or(d)].into_iter().filter(|p| !p.exists()).map(Path::to_path_buf).collect();
        made.dedup();
    }
    fs::create_dir_all(&base)?;
    let tmp = mkdtemp(&base)?;
    // SAFETY: single-threaded; nothing else reads the environment yet.
    unsafe { std::env::set_var("TMPDIR", &tmp) };
    let cleanup = RemoveDirOnDrop(tmp);
    // Device commands don't open a backup with crabapple.
    let rt = || tokio::runtime::Builder::new_current_thread().enable_all().build();
    match &cli.cmd {
        Cmd::Devices { query } => return rt()?.block_on(device::devices(*query)),
        Cmd::Doctor { path } => {
            ensure!(rt()?.block_on(device::doctor(path.as_deref()))?, "doctor found problems");
            return Ok(());
        }
        Cmd::Backup { root, udid, allow_unencrypted, wifi, no_verify } => {
            // Held through the check at the end too.
            let _awake = iokit::keep_awake();
            let ask = || new_password(|p| rpassword::prompt_password(p));
            let (dir, encrypted, set) =
                rt()?.block_on(device::backup(udid.as_deref(), root, *allow_unencrypted, *wifi, &ask))?;
            if !encrypted {
                return Ok(());
            }
            if *no_verify {
                println!("not checked. To check it: ibt -b '{}' verify", dir.display());
                return Ok(());
            }
            // Catch a wrong or forgotten password now, not halfway through a restore.
            // Prompt only on a terminal: a script would block on stdin.
            if set.is_none() && stored_password().is_none() && !io::stdin().is_terminal() {
                println!("set IBT_PASSWORD or IBT_PASSWORD_FILE to check the password after backup");
                return Ok(());
            }
            let pw = match set {
                Some(p) => p,
                None => password()?,
            };
            let b = open_backup(&dir, &pw)?;
            return verify(&b, &dir);
        }
        Cmd::Restore { dir, udid } => {
            require_backup(dir, "restore")?;
            let _awake = iokit::keep_awake();
            let pw = password()?;
            // The device is erased before the restore starts. Catch a wrong password or an
            // incomplete backup now, while the device still holds its data.
            verify(&open_backup(dir, &pw)?, dir)?;
            return rt()?.block_on(device::restore(udid.as_deref(), dir, pw));
        }
        _ => {}
    }
    // An `extract` folder (index.tsv) needs no password, except to export passwords: keychain items
    // are encrypted again with the keybag class keys. Commands that need the real backup refuse it.
    let backup_only = cli.cmd.backup_only();
    let from_extract = !backup_only && cli.backup.join("index.tsv").exists();
    let wants_keys =
        matches!(&cli.cmd, Cmd::Export { data, estimate: false, .. } if data.contains(&export::Data::Passwords));
    if !from_extract {
        require_backup(&cli.backup, cli.cmd.name())?;
    }
    // One prompt serves both the backup and the keybag.
    let pw = (!from_extract || wants_keys).then(password).transpose()?;
    let backup = match &pw {
        Some(p) if !from_extract => Some(open_backup(&cli.backup, p)?),
        _ => None,
    };
    // crabapple does not expose its class keys, so the password-derived key is computed a second
    // time for passwords.
    let keys = match &pw {
        Some(p) if wants_keys => {
            let m = fs::read(cli.backup.join("Manifest.plist")).context("read Manifest.plist")?;
            Some(keybag::class_keys(&m, p)?)
        }
        _ => None,
    };
    if !backup_only {
        let src = match &backup {
            Some(b) => source::Source::backup(b)?,
            None => source::Source::export(&cli.backup)?,
        };
        match cli.cmd {
            Cmd::Info => {
                let (name, ios, encrypted) = match &backup {
                    Some(b) => {
                        let l = b.lockdown();
                        (l.device_name.clone(), l.product_version.to_string(), b.is_encrypted().to_string())
                    }
                    None => {
                        let (name, ios) = export_device(&cli.backup);
                        (name, ios, "no (extract folder)".into())
                    }
                };
                // Same count as crabapple's query_all_domains: the domain up to its first '-'.
                let types: std::collections::HashSet<_> =
                    src.entries().iter().map(|e| e.domain.split('-').next().unwrap_or_default()).collect();
                println!("device:    {name} (iOS {ios})");
                println!("encrypted: {encrypted}");
                println!("entries:   {}", src.entries().len());
                println!("domain types: {}", types.len());
            }
            Cmd::Ls { filter, long } => {
                let sel = filter.apply(src.entries())?;
                ensure!(!sel.is_empty(), "no entries match");
                for e in sel {
                    match long {
                        // pN: the iOS data protection class (1 = complete, 3 = after first unlock, 4 = none).
                        // p-: an extract folder does not record it.
                        true => {
                            let class = e.class.map_or("-".into(), |c| c.to_string());
                            println!("{:4} p{class} {:>12} {}/{}", e.kind, e.size, e.domain, e.path)
                        }
                        false => println!("{}/{}", e.domain, e.path),
                    }
                }
            }
            Cmd::Du { paths, depth, bytes } => du::du(&src, &paths, depth, bytes)?,
            Cmd::Export { out, data, all, estimate, deleted, app_logins } => {
                let opts = export::Options { deleted, app_logins, keys: keys.as_ref() };
                let res = export::run(&src, &data, all, &out, estimate, &opts);
                if res.is_err() {
                    undo_made(&made, &cleanup.0);
                }
                res?
            }
            Cmd::Scan { patterns, domain, max_size } => scan::scan(&src, &patterns, domain.as_deref(), max_size)?,
            Cmd::Audit { all } => {
                audit::audit(&src, cli.backup.join("Manifest.plist").exists().then_some(cli.backup.as_path()), all)?
            }
            _ => unreachable!("handled above or backup_only"),
        }
        return Ok(());
    }
    let backup = backup.expect("backup_only commands open a backup");

    match cli.cmd {
        Cmd::Extract { out, filter } => {
            let src = source::Source::backup(&backup)?;
            let sel = filter.apply(src.entries())?;
            if sel.is_empty() {
                undo_made(&made, &cleanup.0);
                bail!("no entries match");
            }
            let names: std::collections::HashSet<String> =
                sel.iter().map(|e| format!("{}/{}", e.domain, e.path)).collect();
            drop(src);
            let rows = backup.entries()?.into_iter().filter(|e| names.contains(&name(e))).collect();
            extract(&backup, &out, rows)?
        }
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
            // A rule and a manual --delete can name the same entry. The second delete would find no rows.
            plan.deletes.sort();
            plan.deletes.dedup();
            if plan.deletes.is_empty() && plan.edits.is_empty() {
                bail!("nothing to change");
            }
            ensure!(!out.exists(), "{} already exists", out.display());
            let key = backup.decryption_key_hex().context("no derived key")?;
            let res = repack::repack(&backup, &out, &plan);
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
        Cmd::CheckRepack => check_repack(&backup, &cli.backup)?,
        Cmd::Verify => verify(&backup, &cli.backup)?,
        _ => unreachable!("handled above"),
    }
    Ok(())
}

/// Refuse an OUT in a backup folder, or in the files folder of the source extract folder:
/// ibt never writes to a backup or to the data it reads. OUT may not exist yet, so resolve
/// its nearest existing ancestor (symlinks too) and add the rest.
fn ensure_outside(out: &Path, what: &str) -> Result<()> {
    let out = std::path::absolute(out)?;
    let base = out.ancestors().find(|a| a.exists()).with_context(|| format!("{what} has no existing parent"))?;
    let mut real = base.canonicalize()?;
    // The missing part has no symlinks, so `..` there is a plain step up.
    for c in out.strip_prefix(base)?.components() {
        match c {
            std::path::Component::ParentDir => _ = real.pop(),
            std::path::Component::Normal(n) => real.push(n),
            _ => {}
        }
    }
    // ponytail: a backup is a folder with Manifest.plist and no index.tsv (extract writes index.tsv
    // before it copies Manifest.plist). A stray Manifest.plist in a parent also refuses.
    if let Some(b) = real.ancestors().find(|a| a.join("Manifest.plist").is_file() && !a.join("index.tsv").exists()) {
        bail!(
            "{what} is in the backup folder {}. ibt never writes to a backup. Pick a folder outside it.",
            b.display()
        );
    }
    // Any extract, not only the source: its files folder mirrors the backup and nothing else.
    if let Some(x) = real.ancestors().find(|a| a.join("index.tsv").is_file() && real.starts_with(a.join("files"))) {
        bail!("{what} is in the files folder of the extract folder {}. Pick a folder outside files.", x.display());
    }
    Ok(())
}

/// `main` made the temp base (and maybe OUT and its parent) to open the backup. Undo what this
/// run made, nothing else: its own temp folder, then each new folder only if it is empty by now.
/// `extract` and `export` can share OUT/.ibt-tmp, so another run's temp folder stays.
fn undo_made(made: &[PathBuf], tmp: &Path) {
    let _ = fs::remove_dir_all(tmp);
    for p in made {
        let _ = fs::remove_dir(p);
    }
}

/// Device name and iOS version from an extract folder's copy of Manifest.plist.
fn export_device(dir: &Path) -> (String, String) {
    let get = |k: &str| {
        let v: Option<plist::Value> = plist::from_file(dir.join("Manifest.plist")).ok();
        let s = v.and_then(|v| v.into_dictionary()?.remove("Lockdown")?.into_dictionary()?.remove(k)?.into_string());
        s.unwrap_or_else(|| "unknown".into())
    };
    (get("DeviceName"), get("ProductVersion"))
}

/// mkdtemp(3): a new folder with a random name and mode 0700, so other users can't read
/// the plaintext Manifest.db inside it.
fn mkdtemp(base: &Path) -> Result<PathBuf> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let tmpl = CString::new(base.join("ibt-XXXXXX").as_os_str().as_bytes())?;
    let raw = tmpl.into_raw();
    // SAFETY: raw is a writable NUL-terminated buffer; mkdtemp fills in the X's in place.
    let ok = !unsafe { libc::mkdtemp(raw) }.is_null();
    let path = unsafe { CString::from_raw(raw) };
    if !ok {
        return Err(io::Error::last_os_error()).with_context(|| format!("mkdtemp in {}", base.display()));
    }
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(path.as_bytes())))
}

/// Deletes the per-process temp folder, plaintext Manifest.db copies included, on every
/// return path.
struct RemoveDirOnDrop(PathBuf);

impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Cmd {
    /// The command's name, as typed, for messages.
    fn name(&self) -> &'static str {
        match self {
            Cmd::Info => "info",
            Cmd::Ls { .. } => "ls",
            Cmd::Du { .. } => "du",
            Cmd::Extract { .. } => "extract",
            Cmd::CheckRepack => "check-repack",
            Cmd::Verify => "verify",
            Cmd::Scan { .. } => "scan",
            Cmd::Export { .. } => "export",
            Cmd::Doctor { .. } => "doctor",
            Cmd::Devices { .. } => "devices",
            Cmd::Backup { .. } => "backup",
            Cmd::Restore { .. } => "restore",
            Cmd::Audit { .. } => "audit",
            Cmd::Detect { .. } => "detect",
            Cmd::Repack { .. } => "repack",
        }
    }

    /// True for commands that cannot read an `extract` folder.
    fn backup_only(&self) -> bool {
        matches!(self, Cmd::Extract { .. } | Cmd::CheckRepack | Cmd::Verify | Cmd::Detect { .. } | Cmd::Repack { .. })
    }
}

/// Outcome of writing one file entry.
enum Written {
    Exact,
    /// Decrypted fine, but length differs from the manifest's (stale) Size.
    SizeDiff(u64),
    /// Backup holds no bytes: iCloud Drive files that were evicted from the device.
    NotLocal,
}

/// Write the decrypted files to OUT/files/<domain>/<path>, and keep everything about the
/// export (index.tsv, the backup's own plists) beside that folder, not mixed into it.
fn extract(backup: &Backup, out: &Path, entries: Vec<BackupFileEntry>) -> Result<()> {
    fs::create_dir_all(out).with_context(|| format!("create {}", out.display()))?;
    // index.tsv first: a folder with Manifest.plist and no index.tsv counts as a backup.
    let mut index = io::BufWriter::new(fs::File::create(out.join("index.tsv"))?);
    // Unencrypted plists that describe the backup: device, app list, backup date.
    for f in ["Manifest.plist", "Info.plist", "Status.plist"] {
        if backup.backup_path.join(f).exists() {
            fs::copy(backup.backup_path.join(f), out.join(f))?;
        }
    }
    // The decrypted index of the whole backup: every entry's metadata and wrapped file key.
    // With it, an export holds everything needed to rebuild the backup.
    fs::copy(backup.manifest_db_path(), out.join("Manifest.db"))?;
    fs::set_permissions(out.join("Manifest.db"), fs::Permissions::from_mode(0o600))?;
    let files = out.join("files");
    writeln!(index, "status\tkind\tsize\tactual\tmtime\tmode\tfile_id\tdomain\tpath")?;
    let mut counts = std::collections::BTreeMap::<&str, usize>::new();
    let mut dirs = vec![];

    for (i, e) in entries.iter().enumerate() {
        let m = &e.metadata;
        let dest = files.join(&e.domain).join(&e.relative_path);
        let kind = kind(e.flags);
        let result = match e.flags {
            FLAG_FILE => write_file(backup, e, &dest),
            FLAG_DIR => {
                dirs.push((dest.clone(), times(m)));
                fs::create_dir_all(&dest).map(|_| Written::Exact).map_err(Into::into)
            }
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
            m.size,
            m.last_modified,
            m.mode,
            e.file_id,
            e.domain,
            tsv_escape(&e.relative_path)
        )?;
        if i % 1000 == 0 {
            eprintln!("{i}/{}", entries.len());
        }
    }
    // Folder dates last: writing a file into a folder changes the folder's modified date.
    for (dir, t) in &dirs {
        if let Err(err) = fs::File::open(dir).and_then(|f| f.set_times(*t)) {
            eprintln!("dates of {}: {err}", dir.display());
        }
    }
    println!("done -> {}: {counts:?}", out.display());
    Ok(())
}

/// A few iOS file names contain tabs or line breaks, which would break a TSV row.
pub fn tsv_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n").replace('\r', "\\r")
}

pub fn tsv_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        out.push(match (c, c == '\\') {
            (_, true) => match it.next() {
                Some('t') => '\t',
                Some('n') => '\n',
                Some('r') => '\r',
                Some(o) => o,
                None => '\\',
            },
            (c, false) => c,
        });
    }
    out
}

/// Modified and created dates from the manifest. A created date of 0 means iOS did not record one.
fn times(m: &crabapple::backup::models::file::MBFile) -> fs::FileTimes {
    let at = |s: u64| UNIX_EPOCH + Duration::from_secs(s);
    let t = fs::FileTimes::new().set_modified(at(m.last_modified));
    if m.birth > 0 { t.set_created(at(m.birth)) } else { t }
}

fn write_file(backup: &Backup, e: &BackupFileEntry, dest: &Path) -> Result<Written> {
    // An empty blob can't hold even one padded AES block. iOS records evicted
    // iCloud files this way, with Size 0 in the manifest too.
    if fs::metadata(backup.backup_path.join(e.source()))?.len() == 0 {
        return Ok(Written::NotLocal);
    }
    fs::create_dir_all(dest.parent().unwrap())?;
    let mut src = backup.decrypt_entry_stream(e)?;
    let mut f = fs::File::create(dest)?;
    let n = io::copy(&mut src, &mut f)?;
    f.set_times(times(&e.metadata))?;
    // Owner-only bits: phone uid/gid are meaningless here, and we must keep read access.
    let mode = (e.metadata.mode as u32 & 0o700) | 0o600;
    f.set_permissions(fs::Permissions::from_mode(mode))?;
    // Live SQLite DBs change between iOS recording Size and copying the bytes, so the
    // manifest size can be stale. PKCS7 padding already verified the content decrypted.
    Ok(if n == e.metadata.size { Written::Exact } else { Written::SizeDiff(n) })
}

/// Check the folder before the password prompt: a wrong folder is the common mistake.
fn require_backup(path: &Path, cmd: &str) -> Result<()> {
    ensure!(!path.join("index.tsv").exists(), "{} is an extract folder. {cmd} needs a backup folder.", path.display());
    ensure!(
        path.join("Manifest.plist").is_file(),
        "{} is not a backup folder (no Manifest.plist). Pass -b DIR or set IBT_BACKUP. A backup folder \
         is named by the device UDID, for example ~/Library/Application Support/MobileSync/Backup/<UDID>.",
        path.display()
    );
    Ok(())
}

/// Compare the backup folder with its manifest. A backup keeps each file as `xx/<fileID>`,
/// where xx is the first two hex digits. Folders and symlinks exist only in the manifest.
fn verify(backup: &Backup, dir: &Path) -> Result<()> {
    let entries = backup.entries()?;
    let mut want: std::collections::HashSet<&str> =
        entries.iter().filter(|e| e.flags == FLAG_FILE).map(|e| e.file_id.as_str()).collect();
    let files = want.len();
    let (mut extra, mut empty) = (vec![], 0usize);
    for top in fs::read_dir(dir)? {
        let top = top?;
        let name = top.file_name().to_string_lossy().into_owned();
        let blob_dir = name.len() == 2 && name.bytes().all(|b| b.is_ascii_hexdigit()) && top.file_type()?.is_dir();
        if !blob_dir {
            if !["Manifest.db", "Manifest.plist", "Info.plist", "Status.plist"].contains(&name.as_str()) {
                extra.push(name);
            }
            continue;
        }
        for f in fs::read_dir(top.path())? {
            let f = f?;
            let id = f.file_name().to_string_lossy().into_owned();
            if f.file_type()?.is_file() && id.starts_with(&name) && want.remove(id.as_str()) {
                empty += (f.metadata()?.len() == 0) as usize;
            } else {
                extra.push(format!("{name}/{id}"));
            }
        }
    }
    let missing: Vec<&str> = want.into_iter().collect();
    for m in &missing {
        println!("missing  {m}");
    }
    for x in &extra {
        println!("extra    {x}");
    }
    println!(
        "{} entries: {} files on disk ({empty} iCloud-only, no data), {} missing, {} extra",
        entries.len(),
        files - missing.len(),
        missing.len(),
        extra.len()
    );
    ensure!(missing.is_empty(), "{} files from the manifest are missing; this backup is incomplete", missing.len());
    if !extra.is_empty() {
        eprintln!("warning: {} files that the manifest does not list", extra.len());
    }
    if !backup.manifest.manifest_data.is_encrypted {
        println!(
            "encrypted: no. The backup leaves out saved passwords, Wi-Fi, Health and more. repack needs encryption."
        );
        return Ok(());
    }
    println!("encrypted: yes");
    check_repack(backup, dir)
}

/// Re-encrypt the decrypted Manifest.db and require byte-identical output.
fn check_repack(backup: &Backup, dir: &Path) -> Result<()> {
    // Proves we can write a Manifest.db the device will accept: zero-IV CBC is
    // deterministic, so re-encrypting unchanged plaintext must give identical bytes.
    let key = repack::manifest_key(backup)?.into();
    let ours = aes_encrypt_cbc_with_padding(&fs::read(backup.manifest_db_path())?, &key)?;
    let orig = fs::read(dir.join("Manifest.db"))?;
    ensure!(ours == orig, "re-encrypted Manifest.db differs from the original");
    // 12 hex digits, like a short Git ID: enough to compare by eye with `shasum -a 256`.
    let sha: String = sha2::Sha256::digest(&orig)[..6].iter().map(|b| format!("{b:02x}")).collect();
    println!("OK: ibt can rewrite this backup (re-encrypted Manifest.db is byte-identical, SHA-256 {sha})");
    Ok(())
}

/// A password file lets non-interactive runs work without the secret
/// appearing in shell history or command lines.
fn password() -> Result<String> {
    stored_password().unwrap_or_else(|| Ok(rpassword::prompt_password("Backup password: ")?))
}

/// Ask twice for a new backup password. `read` shows the prompt and returns the answer.
fn new_password(mut read: impl FnMut(&str) -> io::Result<String>) -> Result<String> {
    let a = read("New backup password: ")?;
    let b = read("Again: ")?;
    ensure!(a == b, "the two passwords do not match. Run ibt backup again.");
    ensure!(!a.is_empty(), "the password is empty. Run ibt backup again and type a password.");
    Ok(a)
}

fn open_backup(dir: &Path, pw: &str) -> Result<Backup> {
    Backup::open(dir, &Authentication::Password(pw.to_string())).context("open backup")
}

/// IBT_PASSWORD, then IBT_PASSWORD_FILE. None if neither is set.
fn stored_password() -> Option<Result<String>> {
    if let Ok(p) = std::env::var("IBT_PASSWORD") {
        return Some(Ok(p));
    }
    let f = std::env::var("IBT_PASSWORD_FILE").ok()?;
    Some(fs::read_to_string(f).map(|s| s.trim_end_matches('\n').to_string()).map_err(Into::into))
}

/// DOMAIN/PATH: the name that `ls` prints and that `--delete`, `--edit` and `--list` take.
pub fn name(e: &BackupFileEntry) -> String {
    format!("{}/{}", e.domain, e.relative_path)
}

pub fn kind(flags: u32) -> &'static str {
    match flags {
        FLAG_FILE => "file",
        FLAG_DIR => "dir",
        _ => "link", // crabapple doesn't expose link targets
    }
}

/// Entry selection shared by `ls` and `extract`. All given options must match.
#[derive(Args)]
struct Filter {
    /// Match DOMAIN/PATH. With * or ? it is a glob over the whole name (* crosses /);
    /// otherwise a substring. Several patterns: any may match.
    patterns: Vec<String>,
    /// Domain name, exact or glob (e.g. 'AppDomain-*').
    #[arg(long)]
    domain: Option<String>,
    #[arg(long, value_enum)]
    kind: Option<Kind>,
    /// File of exact DOMAIN/PATH names, one per line ("-" = stdin), e.g. saved `ls` output.
    #[arg(long)]
    list: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    File,
    Dir,
    Link,
}

impl Filter {
    fn apply<'a>(&self, all: &'a [source::Entry]) -> Result<Vec<&'a source::Entry>> {
        let list: Option<std::collections::HashSet<String>> = match &self.list {
            None => None,
            Some(p) => {
                let text = match p.to_str() {
                    Some("-") => io::read_to_string(io::stdin())?,
                    _ => fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?,
                };
                Some(text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
            }
        };
        let pat = |p: &str, s: &str| if p.contains(['*', '?']) { glob(p, s) } else { s.contains(p) };
        Ok(all
            .iter()
            .filter(|e| {
                let name = format!("{}/{}", e.domain, e.path);
                let by_name = match (&list, self.patterns.is_empty()) {
                    (None, true) => true,
                    (l, _) => {
                        l.as_ref().is_some_and(|l| l.contains(&name)) || self.patterns.iter().any(|p| pat(p, &name))
                    }
                };
                by_name
                    && self.domain.as_deref().is_none_or(|d| domain_matches(d, &e.domain))
                    && self.kind.is_none_or(|k| k.to_possible_value().is_some_and(|v| v.get_name() == e.kind))
            })
            .collect())
    }
}

/// `--domain` in `ls`, `extract` and `scan`: an exact name, or a glob with * or ?.
pub fn domain_matches(pat: &str, domain: &str) -> bool {
    if pat.contains(['*', '?']) { glob(pat, domain) } else { pat == domain }
}

/// `*` matches any run of characters (including '/'), `?` one character.
/// ponytail: no [classes] or {alternatives}; add a glob crate if those are ever needed.
fn glob(pat: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pat.chars().collect(), s.chars().collect());
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Decimal units, like Finder. Below GB the units are small enough that decimals are noise.
pub fn human(bytes: u64) -> String {
    let units = ["B", "kB", "MB", "GB", "TB"];
    let i = (0..units.len()).rev().find(|&i| bytes >= 1000u64.pow(i as u32)).unwrap_or(0);
    match i < 3 {
        true => format!("{} {}", bytes / 1000u64.pow(i as u32), units[i]),
        false => format!("{:.1} {}", bytes as f64 / 1000f64.powi(i as i32), units[i]),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn backup_takes_no_verify() {
        use clap::Parser;
        let no_verify = |args: &[&str]| match super::Cli::try_parse_from(args).map(|c| c.cmd) {
            Ok(super::Cmd::Backup { no_verify, .. }) => no_verify,
            _ => panic!("not a backup command"),
        };
        assert!(!no_verify(&["ibt", "backup", "/x"]), "the check is the default");
        assert!(no_verify(&["ibt", "backup", "/x", "--no-verify"]));
    }

    #[test]
    fn new_password_checks_both_answers() {
        let ask = |a: [&str; 2]| {
            let mut it = a.into_iter().map(String::from);
            super::new_password(|_| Ok(it.next().unwrap()))
        };
        assert_eq!(ask(["pw", "pw"]).unwrap(), "pw");
        assert!(ask(["a", "b"]).unwrap_err().to_string().contains("do not match"));
        assert!(ask(["", ""]).unwrap_err().to_string().contains("empty"));
    }

    #[test]
    fn human_sizes() {
        assert_eq!(super::human(0), "0 B");
        assert_eq!(super::human(999), "999 B");
        assert_eq!(super::human(1_000), "1 kB");
        assert_eq!(super::human(140_000_000), "140 MB");
        assert_eq!(super::human(1_234_567_890), "1.2 GB");
        assert_eq!(super::human(76_000_000_000), "76.0 GB");
        assert_eq!(super::human(2_000_000_000_000), "2.0 TB");
    }

    #[test]
    fn tsv_round_trip() {
        let name = "a\tb\nc\\d\re";
        assert!(!super::tsv_escape(name).contains(['\t', '\n', '\r']));
        assert_eq!(super::tsv_unescape(&super::tsv_escape(name)), name);
    }

    #[test]
    fn glob() {
        use super::glob as g;
        assert!(g("*.plist", "HomeDomain/Library/Preferences/a.plist"));
        assert!(g("HomeDomain/*/SMS/sms.db", "HomeDomain/Library/SMS/sms.db"));
        assert!(g("AppDomain-*", "AppDomain-com.x"));
        assert!(g("a?c", "abc") && !g("a?c", "ac"));
        assert!(!g("*.plist", "a.plist.bak"));
        assert!(g("*", "") && g("**", "x/y"));
    }
}
