//! The APFS features ibt relies on: instant clones and volume facts.

use std::{ffi::CString, io, os::unix::ffi::OsStrExt, path::Path};

use anyhow::{Context, Result, bail};

/// Clone a file or a whole directory tree in one syscall. Copies no data blocks, so it is
/// instant and costs no space until one side changes. Fails unless both paths are on the
/// same APFS volume.
pub fn clone(src: &Path, dst: &Path) -> Result<()> {
    let (s, d) = (cstr(src)?, cstr(dst)?);
    // SAFETY: both are valid NUL-terminated paths that outlive the call.
    if unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), 0) } != 0 {
        let e = io::Error::last_os_error();
        bail!("clone {} -> {}: {e} (both must be on the same APFS volume)", src.display(), dst.display());
    }
    Ok(())
}

/// Filesystem type name ("apfs", "exfat", ...) and free bytes for the volume holding `path`.
pub fn volume(path: &Path) -> Result<(String, u64)> {
    let p = cstr(path)?;
    // SAFETY: statfs fills the zeroed struct; p is a valid path.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(p.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error()).with_context(|| format!("statfs {}", path.display()));
    }
    let name: Vec<u8> = st.f_fstypename.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    Ok((String::from_utf8_lossy(&name).into_owned(), st.f_bavail * st.f_bsize as u64))
}

fn cstr(p: &Path) -> Result<CString> {
    CString::new(p.as_os_str().as_bytes()).context("path contains NUL")
}

#[cfg(test)]
mod tests {
    #[test]
    fn clone_and_volume() {
        let d = std::env::temp_dir().join(format!("ibt-apfs-test-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a")).unwrap();
        std::fs::write(d.join("a/f"), b"hi").unwrap();
        let (fs, free) = super::volume(&d).unwrap();
        assert_eq!(fs, "apfs");
        assert!(free > 0);
        super::clone(&d.join("a"), &d.join("b")).unwrap(); // whole directory tree
        assert_eq!(std::fs::read(d.join("b/f")).unwrap(), b"hi");
        assert!(super::clone(&d.join("a"), &d.join("b")).is_err()); // never overwrites
        std::fs::remove_dir_all(&d).unwrap();
    }
}
