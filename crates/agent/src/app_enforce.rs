//! Closing apps whose group is out of time or blocked (#27 Phase 2, steps
//! 2.10–2.12).
//!
//! Safety rules (docs/feature-app-usage-limits.md, "Enforcement"): only
//! processes of a managed child's UID, only apps that matched a limited group
//! (never the "other" bucket: session, services, desktop components), never the
//! agent or tray. Signals go to the exact processes identified as the app — not
//! to a whole cgroup, which may hold unrelated processes (e.g. a terminal's scope)
//! — and each process's start time is re-checked first so a reused PID is never hit.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use common::apps::AppId;
use common::models::{AppApprovalConfig, AppGroupConfig};

use crate::app_ident::Shown;
use crate::app_limits::GroupStatus;

/// Between "will close in N seconds" and SIGTERM, and again before SIGKILL.
pub const GRACE: Duration = Duration::from_secs(10);
/// An app is closed once it shows a window: closed before that, GNOME keeps
/// waiting for the window it launched (busy cursor, further clicks ignored for
/// 10-20 s). One still without a window after this long is closed anyway — a
/// windowless program, or one drawing in a way `shows_window` doesn't see.
pub const NO_WINDOW_AFTER: Duration = Duration::from_secs(10);
/// A relaunch within this time is closed at once, without a new warning delay.
pub const RELAUNCH_WINDOW: Duration = Duration::from_secs(60);
/// One launch can show up as several top processes (wrappers, helpers that
/// outlive their parent): within this time an app gets one notice, not several.
pub const SAME_LAUNCH: Duration = Duration::from_secs(3);

/// A running process that belongs to an app (counted or autostarted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningProc {
    pub pid: u32,
    pub ppid: u32,
    /// Started with the session (XDG autostart): not subject to new-app approval.
    pub autostart: bool,
    /// Started by D-Bus as a background service (`--gapplication-service`):
    /// GNOME does that both for a real launch and to get search results while
    /// the child types in the overview. Only one with a window is a launch.
    pub service: bool,
    /// How long the process has been running.
    pub age: Duration,
    pub start_ticks: u64,
    pub uid: u32,
    pub app_id: AppId,
    pub comm: String,
    pub exe: Option<String>,
}

/// Why an app gets closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Its group used up today's time: warn, then close.
    Limit,
    /// Its group is blocked today (0 minutes): close at once.
    Blocked,
    /// It is in the predefined Blocked group, the parents' block list: never
    /// allowed, not just today. Closed at once.
    BlockList,
    /// New-app approval: not approved yet — close at once and ask the parents.
    NeedsApproval,
    /// New-app approval: a parent said no.
    Denied,
    /// New-app approval: asked for, kept in the Blocked group until the parents
    /// decide — "still waiting", not "not allowed".
    Waiting,
}

impl Reason {
    fn immediate(self) -> bool {
        self != Reason::Limit
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub pid: u32,
    pub start_ticks: u64,
    /// The app's top process (its parent isn't the same app): the only one that
    /// gets SIGTERM, so the app can close its own helpers cleanly.
    pub top: bool,
    pub uid: u32,
    pub app_id: AppId,
    /// Group (limits) or the app id (approval) — notices are rate-limited per key.
    pub key: String,
    pub group_name: String,
    pub app_name: String,
    pub reason: Reason,
}

/// Asked for and not decided on yet (only servers that tell; see `AppApprovalConfig::pending`).
fn waiting_for_parents(approval: Option<&AppApprovalConfig>, app: &str) -> bool {
    approval.and_then(|a| a.pending.as_ref()).is_some_and(|p| p.iter().any(|x| x == app))
}

/// Processes to close, and how many would be closed once they show a window.
#[derive(Debug, Default)]
pub struct Selection {
    pub targets: Vec<Target>,
    /// Apps that may not run but get no close yet, as they have no window (yet):
    /// a launch whose window is coming, or a search provider.
    pub waiting_for_window: usize,
}

/// Processes to close: apps not approved (when new-app approval is on), and apps
/// in a group that is exhausted or blocked today. An app counts once one of its
/// processes shows a window (`shows_window`), or after `NO_WINDOW_AFTER` without
/// one — except a background D-Bus service, which waits for its window.
/// What still applies to a child's apps during a parent pass: the apps the
/// parents blocked. Group limits and the approval of new apps are lifted, also
/// for apps still waiting for an answer.
pub fn blocked_during_pass(groups: &[AppGroupConfig], approval: Option<&AppApprovalConfig>) -> Vec<AppGroupConfig> {
    let pending = approval.and_then(|a| a.pending.as_deref()).unwrap_or_default();
    let mut blocked: Vec<AppGroupConfig> = groups.iter().filter(|g| g.builtin.as_deref() == Some("blocked")).cloned().collect();
    for g in &mut blocked {
        g.rules.retain(|r| !pending.contains(&r.value));
    }
    blocked
}

pub fn select(
    procs: &[RunningProc],
    status: &HashMap<u32, Vec<GroupStatus>>,
    groups: &HashMap<u32, Vec<AppGroupConfig>>,
    approval: &HashMap<u32, AppApprovalConfig>,
    names: &HashMap<(u32, AppId), Shown>,
    managed: &HashSet<u32>,
    shows_window: &dyn Fn(u32) -> bool,
) -> Selection {
    let mut out = Vec::new();
    let mut waiting = 0;
    for p in procs {
        // (a) a managed child's process, never root or a system account
        if p.uid < 1000 || !managed.contains(&p.uid) {
            continue;
        }
        // never ScreenGuard itself
        let own = |s: &str| s.contains("screenguard");
        if own(&p.comm) || p.exe.as_deref().is_some_and(own) {
            continue;
        }
        let shown = names.get(&(p.uid, p.app_id.clone()));
        let app_name = shown.map_or(p.app_id.name.clone(), |s| s.name.clone());
        let id = p.app_id.to_string();
        // autostarted tray apps were there before the mode was on; their usage
        // is never counted, so they would never be "already used" — leave them
        // to group limits only
        let cats = shown.map(|s| s.categories.as_slice()).unwrap_or(&[]);
        let gs = groups.get(&p.uid);
        let order: Vec<(&str, &[common::apps::GroupRule])> = gs.into_iter().flatten().map(|g| (g.id.as_str(), g.rules.as_slice())).collect();
        let group = common::apps::assign_group(&order, &id, cats);
        // Tools and System open without asking
        let no_approval = gs.into_iter().flatten().any(|g| Some(g.id.as_str()) == group && g.no_approval);
        if let Some(a) = approval.get(&p.uid).filter(|a| !p.autostart && !no_approval && !a.approved.contains(&id)) {
            let reason = if a.denied.contains(&id) { Reason::Denied } else { Reason::NeedsApproval };
            out.push(Target { pid: p.pid, start_ticks: p.start_ticks, top: true, uid: p.uid, app_id: p.app_id.clone(), key: id, group_name: String::new(), app_name, reason });
            continue;
        }
        let Some(st) = status.get(&p.uid) else { continue };
        // (b) its group (one per app) has a limit and no time left
        let hit = st.iter().filter(|s| s.exhausted()).find(|s| Some(s.group_id.as_str()) == group);
        if let Some(s) = hit {
            out.push(Target {
                pid: p.pid,
                start_ticks: p.start_ticks,
                top: true,
                uid: p.uid,
                app_id: p.app_id.clone(),
                key: s.group_id.clone(),
                group_name: s.name.clone(),
                app_name,
                reason: if waiting_for_parents(approval.get(&p.uid), &id) {
                    Reason::Waiting
                } else if gs.into_iter().flatten().any(|g| g.id == s.group_id && g.builtin.as_deref() == Some("blocked")) {
                    Reason::BlockList
                } else if s.blocked() {
                    Reason::Blocked
                } else {
                    Reason::Limit
                },
            });
        }
    }
    // wait for each app's window (per app: its helpers never have one)
    let by_pid: HashMap<u32, &RunningProc> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut ready: HashMap<(u32, AppId), bool> = HashMap::new();
    for t in &out {
        let key = (t.uid, t.app_id.clone());
        if ready.contains_key(&key) {
            continue;
        }
        let of_app: Vec<&RunningProc> = out.iter().filter(|o| (o.uid, &o.app_id) == (t.uid, &t.app_id)).filter_map(|o| by_pid.get(&o.pid).copied()).collect();
        let service = of_app.iter().any(|p| p.service);
        let oldest = of_app.iter().map(|p| p.age).max().unwrap_or_default();
        let go = of_app.iter().any(|p| shows_window(p.pid)) || (!service && oldest >= NO_WINDOW_AFTER);
        if !go {
            waiting += 1;
        }
        ready.insert(key, go);
    }
    out.retain(|t| ready[&(t.uid, t.app_id.clone())]);
    // a target whose parent is a target of the same app is a helper, not the top
    let of_app: HashMap<u32, AppId> = procs.iter().map(|p| (p.pid, p.app_id.clone())).collect();
    let targeted: HashSet<u32> = out.iter().map(|t| t.pid).collect();
    let parents: HashMap<u32, u32> = procs.iter().map(|p| (p.pid, p.ppid)).collect();
    for t in &mut out {
        if let Some(pp) = parents.get(&t.pid) {
            t.top = !(targeted.contains(pp) && of_app.get(pp) == Some(&t.app_id));
        }
    }
    Selection { targets: out, waiting_for_window: waiting }
}

/// Whether a process draws a window: it holds graphics buffers, as open files
/// (GTK 4: dmabuf, sync files, the render node) or mapped memory (GTK 3:
/// `memfd:gdk-wayland` shared-memory buffers; MIT-SHM segments on X11). A
/// search provider holds none of these — only the mouse cursor's buffer
/// (`memfd:wayland-cursor`), which every GTK 3 process makes at start.
pub fn shows_window(pid: u32) -> bool {
    let fds = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .any(|l| is_window_buffer(&l.to_string_lossy()));
    fds || std::fs::read_to_string(format!("/proc/{pid}/maps"))
        .is_ok_and(|m| m.lines().filter_map(|l| l.split_whitespace().nth(5)).any(is_window_buffer))
}

fn is_window_buffer(path: &str) -> bool {
    path.starts_with("/dmabuf:")
        || path.starts_with("/dev/dri/")
        || path.starts_with("/dev/udmabuf")
        || path == "anon_inode:sync_file"
        || path.starts_with("/SYSV")
        || (path.starts_with("/memfd:") && !path.starts_with("/memfd:wayland-cursor"))
}

/// What became of an app the child asked the parents about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Approved and its group has time today: the child may use it now.
    Allowed,
    /// The parents said no: on the denied list (servers from before the Blocked
    /// group), or "keep blocked" (decided, still in a closed group).
    Denied,
    /// The mode was turned off: nothing to tell.
    Dropped,
}

/// Apps the child asked about (`awaiting`: (uid, app id) → categories) whose
/// fate is now known. A new app shows up as approved right away — known to the
/// server, kept closed by the Blocked group — so "approved" alone doesn't mean
/// allowed: only when its group also has time left (the parents took it out of
/// Blocked, or gave that group time). Users missing from `approval` are skipped.
pub fn decided(
    awaiting: &HashMap<(u32, String), Vec<String>>,
    approval: &HashMap<u32, Option<AppApprovalConfig>>,
    groups: &HashMap<u32, Vec<AppGroupConfig>>,
    status: &HashMap<u32, Vec<GroupStatus>>,
) -> Vec<((u32, String), Decision)> {
    let mut out = Vec::new();
    for ((uid, app), cats) in awaiting {
        let Some(mode) = approval.get(uid) else { continue };
        let Some(a) = mode else {
            out.push(((*uid, app.clone()), Decision::Dropped));
            continue;
        };
        if a.denied.contains(app) {
            out.push(((*uid, app.clone()), Decision::Denied));
            continue;
        }
        if !a.approved.contains(app) {
            continue; // the server hasn't seen the request yet
        }
        if waiting_for_parents(Some(a), app) {
            continue;
        }
        let gs = groups.get(uid).map(Vec::as_slice).unwrap_or(&[]);
        let order: Vec<(&str, &[common::apps::GroupRule])> = gs.iter().map(|g| (g.id.as_str(), g.rules.as_slice())).collect();
        let group = common::apps::assign_group(&order, app, cats);
        let closed = group.is_some_and(|g| status.get(uid).is_some_and(|st| st.iter().any(|s| s.group_id == g && s.exhausted())));
        if !closed {
            out.push(((*uid, app.clone()), Decision::Allowed));
        } else if a.pending.is_some() {
            // the server tells what's still waiting: this one was decided, and stays closed
            out.push(((*uid, app.clone()), Decision::Denied));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Sending signals, so the closing logic can be tested without killing anything.
pub trait Signals {
    /// The process still exists and is the same one (same start time).
    fn alive(&self, pid: u32, start_ticks: u64) -> bool;
    fn term(&self, pid: u32, start_ticks: u64);
    fn kill(&self, pid: u32, start_ticks: u64);
}

/// A notification to show the child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub uid: u32,
    pub app_id: AppId,
    pub group_name: String,
    pub app_name: String,
    pub reason: Reason,
    /// Seconds until the app closes (0 = closing now).
    pub closes_in: u64,
}

#[derive(Debug, Clone, Copy)]
enum Stage {
    Warned(Instant),
    Termed(Instant),
}

#[derive(Default)]
pub struct Closer {
    stage: HashMap<(u32, u64), Stage>,
    /// (uid, group or app key) → when the child was last told about it: a
    /// relaunch within `RELAUNCH_WINDOW` closes at once.
    told: HashMap<(u32, String), Instant>,
    /// (uid, app) → when the child was last told it was closed (`SAME_LAUNCH`).
    noticed: HashMap<(u32, AppId), Instant>,
}

impl Closer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Advances every target one step: warn → (grace) → SIGTERM → (grace) → SIGKILL.
    /// Blocked groups and relaunches skip the warning delay. Targets that are gone
    /// (exited, or the group got more time) are forgotten. Every launch the child
    /// makes gets a notice (one per app, however many processes it has).
    pub fn enforce(&mut self, now: Instant, targets: &[Target], sig: &dyn Signals) -> Vec<Notice> {
        let wanted: HashSet<(u32, u64)> = targets.iter().map(|t| (t.pid, t.start_ticks)).collect();
        self.stage.retain(|k, _| wanted.contains(k));
        self.told.retain(|_, at| now.duration_since(*at) < RELAUNCH_WINDOW * 10);
        self.noticed.retain(|_, at| now.duration_since(*at) < SAME_LAUNCH);

        let mut notices = Vec::new();
        for t in targets {
            let key = (t.pid, t.start_ticks);
            if !sig.alive(t.pid, t.start_ticks) {
                self.stage.remove(&key);
                continue;
            }
            let told_key = (t.uid, t.key.clone());
            let recently_told = self.told.get(&told_key).is_some_and(|at| now.duration_since(*at) < RELAUNCH_WINDOW);
            match self.stage.get(&key).copied() {
                None => {
                    let immediate = t.reason.immediate() || recently_told;
                    self.told.insert(told_key, now);
                    let notice_key = (t.uid, t.app_id.clone());
                    if t.top && !self.noticed.contains_key(&notice_key) {
                        self.noticed.insert(notice_key, now);
                        notices.push(Notice {
                            uid: t.uid,
                            app_id: t.app_id.clone(),
                            group_name: t.group_name.clone(),
                            app_name: t.app_name.clone(),
                            reason: t.reason,
                            closes_in: if immediate { 0 } else { GRACE.as_secs() },
                        });
                    }
                    if immediate {
                        if t.top {
                            tracing::info!("uid={}: closing '{}' (pid {}, {:?} {})", t.uid, t.app_name, t.pid, t.reason, t.group_name);
                            sig.term(t.pid, t.start_ticks);
                        }
                        self.stage.insert(key, Stage::Termed(now));
                    } else {
                        self.stage.insert(key, Stage::Warned(now));
                    }
                }
                Some(Stage::Warned(at)) if now.duration_since(at) >= GRACE => {
                    if t.top {
                        tracing::info!("uid={}: closing '{}' (pid {}, {:?} {})", t.uid, t.app_name, t.pid, t.reason, t.group_name);
                        sig.term(t.pid, t.start_ticks);
                    }
                    self.stage.insert(key, Stage::Termed(now));
                }
                Some(Stage::Termed(at)) if now.duration_since(at) >= GRACE => {
                    tracing::info!("uid={}: '{}' still running after the grace period, killing pid {}", t.uid, t.app_name, t.pid);
                    sig.kill(t.pid, t.start_ticks);
                }
                _ => {}
            }
        }
        notices
    }
}

/// Real signals, re-checking `/proc/<pid>/stat` start time right before each one.
pub struct ProcSignals;

impl ProcSignals {
    fn start_ticks(pid: u32) -> Option<u64> {
        let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        s.get(s.rfind(')')? + 2..)?.split_whitespace().nth(19)?.parse().ok()
    }

    fn send(pid: u32, start_ticks: u64, signal: libc::c_int) {
        if pid > 1 && Self::start_ticks(pid) == Some(start_ticks) {
            // SAFETY: plain kill(2) on a pid we just verified; no memory involved.
            unsafe {
                libc::kill(pid as libc::pid_t, signal);
            }
        }
    }
}

impl Signals for ProcSignals {
    fn alive(&self, pid: u32, start_ticks: u64) -> bool {
        Self::start_ticks(pid) == Some(start_ticks)
    }
    fn term(&self, pid: u32, start_ticks: u64) {
        Self::send(pid, start_ticks, libc::SIGTERM);
    }
    fn kill(&self, pid: u32, start_ticks: u64) {
        Self::send(pid, start_ticks, libc::SIGKILL);
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use common::apps::{GroupRule, RuleKind};
    use common::models::DailyLimit;
    use std::cell::RefCell;

    fn proc_(pid: u32, uid: u32, app: &str, comm: &str) -> RunningProc {
        RunningProc { pid, ppid: 1, autostart: false, service: false, age: Duration::from_secs(60), start_ticks: 100 + pid as u64, uid, app_id: AppId::parse(app).unwrap(), comm: comm.into(), exe: Some(format!("/usr/bin/{comm}")) }
    }

    fn targets(
        procs: &[RunningProc],
        status: &HashMap<u32, Vec<GroupStatus>>,
        groups: &HashMap<u32, Vec<AppGroupConfig>>,
        approval: &HashMap<u32, AppApprovalConfig>,
        names: &HashMap<(u32, AppId), Shown>,
        managed: &HashSet<u32>,
    ) -> Vec<Target> {
        select(procs, status, groups, approval, names, managed, &|_| true).targets
    }

    #[test]
    fn an_app_is_closed_once_it_shows_a_window() {
        let managed: HashSet<u32> = [1001].into();
        let (st, gs, names) = setup(0, 0); // blocked
        let none = HashMap::new();
        let young = |pid, ppid| RunningProc { ppid, age: Duration::from_secs(1), ..proc_(pid, 1001, "desktop:supertux", "supertux2") };
        // just started, no window yet: wait (one app, however many processes)
        let s = select(&[young(10, 1), young(11, 10)], &st, &gs, &none, &names, &managed, &|_| false);
        assert_eq!((s.targets.len(), s.waiting_for_window), (0, 1));
        // a helper shows the window: the whole app goes, the top gets SIGTERM
        let s = select(&[young(10, 1), young(11, 10)], &st, &gs, &none, &names, &managed, &|pid| pid == 11);
        assert_eq!(s.targets.iter().map(|t| (t.pid, t.top)).collect::<Vec<_>>(), vec![(10, true), (11, false)]);
        // never a window: closed anyway after NO_WINDOW_AFTER
        let old = RunningProc { age: NO_WINDOW_AFTER, ..young(10, 1) };
        assert_eq!(select(&[old], &st, &gs, &none, &names, &managed, &|_| false).targets.len(), 1);
        // a background D-Bus service (search provider) waits for its window however old
        let svc = RunningProc { service: true, age: Duration::from_secs(600), ..young(12, 1) };
        let s = select(&[svc.clone()], &st, &gs, &none, &names, &managed, &|_| false);
        assert_eq!((s.targets.len(), s.waiting_for_window), (0, 1));
        assert_eq!(select(&[svc], &st, &gs, &none, &names, &managed, &|_| true).targets.len(), 1);
    }

    #[test]
    fn window_buffers_are_told_from_the_cursor() {
        assert!(is_window_buffer("/memfd:gdk-wayland (deleted)"));
        assert!(is_window_buffer("/dmabuf:"));
        assert!(is_window_buffer("anon_inode:sync_file"));
        assert!(is_window_buffer("/dev/dri/renderD128"));
        assert!(!is_window_buffer("/memfd:wayland-cursor (deleted)"));
        assert!(!is_window_buffer("anon_inode:[eventfd]"));
        assert!(!is_window_buffer("/usr/lib/x86_64-linux-gnu/libgtk-3.so.0"));
    }

    #[test]
    fn this_test_process_has_no_window() {
        assert!(!shows_window(std::process::id()));
    }

    type Setup = (HashMap<u32, Vec<GroupStatus>>, HashMap<u32, Vec<AppGroupConfig>>, HashMap<(u32, AppId), Shown>);

    fn setup(remaining: i64, limit: u32) -> Setup {
        let g = AppGroupConfig {
            id: "games".into(),
            name: "Games".into(),
            builtin: Some("games".into()),
            rules: vec![GroupRule { kind: RuleKind::Category, value: "Game".into(), exclude: false }, GroupRule { kind: RuleKind::Prefix, value: "steam:".into(), exclude: false }],
            daily_limits: vec![DailyLimit { day_of_week: 0, allowed_minutes: limit }],
            adjustment_today: 0,
            no_approval: false,
        };
        let st = GroupStatus { group_id: "games".into(), name: "Games".into(), limit_minutes: limit, used_seconds: 0, remaining_seconds: remaining };
        let names: HashMap<(u32, AppId), Shown> = [
            ((1001, AppId::parse("desktop:supertux").unwrap()), Shown { name: "SuperTux".into(), icon: None, categories: vec!["Game".into()] }),
            ((1001, AppId::parse("desktop:firefox").unwrap()), Shown { name: "Firefox".into(), icon: None, categories: vec!["WebBrowser".into()] }),
        ]
        .into();
        ([(1001, vec![st])].into(), [(1001, vec![g])].into(), names)
    }

    #[test]
    fn only_exhausted_group_apps_of_managed_children_are_targets() {
        let managed: HashSet<u32> = [1001].into();
        let procs = [
            proc_(10, 1001, "desktop:supertux", "supertux2"),
            proc_(11, 1001, "steam:570", "dota2"),
            proc_(12, 1001, "desktop:firefox", "firefox"),           // not in the group
            proc_(13, 1000, "desktop:supertux", "supertux2"),        // the parent's process
            proc_(14, 0, "desktop:supertux", "supertux2"),           // root
            proc_(15, 1001, "desktop:supertux", "screenguard-tray"), // never ourselves
        ];
        let none = HashMap::new();
        let (st, gs, names) = setup(0, 60);
        let t = targets(&procs, &st, &gs, &none, &names, &managed);
        assert_eq!(t.iter().map(|t| t.pid).collect::<Vec<_>>(), vec![10, 11]);
        assert_eq!((t[0].app_name.as_str(), t[0].group_name.as_str(), t[0].reason), ("SuperTux", "Games", Reason::Limit));
        // time left: nothing to close
        let (st, gs, names) = setup(300, 60);
        assert!(targets(&procs, &st, &gs, &none, &names, &managed).is_empty());
        // blocked day
        let (st, gs, names) = setup(0, 0);
        assert_eq!(targets(&procs, &st, &gs, &none, &names, &managed)[0].reason, Reason::Blocked);

        // new-app approval: everything not approved, even with time left; denied is distinct
        let (st, gs, names) = setup(300, 60);
        let approval: HashMap<u32, AppApprovalConfig> =
            [(1001, AppApprovalConfig { approved: vec!["desktop:firefox".into()], denied: vec!["steam:570".into()], pending: None })].into();
        let t = targets(&procs, &st, &gs, &approval, &names, &managed);
        let r: Vec<(u32, Reason)> = t.iter().map(|t| (t.pid, t.reason)).collect();
        assert_eq!(r, vec![(10, Reason::NeedsApproval), (11, Reason::Denied)]); // firefox approved; others untouched

        // autostarted apps are not asked about (only group limits apply to them)
        let mut auto = proc_(16, 1001, "desktop:supertux", "supertux2");
        auto.autostart = true;
        assert!(targets(&[auto.clone()], &st, &gs, &approval, &names, &managed).is_empty());
        let (st0, gs0, names0) = setup(0, 60);
        assert_eq!(targets(&[auto], &st0, &gs0, &none, &names0, &managed)[0].reason, Reason::Limit);
    }

    #[test]
    fn tools_and_system_apps_open_without_asking() {
        let managed: HashSet<u32> = [1001].into();
        let (st, mut gs, mut names) = setup(300, 60);
        let cat = |v: &str, exclude| GroupRule { kind: RuleKind::Category, value: v.into(), exclude };
        let tools = |no_approval| AppGroupConfig {
            id: "tools".into(),
            name: "Tools".into(),
            builtin: Some("tools".into()),
            rules: vec![cat("Calculator", false), cat("TerminalEmulator", true)],
            daily_limits: vec![],
            adjustment_today: 0,
            no_approval,
        };
        let blocked = AppGroupConfig {
            id: "blocked".into(),
            name: "Blocked".into(),
            builtin: Some("blocked".into()),
            rules: vec![GroupRule { kind: RuleKind::AppId, value: "desktop:calc2".into(), exclude: false }],
            daily_limits: vec![DailyLimit { day_of_week: 0, allowed_minutes: 0 }],
            adjustment_today: 0,
            no_approval: false,
        };
        gs.get_mut(&1001).unwrap().extend([tools(true), blocked]);
        for (app, c) in [("desktop:calc", "Calculator"), ("desktop:calc2", "Calculator"), ("desktop:term", "TerminalEmulator")] {
            names.insert((1001, AppId::parse(app).unwrap()), Shown { name: app.into(), icon: None, categories: vec![c.into(), "Calculator".into()] });
        }
        let procs = [proc_(10, 1001, "desktop:calc", "calc"), proc_(11, 1001, "desktop:calc2", "calc2"), proc_(12, 1001, "desktop:term", "term")];
        let approval: HashMap<u32, AppApprovalConfig> = [(1001, AppApprovalConfig::default())].into();
        let r = |gs: &HashMap<u32, Vec<AppGroupConfig>>| targets(&procs, &st, gs, &approval, &names, &managed).iter().map(|t| (t.pid, t.reason)).collect::<Vec<_>>();
        // calc opens; one the parent put into Blocked and a terminal still ask
        assert_eq!(r(&gs), vec![(11, Reason::NeedsApproval), (12, Reason::NeedsApproval)]);
        // from a server that doesn't flag the group: asks, as before
        gs.get_mut(&1001).unwrap()[1] = tools(false);
        assert_eq!(r(&gs).len(), 3);
    }

    #[test]
    fn the_predefined_blocked_group_is_a_block_list_not_a_day_off() {
        let managed: HashSet<u32> = [1001].into();
        let procs = [proc_(10, 1001, "desktop:supertux", "supertux2")];
        let none = HashMap::new();
        // a group with 0 minutes today
        let (st, mut gs, names) = setup(0, 0);
        assert_eq!(targets(&procs, &st, &gs, &none, &names, &managed)[0].reason, Reason::Blocked);
        // the parents' block list
        gs.get_mut(&1001).unwrap()[0].builtin = Some("blocked".into());
        let t = targets(&procs, &st, &gs, &none, &names, &managed);
        assert_eq!(t[0].reason, Reason::BlockList);
        assert!(t[0].reason.immediate());
    }

    #[test]
    fn only_the_top_process_of_an_app_gets_sigterm() {
        let managed: HashSet<u32> = [1001].into();
        let (st, gs, names) = setup(0, 0); // blocked: close at once
        let mut main = proc_(10, 1001, "desktop:supertux", "supertux2");
        main.ppid = 900;
        let mut helper = proc_(11, 1001, "desktop:supertux", "supertux2");
        helper.ppid = 10;
        let mut helper2 = proc_(12, 1001, "desktop:supertux", "supertux2");
        helper2.ppid = 11;
        let t = targets(&[main, helper, helper2], &st, &gs, &HashMap::new(), &names, &managed);
        assert_eq!(t.iter().map(|t| (t.pid, t.top)).collect::<Vec<_>>(), vec![(10, true), (11, false), (12, false)]);

        // the helpers ignore nothing here, but only pid 10 is signalled; after the
        // grace period anything left is killed
        let sig = FakeSignals { ignores_term: [10, 11, 12].into(), ..Default::default() };
        let mut c = Closer::new();
        let t0 = Instant::now();
        c.enforce(t0, &t, &sig);
        assert_eq!(*sig.log.borrow(), vec![("term", 10)]);
        c.enforce(t0 + GRACE, &t, &sig);
        assert_eq!(*sig.log.borrow(), vec![("term", 10), ("kill", 10), ("kill", 11), ("kill", 12)]);
    }

    #[test]
    fn an_app_is_allowed_only_once_out_of_a_closed_group() {
        let blocked = AppGroupConfig {
            id: "blocked".into(),
            name: "Blocked".into(),
            builtin: None,
            rules: vec![GroupRule { kind: RuleKind::AppId, value: "desktop:calc".into(), exclude: false }],
            daily_limits: (0..7).map(|d| DailyLimit { day_of_week: d, allowed_minutes: 0 }).collect(),
            adjustment_today: 0,
            no_approval: false,
        };
        let st = GroupStatus { group_id: "blocked".into(), name: "Blocked".into(), limit_minutes: 0, used_seconds: 0, remaining_seconds: 0 };
        let awaiting: HashMap<(u32, String), Vec<String>> = [((1001, "desktop:calc".to_string()), vec![])].into();
        let status: HashMap<u32, Vec<GroupStatus>> = [(1001, vec![st])].into();
        let mode = |approved: &[&str], denied: &[&str]| -> HashMap<u32, Option<AppApprovalConfig>> {
            [(1001, Some(AppApprovalConfig { approved: approved.iter().map(|s| s.to_string()).collect(), denied: denied.iter().map(|s| s.to_string()).collect(), pending: None }))].into()
        };
        let in_blocked: HashMap<u32, Vec<AppGroupConfig>> = [(1001, vec![blocked.clone()])].into();
        let out_of_blocked: HashMap<u32, Vec<AppGroupConfig>> = [(1001, vec![AppGroupConfig { rules: vec![], ..blocked }])].into();

        // request not seen by the server yet
        assert!(decided(&awaiting, &mode(&[], &[]), &in_blocked, &status).is_empty());
        // the server knows it now (approved) but put it into Blocked: still waiting
        assert!(decided(&awaiting, &mode(&["desktop:calc"], &[]), &in_blocked, &status).is_empty());
        // the parents dragged it out of Blocked
        let d = decided(&awaiting, &mode(&["desktop:calc"], &[]), &out_of_blocked, &status);
        assert_eq!(d, vec![((1001, "desktop:calc".to_string()), Decision::Allowed)]);
        // explicit denial (older servers), mode off, user unknown
        assert_eq!(decided(&awaiting, &mode(&[], &["desktop:calc"]), &in_blocked, &status)[0].1, Decision::Denied);
        let off: HashMap<u32, Option<AppApprovalConfig>> = [(1001, None)].into();
        assert_eq!(decided(&awaiting, &off, &in_blocked, &status)[0].1, Decision::Dropped);
        assert!(decided(&awaiting, &HashMap::new(), &in_blocked, &status).is_empty());
    }

    /// With a server that tells what's pending: waiting is not "not allowed",
    /// and "keep blocked" is told as a decision.
    #[test]
    fn waiting_for_parents_vs_kept_blocked() {
        let managed: HashSet<u32> = [1001].into();
        let (st, gs, names) = setup(0, 0); // supertux's group is blocked
        let cfg = |pending: Option<Vec<&str>>| -> HashMap<u32, AppApprovalConfig> {
            [(1001, AppApprovalConfig { approved: vec!["desktop:supertux".into()], denied: vec![], pending: pending.map(|p| p.iter().map(|s| s.to_string()).collect()) })].into()
        };
        let p = [proc_(10, 1001, "desktop:supertux", "supertux2")];
        let reason = |a: &HashMap<u32, AppApprovalConfig>| targets(&p, &st, &gs, a, &names, &managed)[0].reason;
        assert_eq!(reason(&cfg(Some(vec!["desktop:supertux"]))), Reason::Waiting);
        assert_eq!(reason(&cfg(Some(vec![]))), Reason::Blocked);
        assert_eq!(reason(&cfg(None)), Reason::Blocked); // older server: as before

        let awaiting: HashMap<(u32, String), Vec<String>> = [((1001, "desktop:supertux".to_string()), vec!["Game".to_string()])].into();
        let wrap = |a: HashMap<u32, AppApprovalConfig>| -> HashMap<u32, Option<AppApprovalConfig>> { a.into_iter().map(|(k, v)| (k, Some(v))).collect() };
        assert!(decided(&awaiting, &wrap(cfg(Some(vec!["desktop:supertux"]))), &gs, &st).is_empty()); // still waiting
        assert_eq!(decided(&awaiting, &wrap(cfg(Some(vec![]))), &gs, &st)[0].1, Decision::Denied); // kept blocked
        assert!(decided(&awaiting, &wrap(cfg(None)), &gs, &st).is_empty()); // older server: can't tell, keep waiting
    }

    #[derive(Default)]
    struct FakeSignals {
        dead: RefCell<HashSet<u32>>,
        ignores_term: HashSet<u32>,
        log: RefCell<Vec<(&'static str, u32)>>,
    }

    impl Signals for FakeSignals {
        fn alive(&self, pid: u32, _: u64) -> bool {
            !self.dead.borrow().contains(&pid)
        }
        fn term(&self, pid: u32, _: u64) {
            self.log.borrow_mut().push(("term", pid));
            if !self.ignores_term.contains(&pid) {
                self.dead.borrow_mut().insert(pid);
            }
        }
        fn kill(&self, pid: u32, _: u64) {
            self.log.borrow_mut().push(("kill", pid));
            self.dead.borrow_mut().insert(pid);
        }
    }

    fn target(pid: u32, blocked: bool) -> Target {
        Target {
            pid,
            start_ticks: 1,
            top: true,
            uid: 1001,
            app_id: AppId::parse("desktop:supertux").unwrap(),
            key: "games".into(),
            group_name: "Games".into(),
            app_name: "SuperTux".into(),
            reason: if blocked { Reason::Blocked } else { Reason::Limit },
        }
    }

    #[test]
    fn warn_then_term_then_kill() {
        let sig = FakeSignals { ignores_term: [10].into(), ..Default::default() };
        let mut c = Closer::new();
        let t0 = Instant::now();
        let n = c.enforce(t0, &[target(10, false)], &sig);
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].closes_in, 10);
        assert!(sig.log.borrow().is_empty()); // warned only
        c.enforce(t0 + Duration::from_secs(5), &[target(10, false)], &sig);
        assert!(sig.log.borrow().is_empty()); // still in grace
        c.enforce(t0 + Duration::from_secs(10), &[target(10, false)], &sig);
        assert_eq!(*sig.log.borrow(), vec![("term", 10)]);
        c.enforce(t0 + Duration::from_secs(20), &[target(10, false)], &sig); // ignored TERM
        assert_eq!(*sig.log.borrow(), vec![("term", 10), ("kill", 10)]);
        assert!(c.enforce(t0 + Duration::from_secs(25), &[target(10, false)], &sig).is_empty()); // gone
    }

    #[test]
    fn blocked_and_relaunched_apps_close_at_once_with_a_notice_each_time() {
        let sig = FakeSignals::default();
        let mut c = Closer::new();
        let t0 = Instant::now();
        let n = c.enforce(t0, &[target(20, true)], &sig);
        assert_eq!((n.len(), n[0].reason, n[0].closes_in), (1, Reason::Blocked, 0));
        assert_eq!(*sig.log.borrow(), vec![("term", 20)]);
        // relaunched 5 s later as a new process: closed at once, and told again
        let n = c.enforce(t0 + Duration::from_secs(5), &[target(21, false)], &sig);
        assert_eq!((n.len(), n[0].closes_in), (1, 0));
        assert_eq!(*sig.log.borrow(), vec![("term", 20), ("term", 21)]);
        let n = c.enforce(t0 + Duration::from_secs(70), &[target(22, true)], &sig);
        assert_eq!(n.len(), 1);
    }

    #[test]
    fn two_blocked_apps_in_the_same_group_each_get_a_notice() {
        let sig = FakeSignals::default();
        let mut c = Closer::new();
        let t0 = Instant::now();
        let clocks = Target { app_id: AppId::parse("desktop:clocks").unwrap(), app_name: "Clocks".into(), ..target(40, true) };
        let calc = Target { app_id: AppId::parse("desktop:calc").unwrap(), app_name: "Calculator".into(), ..target(41, true) };
        let n = c.enforce(t0, &[clocks], &sig);
        assert_eq!(n.iter().map(|n| n.app_name.as_str()).collect::<Vec<_>>(), vec!["Clocks"]);
        let n = c.enforce(t0 + Duration::from_millis(400), &[calc], &sig);
        assert_eq!(n.iter().map(|n| n.app_name.as_str()).collect::<Vec<_>>(), vec!["Calculator"]);
    }

    #[test]
    fn one_launch_with_several_processes_gets_one_notice() {
        let sig = FakeSignals::default();
        let mut c = Closer::new();
        let t0 = Instant::now();
        // a wrapper and the real app, both top processes; plus a helper
        let helper = Target { top: false, ..target(52, true) };
        let n = c.enforce(t0, &[target(50, true), target(51, true), helper], &sig);
        assert_eq!(n.len(), 1);
        // a helper that outlived its parent shows up a moment later: same launch
        let n = c.enforce(t0 + Duration::from_secs(1), &[target(53, true)], &sig);
        assert!(n.is_empty());
    }

    #[test]
    fn more_time_cancels_a_pending_close() {
        let sig = FakeSignals::default();
        let mut c = Closer::new();
        let t0 = Instant::now();
        c.enforce(t0, &[target(30, false)], &sig);
        c.enforce(t0 + Duration::from_secs(5), &[], &sig); // the parent added time
        c.enforce(t0 + Duration::from_secs(15), &[], &sig);
        assert!(sig.log.borrow().is_empty());
    }

    /// Real processes: only the target dies, one that ignores SIGTERM is killed.
    #[test]
    fn real_signals_only_hit_the_targets() {
        use std::process::Command;
        let mut victim = Command::new("sleep").arg("300").spawn().unwrap();
        let mut stubborn = Command::new("sh").args(["-c", "trap '' TERM; while :; do sleep 1; done"]).spawn().unwrap();
        let mut bystander = Command::new("sleep").arg("300").spawn().unwrap();
        std::thread::sleep(Duration::from_millis(200)); // let sh install its trap
        let start = |pid: u32| ProcSignals::start_ticks(pid).unwrap();
        let t = |child: &std::process::Child| {
            let pid = child.id();
            Target { pid, start_ticks: start(pid), top: true, uid: 1001, app_id: AppId::parse("desktop:x").unwrap(), key: "g".into(), group_name: "G".into(), app_name: "x".into(), reason: Reason::Blocked }
        };
        let targets = [t(&victim), t(&stubborn)];
        // a wrong start time (reused PID) is never signalled
        let wrong = Target { start_ticks: targets[0].start_ticks + 1, ..targets[0].clone() };
        ProcSignals.term(wrong.pid, wrong.start_ticks);
        std::thread::sleep(Duration::from_millis(100));
        assert!(victim.try_wait().unwrap().is_none());

        let mut c = Closer::new();
        let t0 = Instant::now();
        c.enforce(t0, &targets, &ProcSignals); // blocked → SIGTERM now
        let reaped = |ch: &mut std::process::Child| (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            ch.try_wait().unwrap().is_some()
        });
        assert!(reaped(&mut victim));
        assert!(!reaped(&mut stubborn));
        c.enforce(t0 + GRACE, &targets, &ProcSignals); // still there → SIGKILL
        assert!(reaped(&mut stubborn));
        assert!(bystander.try_wait().unwrap().is_none(), "untargeted process must survive");
        bystander.kill().unwrap();
        let _ = bystander.wait();
    }

    #[test]
    fn a_pass_keeps_only_what_the_parents_blocked() {
        let rule = |v: &str| GroupRule { kind: common::apps::RuleKind::AppId, value: v.into(), exclude: false };
        let group = |id: &str, builtin: Option<&str>, apps: &[&str]| AppGroupConfig {
            id: id.into(),
            name: id.into(),
            builtin: builtin.map(Into::into),
            rules: apps.iter().map(|a| rule(a)).collect(),
            daily_limits: vec![],
            adjustment_today: 0,
            no_approval: false,
        };
        let groups = [group("games", Some("games"), &["desktop:game"]), group("blocked", Some("blocked"), &["desktop:bad", "desktop:new"])];
        let approval = AppApprovalConfig { approved: vec![], denied: vec![], pending: Some(vec!["desktop:new".into()]) };
        let left = blocked_during_pass(&groups, Some(&approval));
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].rules.iter().map(|r| r.value.as_str()).collect::<Vec<_>>(), ["desktop:bad"]);
        assert_eq!(blocked_during_pass(&groups, None)[0].rules.len(), 2);
    }
}
