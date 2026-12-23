//! Which agent runs on the server's own computer. There, `install.sh --update`
//! (what an agent update runs) updates the server too, so auto-update must not
//! hold that agent back while the server is outdated.

use std::path::Path;

/// Written by install.sh; a Docker image or a build run by hand has no unit.
const UNIT: &str = "/etc/systemd/system/screenguard-server.service";
/// What `install.sh --update` replaces.
const BINARY: &str = "/usr/local/bin/screenguard-server";
/// Where the agent reads the machine id it reports, in the same order.
const ID_FILES: [&str; 2] = ["/etc/machine-id", "/var/lib/dbus/machine-id"];

/// The machine id the local agent reports, when updating that agent would update
/// this server; `None` otherwise.
pub fn updatable_machine_id() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    machine_id_if_installed(Path::new(UNIT), &exe, &ID_FILES.map(Path::new))
}

fn machine_id_if_installed(unit: &Path, exe: &Path, id_files: &[&Path]) -> Option<String> {
    if !unit.exists() || exe != Path::new(BINARY) {
        return None;
    }
    let id = id_files.iter().find_map(|f| std::fs::read_to_string(f).ok())?;
    Some(id.trim().to_string()).filter(|id| !id.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(dir: &Path, name: &str, text: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn only_an_install_sh_server_knows_its_agent() {
        let dir = std::env::temp_dir().join(format!("sg-this-machine-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let unit = file(&dir, "server.service", "[Unit]\n");
        let id = file(&dir, "machine-id", "abc123\n");
        let empty = file(&dir, "empty-id", "\n");
        let missing = dir.join("missing");
        let installed = Path::new(BINARY);
        let call = |unit: &Path, exe: &Path, ids: &[&Path]| machine_id_if_installed(unit, exe, ids);

        assert_eq!(call(&unit, installed, &[&id]).as_deref(), Some("abc123"));
        assert_eq!(call(&unit, installed, &[&missing, &id]).as_deref(), Some("abc123"));
        // Docker: same binary path, no unit. A hand-run build: another path.
        assert_eq!(call(&missing, installed, &[&id]), None);
        assert_eq!(call(&unit, Path::new("/src/target/release/server"), &[&id]), None);
        assert_eq!(call(&unit, installed, &[&missing]), None);
        assert_eq!(call(&unit, installed, &[&empty]), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
