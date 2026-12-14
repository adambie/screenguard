//! Keep the agent's and server's data private to root (#44).
//!
//! The databases hold the agent's auth token and, on the server, the admin
//! password hash: no other local user (a managed child) may read them. Applied
//! on every start, so existing installs are fixed by the update alone.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Make every file and directory this process creates from now on private to
/// its owner (umask 077): new databases, SQLite journals, WAL files.
pub fn private_umask() {
    // SAFETY: umask only swaps the process's file-creation mask.
    unsafe {
        libc::umask(0o077);
    }
}

/// SQLite keeps data in these files beside the database too.
const SIDECARS: &[&str] = &["-journal", "-wal", "-shm"];

/// Set the database and its SQLite side files that exist to 0600 and, with
/// `private_dir`, the directory holding them to 0700. Files that don't exist
/// are skipped. Every path is tried; the first error is returned.
pub fn restrict_sqlite(db: &Path, private_dir: bool) -> io::Result<()> {
    let mut result = Ok(());
    let mut set = |path: &Path, mode: u32| {
        let r = match std::fs::symlink_metadata(path) {
            // never follow a link someone may have planted
            Ok(meta) if meta.file_type().is_symlink() => Ok(()),
            Ok(meta) if meta.permissions().mode() & 0o7777 == mode => Ok(()),
            Ok(_) => std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        };
        if let Err(e) = r
            && result.is_ok()
        {
            result = Err(io::Error::new(e.kind(), format!("{}: {e}", path.display())));
        }
    };
    if private_dir && let Some(dir) = db.parent().filter(|d| !d.as_os_str().is_empty()) {
        set(dir, 0o700);
    }
    set(db, 0o600);
    for suffix in SIDECARS {
        let mut name = db.as_os_str().to_owned();
        name.push(suffix);
        set(Path::new(&name), 0o600);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    fn tmp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("sg-private-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// An install from before the fix: world-readable directory and files.
    #[test]
    fn fixes_an_install_from_before_the_fix() {
        let dir = tmp();
        let db = dir.join("agent.db");
        for f in [&db, &dir.join("agent.db-journal"), &dir.join("agent.db-wal")] {
            std::fs::write(f, "x").unwrap();
            std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let other = dir.join("unrelated.txt");
        std::fs::write(&other, "x").unwrap();
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o644)).unwrap();

        restrict_sqlite(&db, true).unwrap();

        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&db), 0o600);
        assert_eq!(mode(&dir.join("agent.db-journal")), 0o600);
        assert_eq!(mode(&dir.join("agent.db-wal")), 0o600);
        assert!(!dir.join("agent.db-shm").exists(), "missing side files are not created");
        assert_eq!(mode(&other), 0o644, "other files untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leaves_the_directory_alone_unless_asked() {
        let dir = tmp();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let db = dir.join("server.db");
        std::fs::write(&db, "x").unwrap();
        restrict_sqlite(&db, false).unwrap();
        assert_eq!(mode(&dir), 0o755);
        assert_eq!(mode(&db), 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_database_is_not_an_error() {
        let dir = tmp();
        restrict_sqlite(&dir.join("none.db"), false).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn symlinks_are_not_followed() {
        let dir = tmp();
        let target = dir.join("target");
        std::fs::write(&target, "x").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&target, dir.join("agent.db-wal")).unwrap();
        std::fs::write(dir.join("agent.db"), "x").unwrap();
        restrict_sqlite(&dir.join("agent.db"), false).unwrap();
        assert_eq!(mode(&target), 0o644);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
