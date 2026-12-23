//! Starts the tray for users already logged in when the agent starts (#60).
//!
//! The tray normally starts at login, from the desktop's autostart. An update
//! (`install.sh --update`) stops the running tray to replace its binary and then
//! restarts the agent, so without this a logged-in child would have no tray until
//! the next login. The tray holds a well-known name on its session bus and leaves
//! if another tray holds it, so a tray started here and one started by autostart
//! at the same moment can't both stay.
//!
//! The tray is started as a transient unit of the user's own systemd manager
//! (`systemd-run --user`): started by the agent directly it would belong to the
//! agent's service and be killed at the agent's next restart, and it ends with
//! the user's session this way. The display variables come from a process
//! already running in that session, in case the user manager doesn't have them.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// Wait after the agent starts, so its tray interface is up before the tray asks.
const START_DELAY: Duration = Duration::from_secs(5);

/// Environment the tray needs from the graphical session.
const SESSION_VARS: &[&str] = &[
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "XDG_SESSION_DESKTOP",
    "DESKTOP_SESSION",
];

const AUTOSTART_ENTRY: &str = "/etc/xdg/autostart/screenguard-tray.desktop";

/// Spawned once from `main`: after `START_DELAY`, starts the tray for each
/// logged-in user who has none. Errors are logged, never fatal.
pub fn spawn() {
    tokio::spawn(async {
        tokio::time::sleep(START_DELAY).await;
        if let Err(e) = start_missing_trays().await {
            tracing::warn!("Starting the tray for logged-in users failed: {e:#}");
        }
    });
}

async fn start_missing_trays() -> anyhow::Result<()> {
    // Installed without the tray (or it was removed): nothing to start.
    if !Path::new(AUTOSTART_ENTRY).exists() {
        return Ok(());
    }
    let tray = match std::env::current_exe()?.parent() {
        Some(dir) => dir.join("screenguard-tray"),
        None => return Ok(()),
    };
    if !tray.exists() {
        return Ok(());
    }
    let sessions = crate::dbus::graphical_user_sessions().await?;
    let procs = read_processes();
    let running = tray_uids(&procs);
    let mut done = std::collections::HashSet::new();
    for (uid, user, session_id) in sessions {
        if running.contains(&uid) || !done.insert(uid) {
            continue;
        }
        let Some(env) = session_env(&procs, uid, &session_id) else {
            tracing::info!("No display found for {user}'s session {session_id}, not starting the tray");
            continue;
        };
        match start_tray(&tray, uid, &env).await {
            Ok(()) => tracing::info!("Started the tray for {user} (session {session_id})"),
            Err(e) => tracing::warn!("Could not start the tray for {user}: {e:#}"),
        }
    }
    Ok(())
}

async fn start_tray(tray: &Path, uid: u32, env: &BTreeMap<String, String>) -> anyhow::Result<()> {
    use anyhow::Context;
    let gid = crate::dbus::lookup_gid_for_uid(uid).unwrap_or(uid);
    let mut cmd = tokio::process::Command::new("systemd-run");
    cmd.args(["--user", "--collect", "--quiet"])
        .arg(format!("--unit=screenguard-tray-{}", std::process::id()));
    for (k, v) in env {
        cmd.arg(format!("--setenv={k}={v}"));
    }
    // mid-session, not a login: the tray then skips "open the window at login" (#48).
    // Trays before #48 ignore arguments.
    cmd.arg(tray)
        .arg("--started-by-agent")
        .env_clear()
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path=/run/user/{uid}/bus"))
        .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
        .uid(uid)
        .gid(gid)
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(10), cmd.output())
        .await
        .context("systemd-run did not answer")?
        .context("cannot run systemd-run")?;
    anyhow::ensure!(
        out.status.success(),
        "systemd-run failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

/// What we need to know about one process.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcInfo {
    pub uid: u32,
    pub name: String,
    pub env: BTreeMap<String, String>,
}

fn read_processes() -> Vec<ProcInfo> {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    dir.flatten()
        .filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|e| {
            let path = e.path();
            let status = std::fs::read_to_string(path.join("status")).ok()?;
            let (name, uid) = parse_status(&status)?;
            // environ is only needed for processes that may carry a display
            let env = std::fs::read(path.join("environ")).map(|b| parse_environ(&b)).unwrap_or_default();
            Some(ProcInfo { uid, name, env })
        })
        .collect()
}

/// `Name:` and real `Uid:` from /proc/<pid>/status.
pub fn parse_status(status: &str) -> Option<(String, u32)> {
    let mut name = None;
    let mut uid = None;
    for line in status.lines() {
        if let Some(v) = line.strip_prefix("Name:") {
            name = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("Uid:") {
            uid = v.split_whitespace().next().and_then(|u| u.parse().ok());
        }
    }
    Some((name?, uid?))
}

/// The NUL-separated KEY=VALUE pairs of /proc/<pid>/environ.
pub fn parse_environ(raw: &[u8]) -> BTreeMap<String, String> {
    raw.split(|b| *b == 0)
        .filter_map(|kv| {
            let kv = String::from_utf8_lossy(kv);
            let (k, v) = kv.split_once('=')?;
            Some((k.to_string(), v.to_string()))
        })
        .collect()
}

/// Users with a tray running. /proc's Name is cut at 15 characters.
pub fn tray_uids(procs: &[ProcInfo]) -> std::collections::HashSet<u32> {
    procs
        .iter()
        .filter(|p| p.name == "screenguard-tra" || p.name == "screenguard-tray")
        .map(|p| p.uid)
        .collect()
}

/// The session variables the tray needs, from a process of `uid` that has a
/// display: preferably one in session `session_id`. None if there is none.
pub fn session_env(procs: &[ProcInfo], uid: u32, session_id: &str) -> Option<BTreeMap<String, String>> {
    let has_display = |p: &&ProcInfo| {
        p.uid == uid && (p.env.contains_key("WAYLAND_DISPLAY") || p.env.contains_key("DISPLAY"))
    };
    let candidates: Vec<&ProcInfo> = procs.iter().filter(has_display).collect();
    let chosen = candidates
        .iter()
        .find(|p| p.env.get("XDG_SESSION_ID").map(String::as_str) == Some(session_id))
        .or_else(|| candidates.first())?;
    Some(
        SESSION_VARS
            .iter()
            .filter_map(|k| chosen.env.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(uid: u32, name: &str, env: &[(&str, &str)]) -> ProcInfo {
        ProcInfo {
            uid,
            name: name.into(),
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        }
    }

    #[test]
    fn reads_name_and_real_uid() {
        let status = "Name:\tscreenguard-tra\nUmask:\t0002\nState:\tS (sleeping)\nUid:\t1001\t1001\t1001\t1001\n";
        assert_eq!(parse_status(status), Some(("screenguard-tra".into(), 1001)));
        assert_eq!(parse_status("Name:\tx\n"), None);
    }

    #[test]
    fn reads_environ_pairs() {
        let env = parse_environ(b"WAYLAND_DISPLAY=wayland-0\0XDG_SESSION_ID=3\0EMPTY=\0broken\0");
        assert_eq!(env.get("WAYLAND_DISPLAY").map(String::as_str), Some("wayland-0"));
        assert_eq!(env.get("EMPTY").map(String::as_str), Some(""));
        assert_eq!(env.len(), 3);
    }

    #[test]
    fn finds_users_with_a_tray_by_the_cut_name() {
        let procs = [proc(1001, "screenguard-tra", &[]), proc(1000, "gnome-shell", &[]), proc(1002, "screenguard-age", &[])];
        assert_eq!(tray_uids(&procs), [1001].into_iter().collect());
    }

    #[test]
    fn takes_the_display_from_the_users_own_session() {
        let procs = [
            proc(1001, "bash", &[("PATH", "/usr/bin")]), // no display
            proc(1000, "gnome-shell", &[("WAYLAND_DISPLAY", "wayland-9"), ("XDG_SESSION_ID", "3")]), // someone else
            proc(1001, "gnome-shell", &[("WAYLAND_DISPLAY", "wayland-1"), ("XDG_SESSION_ID", "7"), ("HOME", "/home/kid")]),
            proc(1001, "Xwayland", &[("DISPLAY", ":0"), ("WAYLAND_DISPLAY", "wayland-0"), ("XDG_SESSION_ID", "3"),
                                     ("XDG_CURRENT_DESKTOP", "GNOME")]),
        ];
        let env = session_env(&procs, 1001, "3").unwrap();
        assert_eq!(env.get("WAYLAND_DISPLAY").map(String::as_str), Some("wayland-0"));
        assert_eq!(env.get("DISPLAY").map(String::as_str), Some(":0"));
        assert_eq!(env.get("XDG_CURRENT_DESKTOP").map(String::as_str), Some("GNOME"));
        // only the session variables are passed on
        assert!(!env.contains_key("XDG_SESSION_ID") && !env.contains_key("HOME"));
        // another session id: still one of the user's own displays
        assert!(session_env(&procs, 1001, "99").is_some());
        // a user with no display anywhere: nothing
        assert!(session_env(&procs, 1005, "1").is_none());
    }
}
