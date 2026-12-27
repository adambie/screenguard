mod app_catalog;
mod app_enforce;
mod app_ident;
mod app_limits;
mod app_scan;
mod app_usage;
mod config;
mod db;
mod dbus;
mod discovery;
mod dns_proxy;
mod enforcement;
mod exec_watch;
mod heartbeat;
mod i18n;
mod nftables;
mod pairing;
mod session_kill;
mod status_dbus;
mod tray_start;
mod usage_history;
mod closed_apps;
mod users;
mod warnings;
mod web_filter;
mod ws_client;

use anyhow::{Context, Result, bail};
use db::{AgentMode, Db, ServerConnection};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

/// How to pair the agent with another server (or a new address), for log hints.
pub const RESET_COMMAND: &str = "curl -fsSL \
    https://github.com/adambie/screenguard/releases/latest/download/install.sh | sudo bash -s -- --reset";

/// Read `--flag value` or `--flag=value` out of the raw args (no clap in this crate).
fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(v) = a.strip_prefix(flag).and_then(|r| r.strip_prefix('=')) {
            return Some(v);
        }
        if a == flag {
            return it.next().map(String::as_str);
        }
    }
    None
}

/// Case-insensitive key for comparing two cloud-account values. Only used for
/// the equality check — the address is stored and sent to the server with its
/// original case preserved (the cloud account lookup may or may not fold case).
fn account_key(s: &str) -> String {
    s.trim().to_lowercase()
}

/// Whether the agent must drop its current pairing and re-pair, given whether it
/// is already paired, the account stored with that pairing, and the account it
/// was asked to use now.
///
/// Only an *explicit, different* `--cloud-account` (or `agent.toml` value)
/// triggers this. Starting with **no** account while paired is left alone — that
/// keeps `systemctl restart` (unit file carries no flag) from wiping a pairing,
/// and "go back to local" stays the job of `--reset`, same as switching servers.
fn should_rebind(paired: bool, stored: Option<&str>, requested: Option<&str>) -> bool {
    match (paired, requested) {
        (true, Some(req)) => stored.map(account_key) != Some(account_key(req)),
        _ => false,
    }
}

fn show_pairing_code() -> i32 {
    let paired = Db::open(None)
        .and_then(|db| db.get_agent_mode())
        .map(|m| m != AgentMode::Unpaired);
    match paired {
        Ok(true) => {
            println!("This agent is already paired. To pair it again, run: screenguard-agent --reset");
            return 3;
        }
        Ok(false) => {}
        Err(e) => {
            eprintln!("Cannot read agent state ({e:#}). Run this as root (sudo).");
            return 1;
        }
    }
    match pairing::read_code_file(std::path::Path::new(pairing::PAIRING_CODE_FILE), pairing::unix_now()) {
        Ok(Some(code)) => {
            println!("{code}");
            0
        }
        Ok(None) => {
            println!(
                "No pairing code yet — the agent is still looking for the server. \
                 Check: journalctl -u screenguard-agent -f"
            );
            2
        }
        Err(e) => {
            eprintln!("Cannot read {} ({e}). Run this as root (sudo).", pairing::PAIRING_CODE_FILE);
            1
        }
    }
}

/// Clears the pairing and replaces the stored server and web UI address: the
/// agent pairs again on its next start. Cached rules and usage stay.
fn reset(db: &Db, server_url: Option<&str>, webui_url: Option<&str>) -> Result<()> {
    let server_url = server_url.map(str::trim).filter(|s| !s.is_empty()).map(discovery::ensure_ws_path);
    let webui_url = webui_url.map(str::trim).filter(|s| !s.is_empty());
    db.reset_pairing()?;
    db.set_setting(db::SETTING_SERVER_URL, server_url.as_deref())?;
    db.set_setting(db::SETTING_WEBUI_URL, webui_url)?;
    match &server_url {
        Some(url) => println!("Agent reset. It will pair with {} on its next start.", wss_to_http(url)),
        // install.sh --reset greps the binary for "with mDNS on its next start" to
        // tell this agent from an older one: keep that text when rewording.
        None => println!("Agent reset. It will look for the server with mDNS on its next start."),
    }
    Ok(())
}

/// A paired agent starts offline: it enforces its cached rules until the server
/// answers, and the first connection switches it online (#57). The mode saved at
/// shutdown is no guide: only a dropped connection switches it to offline, so an
/// agent stopped while online and then started without reaching the server (no
/// network, server down or moved) stayed online, waiting for answers that never
/// came, and applied no limit. An agent already offline keeps its offline_since.
/// Returns whether the mode changed.
fn start_offline(db: &Db) -> Result<bool> {
    if db.get_agent_mode()? == AgentMode::Online {
        db.set_agent_mode(AgentMode::Offline)?;
        return Ok(true);
    }
    Ok(false)
}

/// The server address to show: the one paired with, else the one to pair with.
fn current_server(db: &Db) -> Result<Option<String>> {
    if let Some(conn) = db.get_server_connection()? {
        return Ok(Some(conn.server_url));
    }
    db.get_setting(db::SETTING_SERVER_URL)
}

fn show_server() -> i32 {
    match Db::open(None).and_then(|db| current_server(&db)) {
        Ok(Some(url)) => {
            println!("{}", wss_to_http(&url));
            0
        }
        Ok(None) => 2,
        Err(e) => {
            eprintln!("Cannot read agent state ({e:#}). Run this as root (sudo).");
            1
        }
    }
}

/// Whether two server addresses name the same endpoint (scheme and `/ws` aside).
fn same_server(a: &str, b: &str) -> bool {
    wss_to_http(&discovery::ensure_ws_path(a)) == wss_to_http(&discovery::ensure_ws_path(b))
}

fn wss_to_http(url: &str) -> String {
    let s = url.replacen("wss://", "https://", 1).replacen("ws://", "http://", 1);
    if let Some((scheme, rest)) = s.split_once("//") {
        let host_port = rest.split('/').next().unwrap_or(rest);
        format!("{scheme}//{host_port}")
    } else {
        s
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // Files the agent creates (database, journals, pairing code) are root's only (#44).
    common::private_files::private_umask();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let _ = libsystemd::daemon::notify(
        false,
        &[libsystemd::daemon::NotifyState::Status("starting".into())],
    );

    // rustls 0.23 with the `ring` provider does not auto-select a process-level
    // CryptoProvider; install it before any wss:// (cloud mode) connection.
    // Harmless when only ws:// is used.
    let _ = rustls::crypto::ring::default_provider().install_default();

    let args: Vec<String> = std::env::args().collect();

    // Handle --lock-cinnamon: lock the Cinnamon screensaver as the current session user and exit.
    // The agent spawns itself under the target uid with the user session bus set in the environment.
    if args.get(1).map(String::as_str) == Some("--lock-cinnamon") {
        std::process::exit(crate::dbus::lock_cinnamon_as_current_user().await);
    }

    // Handle --notify <summary> <body> [previous-id] [normal|critical] [sound]: send a desktop notification as the
    // current user (closing the previous one first), print its id (the last line of
    // stdout) and exit. The agent spawns
    // itself under the target uid, so at this point we are already that user.
    if args.get(1).map(String::as_str) == Some("--notify") {
        let summary = args.get(2).map(String::as_str).unwrap_or("");
        let body = args.get(3).map(String::as_str).unwrap_or("");
        let replaces = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(0);
        let style = crate::dbus::parse_notice_style(args.get(5).map(String::as_str), args.get(6).map(String::as_str));
        match crate::dbus::notify_as_current_user(summary, body, replaces, style).await {
            Ok(id) => println!("{id}"),
            Err(e) => tracing::warn!("Notification failed: {e}"),
        }
        return Ok(());
    }

    // Handle --show-pairing-code: print the code of the open pairing request and exit.
    // Exit status: 0 = code printed, 2 = no code yet, 3 = already paired.
    if args.iter().any(|a| a == "--show-pairing-code") {
        std::process::exit(show_pairing_code());
    }

    // Handle --show-server: print the server address this agent is paired with
    // (or will pair with) and exit. Exit status: 0 = printed, 2 = none set.
    if args.iter().any(|a| a == "--show-server") {
        std::process::exit(show_server());
    }

    // Handle --reset [--server-url=URL] [--webui-url=URL]: clear the pairing, set
    // the server to pair with next (none ⇒ mDNS discovery) and exit (#56).
    if args.iter().any(|a| a == "--reset") {
        let db = Db::open(None).context("Failed to open agent database")?;
        reset(&db, arg_value(&args, "--server-url"), arg_value(&args, "--webui-url"))?;
        return Ok(());
    }

    let cfg = config::load(None)?;
    tracing::info!("Agent starting, config loaded");

    // ── experimental cloud mode ───────────────────────────────────────────────
    // `--cloud-account <email>` (or `cloud_account` in agent.toml) binds this
    // agent to a cloud tenant and makes it connect to the cloud endpoint instead
    // of doing mDNS / local discovery. Absent ⇒ behaviour is byte-for-byte the
    // same as before this feature existed.
    let cloud_account: Option<String> = arg_value(&args, "--cloud-account")
        .map(str::to_string)
        .or_else(|| cfg.cloud_account.clone())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(acct) = cloud_account.as_deref().filter(|a| !a.contains('@')) {
        bail!(
            "--cloud-account expects an email address, got {acct:?}. \
             The account identifies your cloud tenant, not the server host \
             (use --server-url for a custom endpoint)."
        );
    }

    // Endpoint used only in cloud mode: --server-url > cloud_url > compiled default.
    let cloud_server_url: Option<String> = arg_value(&args, "--server-url")
        .map(str::to_string)
        .or_else(|| cfg.cloud_url.clone());

    let db = Arc::new(Mutex::new(
        Db::open(None).context("Failed to open agent database")?,
    ));

    let nft_available = nftables::is_available();
    {
        let db = db.lock().await;
        db.save_capability("web_filter", nft_available)?;
        if nft_available {
            tracing::info!("nft available — web filtering capability enabled");
        } else {
            tracing::warn!("nft not found — web filtering disabled. Install nftables to enable it.");
        }
    }

    let mode = {
        let db = db.lock().await;
        db.get_agent_mode()?
    };

    // The account this pairing was made with (None ⇒ a local pairing).
    let stored_account: Option<String> = {
        let db = db.lock().await;
        db.get_server_connection()?.and_then(|c| c.cloud_account)
    };
    // A different explicit `--cloud-account` means the old pairing + all
    // downloaded policy belong to another tenant and must be dropped first.
    // Absence of an account while paired is *not* a re-bind (see `should_rebind`).
    let rebind = should_rebind(
        mode != AgentMode::Unpaired,
        stored_account.as_deref(),
        cloud_account.as_deref(),
    );
    if rebind {
        tracing::warn!(
            "Cloud account changed ({} → {}); clearing this machine's pairing, \
             cached rules and usage — it will be UNMANAGED until the new account \
             approves it.",
            stored_account.as_deref().unwrap_or("<local>"),
            cloud_account.as_deref().unwrap_or("<local>"),
        );
        let db = db.lock().await;
        db.wipe_for_rebind()?;
    }

    // What actually goes on the wire: an explicit account wins, otherwise fall
    // back to the one saved with the pairing so reconnects after a plain restart
    // still tell the cloud server which tenant this agent belongs to.
    let effective_account: Option<String> =
        cloud_account.clone().or_else(|| stored_account.clone());

    if let Some(acct) = &effective_account {
        tracing::warn!("EXPERIMENTAL cloud mode: account {acct}");
    }

    let (server_url, auth_token) = if mode == AgentMode::Unpaired || rebind {
        let server_url = if cloud_account.is_some() {
            let url = cloud_server_url
                .clone()
                .unwrap_or_else(|| config::DEFAULT_CLOUD_URL.to_string());
            tracing::info!("Cloud mode: connecting to {url} (discovery skipped)");
            url
        } else {
            tracing::info!("Agent is unpaired, starting discovery + pairing flow");
            // The installer stores the address in the database (#56); agent.toml's
            // server_url only counts for installs made before that.
            let configured = db.lock().await.get_setting(db::SETTING_SERVER_URL)?
                .or_else(|| cfg.server_url.clone());
            discovery::resolve_server_url(configured.as_deref())
                .await?
                .context("Could not discover or connect to a management server")?
        };

        let result = pairing::run_pairing(&server_url, cloud_account.as_deref())
            .await
            .context("Pairing failed")?;

        {
            let db = db.lock().await;
            db.save_server_connection(&ServerConnection {
                server_url: server_url.clone(),
                auth_token: result.auth_token.clone(),
                agent_id: result.agent_id.clone(),
                cloud_account: cloud_account.clone(),
            })?;
            // Mode will be set to Online by heartbeat loop on first ConnectionEvent::Connected.
        }
        tracing::info!("Pairing complete, agent_id={}", result.agent_id);
        (server_url, result.auth_token)
    } else {
        let conn = {
            let db = db.lock().await;
            if start_offline(&db)? {
                tracing::info!("Using cached rules until the server answers");
            }
            db.get_server_connection()?.context(
                "Paired but no server_connection record found — run with --reset to re-pair",
            )?
        };
        if let Some(toml_url) = cfg.server_url.as_deref().filter(|u| !same_server(u, &conn.server_url)) {
            tracing::warn!(
                "agent.toml says server_url = {toml_url}, but this agent is paired with {} and keeps \
                 using it. To move it to another server run: {RESET_COMMAND}",
                wss_to_http(&conn.server_url)
            );
        }
        (conn.server_url, conn.auth_token)
    };

    tracing::info!("Connecting to server at {server_url}");

    let status_handle = {
        let stored_webui = db.lock().await.get_setting(db::SETTING_WEBUI_URL)?;
        let http_url = stored_webui
            .or_else(|| cfg.webui_url.clone())
            .unwrap_or_else(|| wss_to_http(&server_url));
        match status_dbus::start(http_url, db.clone()).await {
            Ok(h) => {
                tracing::info!("Tray D-Bus interface registered");
                Some(Arc::new(h))
            }
            Err(e) => {
                tracing::warn!("Tray D-Bus interface unavailable: {e}");
                None
            }
        }
    };

    let ws = ws_client::spawn(server_url, auth_token);

    let (session_tx, session_rx) = mpsc::channel(64);
    let dbus_monitor = dbus::DbusMonitor::new(session_tx)
        .await
        .context("Failed to connect to D-Bus system bus")?;
    tokio::spawn(async move {
        if let Err(e) = dbus_monitor.run().await {
            tracing::error!("D-Bus monitor error: {e}");
        }
    });

    let _ = libsystemd::daemon::notify(false, &[libsystemd::daemon::NotifyState::Ready]);
    tracing::info!("Agent ready");
    // Bring the tray back for children already logged in: an update stops it (#60).
    tray_start::spawn();

    if let Some(watchdog_dur) = libsystemd::daemon::watchdog_enabled(false) {
        let interval = watchdog_dur / 2;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            loop {
                ticker.tick().await;
                let _ = libsystemd::daemon::notify(
                    false,
                    &[libsystemd::daemon::NotifyState::Watchdog],
                );
            }
        });
    }

    let loop_handle = heartbeat::HeartbeatLoop::new(
        db.clone(),
        ws.outbound_tx,
        ws.inbound_rx,
        ws.connection_rx,
        session_rx,
        cfg.heartbeat_interval,
        cfg.user_scan_interval,
        cfg.min_uid,
        cfg.cache_ttl_hours,
        status_handle,
        nft_available,
        effective_account,
        cfg.app_tracking,
    );

    // SIGTERM: notify systemd STOPPING=1 then exit.
    tokio::spawn(async {
        if let Ok(mut signal) = tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::terminate(),
        ) {
            signal.recv().await;
            tracing::info!("SIGTERM received, shutting down");
            let _ = libsystemd::daemon::notify(
                false,
                &[libsystemd::daemon::NotifyState::Stopping],
            );
            std::process::exit(0);
        }
    });

    loop_handle.run().await
}

#[cfg(test)]
mod tests {
    use super::{arg_value, current_server, reset, same_server, should_rebind, start_offline};
    use crate::db::{self, AgentMode, Db, ServerConnection};

    #[test]
    fn agent_stopped_online_starts_offline() {
        let db = Db::open(Some(":memory:")).unwrap();
        db.set_agent_mode(AgentMode::Online).unwrap();
        assert!(start_offline(&db).unwrap());
        assert_eq!(db.get_agent_mode().unwrap(), AgentMode::Offline);
        assert!(db.get_offline_since().unwrap().is_some());
    }

    #[test]
    fn agent_already_offline_keeps_offline_since() {
        let db = Db::open(Some(":memory:")).unwrap();
        db.set_agent_mode(AgentMode::Offline).unwrap();
        db.conn_for_test().execute("UPDATE agent_state SET offline_since = 1000", []).unwrap();
        assert!(!start_offline(&db).unwrap());
        assert_eq!(db.get_agent_mode().unwrap(), AgentMode::Offline);
        assert_eq!(db.get_offline_since().unwrap(), Some(1000));
    }

    fn args(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn same_server_ignores_scheme_form_and_ws_path() {
        assert!(same_server("http://10.0.0.5:8080", "ws://10.0.0.5:8080/ws"));
        assert!(same_server("http://10.0.0.5:8080/", "ws://10.0.0.5:8080/ws"));
        assert!(!same_server("http://10.0.0.6:8080", "ws://10.0.0.5:8080/ws"));
    }

    #[test]
    fn reset_with_new_address_drops_pairing_and_stores_it() {
        let db = Db::open(Some(":memory:")).unwrap();
        db.save_server_connection(&ServerConnection {
            server_url: "ws://old:8080/ws".into(),
            auth_token: "t".into(),
            agent_id: "a".into(),
            cloud_account: None,
        }).unwrap();
        db.set_setting(db::SETTING_WEBUI_URL, Some("http://old:5000")).unwrap();

        reset(&db, Some("http://new:8080"), Some("http://new:5000")).unwrap();

        assert!(db.get_server_connection().unwrap().is_none());
        assert_eq!(current_server(&db).unwrap().as_deref(), Some("ws://new:8080/ws"));
        assert_eq!(db.get_setting(db::SETTING_WEBUI_URL).unwrap().as_deref(), Some("http://new:5000"));
    }

    #[test]
    fn reset_without_address_falls_back_to_discovery() {
        let db = Db::open(Some(":memory:")).unwrap();
        db.set_setting(db::SETTING_SERVER_URL, Some("ws://old:8080/ws")).unwrap();
        db.set_setting(db::SETTING_WEBUI_URL, Some("http://old:5000")).unwrap();

        reset(&db, Some(""), None).unwrap();

        assert_eq!(current_server(&db).unwrap(), None);
        assert_eq!(db.get_setting(db::SETTING_WEBUI_URL).unwrap(), None);
    }

    #[test]
    fn arg_value_reads_space_and_equals_forms() {
        assert_eq!(arg_value(&args(&["x", "--cloud-account", "a@b.net"]), "--cloud-account"), Some("a@b.net"));
        assert_eq!(arg_value(&args(&["x", "--cloud-account=a@b.net"]), "--cloud-account"), Some("a@b.net"));
        assert_eq!(arg_value(&args(&["x", "--other"]), "--cloud-account"), None);
        assert_eq!(arg_value(&args(&["x", "--cloud-account"]), "--cloud-account"), None); // no value
    }

    #[test]
    fn rebind_only_on_explicit_different_account() {
        // not paired yet -> never a rebind, whatever is asked
        assert!(!should_rebind(false, None, Some("a@x")));
        // same account, any case / whitespace -> no rebind
        assert!(!should_rebind(true, Some("a@x"), Some("a@x")));
        assert!(!should_rebind(true, Some("a@x"), Some("  A@X ")));
        // paired, no account requested (plain restart / flag dropped) -> left alone
        assert!(!should_rebind(true, Some("a@x"), None));
        assert!(!should_rebind(true, None, None));
        // genuinely different targets -> rebind
        assert!(should_rebind(true, Some("a@x"), Some("b@y")));
        assert!(should_rebind(true, None, Some("a@x")));
    }
}
