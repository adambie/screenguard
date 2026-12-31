# Installing and running ScreenGuard

The [README](../README.md#getting-started) covers the basic setup: one server, one or more children's computers on the same network. This page has the other options and the configuration reference.

- [Installer options](#installer-options) — update, uninstall
- [SteamOS (Steam Deck)](#steamos-steam-deck) — experimental
- [Updating the server](#updating-the-server) — the notice in the web UI
- [Running the server in Docker](#running-the-server-in-docker) — SQLite or Postgres
- [Firewall](#firewall)
- [Configuration](#configuration) — `server.toml`, `agent.toml`, environment variables
- [Web UI without the installer](#web-ui-without-the-installer)
- [Logs](#logs) and [re-pairing an agent](#re-pairing-an-agent)

For the hosted service instead of your own server, see [Cloud mode](cloud.md).

## Installer options

On Debian-based systems, the `screenguard-installer` release package installs
the `screenguard-install` command. The package does not start an interactive
installer during `apt install`; run the command with `sudo` to install, update,
reset or uninstall ScreenGuard. Options are passed through to the same latest
release installer described below:

```bash
sudo screenguard-install
sudo screenguard-install --update
```

The package is only a wrapper; installing it does not install or update
ScreenGuard itself.

```bash
curl -fsSL https://github.com/adambie/screenguard/releases/latest/download/install.sh | sudo bash
```

The installer asks whether to install the **agent**, the **server** (optionally with the **web UI**, port 5000), or **both**, then configures and starts the systemd services. For an agent it asks how to reach the server: mDNS auto-discovery, a fixed URL, or a cloud account. A fixed URL is stored with the agent's pairing, not in `agent.toml`.

Running the installer again on a machine that already has ScreenGuard changes nothing: it lists what is installed and points to `--update`, `--reset` and `--uninstall`.

**Update** — downloads the latest binaries, replaces them and restarts the services; configs are not touched:

```bash
curl -fsSL https://github.com/adambie/screenguard/releases/latest/download/install.sh | sudo bash -s -- --update
```

If the updated agent doesn't stay up after the restart (it crashes on start), the update puts the previous agent back and says so; the previous binary is kept as `/usr/local/bin/screenguard-agent.prev`. The server is not rolled back: its database may already be upgraded. Before upgrading its database, the server copies an SQLite database to `server.db.before-v<version>-<time>` next to it; back up a Postgres database yourself (`pg_dump`). To go back to an older server, stop it, put that copy back as `server.db` and install the older binary.

Agents can also be updated from the web UI (Agents → Update); see [what the agent does](how-it-works.md#what-a-server-can-ask-the-agent-to-do). With **Update agents automatically** (asked at first setup, changeable in Settings), every agent older than the latest release is updated as soon as it is online; the update restarts it, and the tray of a logged-in child comes back on its own. On a computer that runs both the server and an agent, updating the agent updates the server too.

**Reset** — the agent forgets its pairing and pairs again, for example with a server that got a new address. It asks for the server (showing the current address), and the server has to accept the machine again with a new pairing code. Rules and usage the agent already has stay:

```bash
curl -fsSL https://github.com/adambie/screenguard/releases/latest/download/install.sh | sudo bash -s -- --reset
```

**Uninstall** — on an agent-only machine everything goes, including `/etc/screenguard` and `/var/lib/screenguard`. Where the server or web UI is installed, you are asked separately whether to remove the config directory and the database:

```bash
curl -fsSL https://github.com/adambie/screenguard/releases/latest/download/install.sh | sudo bash -s -- --uninstall
```

## SteamOS (Steam Deck)

**Experimental.** Tested on SteamOS 3.8 in a virtual machine in Desktop Mode only, not on a Steam Deck. **Game Mode is untested**: don't expect the tray, the warnings or the screen lock to work there, and check yourself that time runs out as you expect.

1. Switch to Desktop Mode, open Konsole and set a password for `sudo` with `passwd`, if there is none yet. Don't give it to the child: with it they can remove ScreenGuard.
2. Run the installer as above and choose **Agent only**. The server can't be installed this way on SteamOS; run it on another computer or in [Docker](#running-the-server-in-docker).

SteamOS keeps `/usr/local` read-only, so the programs go to `/opt/screenguard/bin` (the same on any system where `/usr/local/bin` is read-only). That folder is not on the `PATH`: show the pairing code with `sudo /opt/screenguard/bin/screenguard-agent --show-pairing-code`. The installer also adds `/etc/atomic-update.conf.d/screenguard.conf`, so SteamOS updates keep ScreenGuard's settings.

## Blocked at the login screen

On a computer with the agent, the installer adds one line to the login screen and screen lock (`/etc/pam.d/`: GNOME's `gdm-password`, `sddm`, `plasmalogin` and KDE's `kde`, those that exist; where a system keeps them only in `/usr/lib/pam.d/`, the installer creates a file in `/etc/pam.d/` that adds the line and includes the original). A child with no time left, outside the allowed hours or locked by a parent can then neither log in nor unlock: the password is accepted and then refused. Unlocking with a fingerprint is not covered. GNOME and KDE's lock screen show the reason; the SDDM and Plasma login screens only say the login failed.

- It can only refuse when the agent says so. A stopped, broken or removed agent lets everyone in.
- Autologin is left alone: the child gets in and is locked as before, and can't unlock.
- Other login screens (LightDM, greetd, ...) work as before: locked after logging in.
- A SteamOS system update drops the lines. The next ScreenGuard update (or `install.sh --update`) puts them back.
- `--uninstall` removes the lines.

A child's account **without a password** can't be held by a screen lock. ScreenGuard signs it out instead (after the grace period, and after 30 seconds if the child logs straight back in), and the web UI asks you to set a password.

## Updating the server

The server looks for new releases on GitHub once an hour. When there is a newer one, the web UI says so at the top of every page, and the server's version is shown under Settings.

- **Installed with `install.sh`:** run the installer with `--update` (above) on the server's computer.
- **Docker:** `docker compose pull && docker compose up -d` (see [Updating](#updating)).

Until the server is updated, automatic agent updates on other computers wait, so that agents don't get ahead of their server. They carry on by themselves afterwards. The agent on the server's own computer (`install.sh` installs) is not held back, because updating it updates the server. **Update agent** still works, and warns first. A fresh install or a manual `--update` on a child's computer always gets the latest release.

## Running the server in Docker

Two compose files are included. The **agent always runs natively** on the child's computer — it works with the desktop session over D-Bus and cannot run in a container.

### SQLite (default) — `docker-compose.yml`

Uses host networking so mDNS auto-discovery works — agents on the LAN find the server without any configuration. The database lives in a named volume (`screenguard-data`) and survives restarts and image updates.

```bash
# 1. Get the compose file (images are pulled from ghcr.io — no clone or local build needed)
curl -fsSLO https://raw.githubusercontent.com/adambie/screenguard/main/docker-compose.yml

# 2. Edit docker-compose.yml and replace "change-me-in-production" with strong secrets

# 3. Start
docker compose up -d

# 4. Open the web UI: http://<server-ip>:5000
```

Images are published to GHCR for `linux/amd64` and `linux/arm64` on every release. To pin a release instead of tracking `latest`, change the image tags:

```yaml
image: ghcr.io/adambie/screenguard-server:v0.10.17
image: ghcr.io/adambie/screenguard-webui:v0.10.17
```

To build from source instead, use the commented `build:` lines in the compose file.

**Changing the server port:** with host networking a `ports:` mapping has no effect, so set `SCREENGUARD_SERVER_PORT` on the server (e.g. `"8089"`) and point the web UI's `SERVER_URL` at the same port (`http://127.0.0.1:8089`). Agents using mDNS pick up the new port automatically; agents given a fixed URL need [pairing again](#re-pairing-an-agent) with the new one.

### Postgres — `docker-compose.postgres.yml`

Runs a Postgres container next to the server. It uses bridge networking, so **mDNS auto-discovery does not work** — when installing each agent, choose **Fixed URL** and enter `http://<server-host-ip>:8080`.

```bash
# Download docker-compose.postgres.yml, edit it and replace "change-me-in-production" with strong secrets
docker compose -f docker-compose.postgres.yml up -d
```

`DATABASE_URL` decides the database: a `postgres://` URL uses Postgres; a `sqlite:` path (or nothing) uses SQLite.

### Bridge networking (SQLite)

If host networking is not an option (rootless Podman, a non-Linux Docker host, strict isolation), `docker-compose.yml` has a commented-out bridge configuration. The same mDNS caveat applies: set the server address on every child's computer.

### Updating

```bash
docker compose pull
docker compose up -d
```

## Firewall

If the server and the agents run on **different machines**, the agents need to reach the server's port (default **8080**, TCP), and you need the web UI's port (default **5000**).

```bash
sudo ufw allow 8080/tcp                                   # ufw (Ubuntu/Debian)
sudo firewall-cmd --permanent --add-port=8080/tcp && sudo firewall-cmd --reload   # firewalld (Fedora/RHEL)
```

**mDNS auto-discovery** uses UDP multicast on port 5353 and works out of the box on most home networks. If agents don't find the server, use a fixed URL (the installer offers it) or allow mDNS/multicast between the machines.

## Configuration

### Server — `/etc/screenguard/server.toml`

```toml
listen_addr      = "0.0.0.0"
listen_port      = 8080
db_path          = "/var/lib/screenguard/server.db"  # SQLite path (ignored when database_url is set)
# database_url   = "postgres://user:pass@host:5432/screenguard"  # use Postgres instead of SQLite
enable_mdns      = true
jwt_expiry_hours = 24
```

### Agent — `/etc/screenguard/agent.toml`

The server address is not set here: the installer stores it with the agent's pairing, and `--reset` changes it ([re-pairing](#re-pairing-an-agent)). A `server_url` line from an older install is used only by an agent that is not paired yet.

```toml
heartbeat_interval  = 10    # seconds
user_scan_interval  = 300   # seconds
cache_ttl_hours     = 48
min_uid             = 1000  # ignore system accounts below this UID
app_tracking        = true  # per-app usage reports; false = don't scan, store or send them
```

### Environment variables

| Variable | Description |
|---|---|
| `SCREENGUARD_SERVER_CONFIG` | Path to the server config file |
| `SCREENGUARD_AGENT_CONFIG` | Path to the agent config file |
| `SCREENGUARD_SERVER_DB` | SQLite database path (default: `/var/lib/screenguard/server.db`) |
| `DATABASE_URL` | Full database URL — overrides `db_path`. `postgres://…` for Postgres or `sqlite:/path` for SQLite |
| `SCREENGUARD_SERVER_JWT_SECRET` | JWT signing secret |
| `SCREENGUARD_SERVER_PORT` | Listen port — overrides `listen_port` (default: `8080`) |

## Web UI without the installer

The web UI is a small Flask app in `webui/`. The installer and the Docker images run it as a service; to run it by hand:

```bash
cd webui
SERVER_URL=http://localhost:8080 uv run --with flask --with requests python app.py
```

## Logs

```bash
journalctl -u screenguard-server -f
journalctl -u screenguard-webui -f
journalctl -u screenguard-agent -f
```

## Re-pairing an agent

To pair an agent again, for example after moving to a different server or when the server got a new address, run the installer with `--reset`:

```bash
curl -fsSL https://github.com/adambie/screenguard/releases/latest/download/install.sh | sudo bash -s -- --reset
```

It shows the server the agent is paired with, asks for the new one (mDNS or a fixed URL), and prints the pairing code to accept in the web UI. Editing `agent.toml` does not move a paired agent: for safety it only talks to the server it was accepted by. The installer's `--reset` runs `screenguard-agent --reset --server-url=<url>` underneath; `sudo screenguard-agent --show-server` shows the current address.

To show the current pairing code again: `sudo screenguard-agent --show-pairing-code` (agents older than 0.10.17: `sudo journalctl -u screenguard-agent | grep 'PAIRING CODE' | tail -1`).
