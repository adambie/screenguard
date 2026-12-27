# How ScreenGuard works

The details behind the features in the [README](../README.md): what the agent sends and accepts, how screen time and app time are measured, and what happens when time runs out.

- [What the agent does on your machine](#what-the-agent-does-on-your-machine)
- [Locking](#locking) — screen time, time windows, keeping tasks running
- [App usage](#app-usage) — how apps are recognised and what counts
- [App limits](#app-limits) — closing apps when a group's time is up
- [Blocking new apps](#blocking-new-apps)
- [Web pages](#web-pages)

## What the agent does on your machine

The agent behaves the same whether it reports to a server on your own network or to the [cloud instance](cloud.md) — only the address changes. Agent and protocol both live in this repository, so none of this has to be taken on trust.

**What the agent sends up** — the complete list (`crates/common/src/messages.rs`):

- `agent_hello` — machine ID, hostname, timezone, agent version
- `user_list_update` — UID, username and display name of each local account above `min_uid`
- `heartbeat` — per UID: seconds of active time since the last beat, an idle flag, the number of open sessions
- `usage_sync` — per UID and date: total seconds used
- `app_usage_sync` — per UID, date and app: the app's identifier, its menu name, icon name and menu categories, and total seconds; per app group: total seconds (off with `app_tracking = false`)
- `app_request` — per UID: the identifier, name and icon of an app the child asks to be allowed, from the window (a new app, or one in **Blocked**); agents before 0.10.36 sent it on the first start of a new app

That is all. App usage only names apps the child could start from the desktop menu (by their `.desktop` entry, Flatpak/Snap ID or Steam game ID) — never command lines, window titles, file names or URLs, which stay on the machine. No keystrokes, no screenshots, no file contents. Web page blocking runs entirely on the machine: the queries the local DNS proxy sees are never reported.

### What a server can ask the agent to do

The complete set (`ServerMessage`, same file):

| Message | Effect |
|---|---|
| `config_push` / `config_reload` | update daily limits, time windows, blocked sites, app groups and their limits, known apps — the agent then closes the child's apps that are over a limit or blocked (only those apps' own processes) |
| `remaining_update` | set remaining minutes and allow / warn / lock |
| `lock_now` | lock the given local user |
| `notify_user` | show a desktop notification |
| `pairing_accepted` | finish pairing, store the auth token |
| `unpair` | forget the pairing and restart |
| `fetch_logs` | return the last 50 lines of `journalctl -u screenguard-agent` |
| `update_agent` | run the published installer as root (see below) |

There is no message that runs an arbitrary command, reads a file or opens a shell. `update_agent` is the one privileged operation: it launches `install.sh --update` from the GitHub releases page as root via `systemd-run`, and writes a loud banner to the journal when it does. There is no config switch to turn it off — if that is not acceptable for a machine, self-host, or pin the agent by other means.

The agent always dials out; nothing ever connects to it. That is why cloud mode needs no port forwarding and no VPN, and it is the same outbound WebSocket in both modes (`wss://` with TLS for the cloud endpoint). Local state — pairing, cached rules, usage counters — stays in `/var/lib/screenguard/agent.db`, everything it does is visible in `journalctl -u screenguard-agent`, and `screenguard-agent --reset` cuts it loose from whichever server it is paired with.

### Offline

The agent keeps the last rules it received (for `cache_ttl_hours`, 48 by default) and keeps enforcing them when the server is unreachable; usage is sent when it reconnects.

## Locking

Screen time counts while the child is active at the computer: the session is unlocked and not idle. When the day's time runs out, or the time is outside every allowed window, the agent locks all the child's graphical sessions. Before that it warns on the desktop (15, 5 and 1 minute before by default), in the profile's notification language. **Time warnings** on the profile page changes the times (up to 10, from 1 to 120 minutes) and adds your own message to any of them, shown under the time left and not translated. Warnings 5 minutes or less before the end are critical notifications with a warning sound: they show over full-screen games and videos, stay until dismissed, and tell the child to save their game or work when that would otherwise be lost (your own message takes the place of that sentence). Each new notice replaces the previous one, so none waits unseen behind an older banner.

Each profile has two locking modes (**Lock behavior** on the profile page):

- **Default (keep tasks running off):** the session is locked, and after the grace period (5 minutes by default) the graphical session is terminated.
- **Keep tasks running on:** the session is locked and re-locked for as long as access stays blocked, without terminating it. Apps and unsaved work keep running; once time is added, the child continues where they left off.

In both modes **Lock** on the profile page zeroes the remaining time for today.

Time windows are entered in the installation's time zone (Settings → Timezone) and converted to each computer's time zone.

## Extra time, parent pass, requests

**Extra time** adds to today's allowance. If the child has allowed hours and they would cut the extra time off, today's end moves later (never past midnight); after the hours are over it opens the computer from now, and before they begin it lengthens them. The profile page shows the new end before you apply it and lets you keep the old one. The weekly hours are not changed, and taking time back shortens the added hours again. Extra time for an app group also adds to the day; extra day time leaves groups as they are.

A **parent pass** lifts the daily limit, the allowed hours, a parent's lock, app-group limits and new-app approval for a number of minutes, starting now. It counts down only while the computer is in use, so it waits while the computer is off, asleep or locked. A second pass adds to the running one, and nothing used during a pass counts against the day. Restricted sites and apps in **Blocked** stay blocked. Pressing **Lock** ends the pass.

A child can **ask for more time**, on the computer or for one app group, with **Ask for more time** in the window (15 to 60 minutes). The request appears on the dashboard and the profile page, where you add time (the same amount or another), give a pass, or say no. One request waits at a time, and the window shows it waiting, then your answer. It can't be sent while the computer is offline. (Over D-Bus: `RequestTime`, `RequestApp` and `Extra` on `org.screenguard.Agent1`.)

All of this ends at midnight on the child's computer. Older agents unlock for a pass but keep app limits and new-app approval until updated; the profile page says which computers that is.

## What the child sees

The tray icon is ScreenGuard's padlock: blue with a bar for the share of today's time left, amber at 15 minutes or less, red with the number of minutes in the last 9, red when locked, green on a day without a limit, grey when the agent can't be reached. Where the panel can show text (GNOME with AppIndicator, XFCE, Cinnamon, MATE) the countdown is next to it; the tooltip also lists app groups with a limit.

**Show my time** in the tray's menu (or a click on the icon, on GNOME a double click) opens a small window: the day's time left and used, when the allowed window ends, and a card per app group or app. In its settings the child chooses what it shows (automatically the total and every group with a limit today, or picked by hand, apps too), whether the countdown is shown next to the icon, whether the window opens at login, and light or dark. These are the child's own settings (`~/.config/screenguard/tray.toml`); they change only what the child sees, never a limit.

Apps closed today are listed in the window (**Apps closed today**): for a new app or one in Blocked the child can press **Ask to allow**, which puts it on your dashboard; for an app whose group is out of time, **Ask for time**. Nothing is sent when an app is only started and closed.

A click on any card (or Tab and Enter) shows its last 7 days as bars: the day's time, a dashed line for the limit as it is set now (the agent doesn't keep past limits or extra time, so a bar above the line may just mean extra time that day), the week's total and daily average, and for a group its most used apps. The numbers come from the agent's own records on this computer; the server isn't asked. When the child also used another computer today, today's bar gets an asterisk and the window says that only this computer is counted. Back or Esc returns, and the window always opens on today.

## App usage

Every 5 seconds the agent looks at the child's running processes and works out which app each belongs to — from the systemd unit the desktop starts apps in, the launch information GTK/GNOME-style desktops leave behind, or the process tree — and matches it to the app's menu entry. It is designed for any desktop with cgroup v2 (every current distribution) and has been tested on KDE Plasma and Hyprland; GNOME, Cinnamon, XFCE and others are covered by tests of their documented behaviour.

What counts:

- Time counts while an app is open **and** the child is active (session unlocked, not idle) — the same rule as screen time. Two apps open at the same time each count; there is no foreground-window tracking.
- Only things with a visible menu entry are apps. Desktop components (panels, portals, background services) never show up.
- Apps started automatically at login (tray apps, sync clients) are not counted.
- Programs started from a terminal count as the terminal.
- Steam games show by name (from Steam's own files), Minecraft Java as "Minecraft" (also via Prism Launcher / MultiMC), Windows programs under Wine by their `.exe` name.
- A newly installed app is recognised within about 30 seconds (the agent rereads the menu entries at most that often).

The agent keeps 35 days of app usage locally and sends day totals once a minute. Turn it off per machine with `app_tracking = false` in `agent.toml`; agents too old for app usage are flagged on the profile page.

## App limits

Each app is in at most one group. An app placed in a group by hand stays there; otherwise the first group whose rules match takes it (the ready-made groups use menu categories, Steam and Minecraft). Group time is counted once while any app of the group is open, across all the child's computers, and also counts toward the daily screen-time limit.

When a group's time runs out the child gets warnings, then "*Dota 2 will close in 10 seconds*", and the app is closed: it is asked to quit (SIGTERM to its main process, as at logout — browsers may offer to restore the session next time) and forced after 10 more seconds if it doesn't. Starting it again closes it right away. On a blocked day, and for apps in **Blocked**, the app is closed at once; for an app in Blocked the child is told "*Firefox is blocked — Your parents blocked this app.*" Only the app's own processes are closed — never other apps, the desktop, or other users' programs.

## Blocking new apps

With **Block new apps** on, an app the child starts for the first time is closed, and the child is told it is new and can be asked for in the ScreenGuard window. Starting it by mistake sends nothing: only **Ask to allow** in the window puts it on your dashboard ("*Emma asks to use Steam*"), and the server then keeps it in the **Blocked** group until you decide. The same button asks about an app you put into Blocked yourself; Allow takes it out, Keep blocked leaves it there. Agents before 0.10.36 ask on the first start instead. Apps started automatically at login are left alone. Apps already used when you switch it on stay as they are — if nothing has been used yet, every app would be blocked, so let a new profile run for a while first. Asking needs the computer to be online; a request sent just before a dropped connection is sent again when it reconnects.

System-wide installs already need an administrator password, so make sure a child's account is not an administrator: the profile page warns if it is (member of `wheel`/`sudo`, or a sudo rule) and shows how to fix it. What a child can still add without admin rights — Flatpak user installs, Steam games, downloaded programs — is caught at first start. A program started from a terminal counts as the terminal; put terminals in Blocked or a 0-minute group if that matters.

## Web pages

Restricted sites are blocked on the child's computers by a small DNS proxy run by the agent: the child's DNS lookups go to it (per-UID nftables rules), and it answers lookups for a restricted domain — and its subdomains — with NXDOMAIN. Other lookups are passed on to the system resolver and nothing is logged or reported. Known DNS-over-HTTPS providers are blocked so browsers can't go around the proxy. Needs nftables on the computer; the Agents page shows where it is available ("web filter"). Details: [web-filtering-technical.md](web-filtering-technical.md).
