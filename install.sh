#!/usr/bin/env bash
set -euo pipefail

# ── config ────────────────────────────────────────────────────────────────────
REPO="adambie/screenguard"
RELEASES_URL="https://github.com/${REPO}/releases/latest/download"
INSTALL_DIR="/usr/local/bin"
CONFIG_DIR="/etc/screenguard"
DATA_DIR="/var/lib/screenguard"
WEBUI_DIR="/opt/screenguard/webui"
SYSTEMD_DIR="/etc/systemd/system"

RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[1;33m'
BOLD='\033[1m'; RESET='\033[0m'

# ── helpers ───────────────────────────────────────────────────────────────────
info()    { echo -e "${GREEN}[✓]${RESET} $*"; }
warn()    { echo -e "${YELLOW}[!]${RESET} $*"; }
error()   { echo -e "${RED}[✗]${RESET} $*" >&2; exit 1; }
header()  { echo -e "\n${BOLD}$*${RESET}"; }

need_cmd() { command -v "$1" &>/dev/null || error "Required command not found: $1"; }
download() { curl -fsSL "$1" -o "$2" || error "Download failed: $1"; }
verify_checksum() {
    local file="$1" url="$2"
    local expected actual
    expected=$(curl -fsSL "$url") || error "Checksum download failed: $url"
    actual=$(sha256sum "$file" | awk '{print $1}')
    [[ "$expected" == "$actual" ]] || error "Checksum mismatch for $(basename "$file") — download may be corrupt, aborting"
    info "Checksum OK: $(basename "$file")"
}

# Always read from /dev/tty so interactive prompts work when piped through curl.
ask() {
    local prompt="$1" varname="$2" default="${3:-}"
    [[ -n $default ]] && prompt+=" [${default}]"
    prompt+=": "
    local val
    read -rp "$prompt" val </dev/tty
    printf -v "$varname" '%s' "${val:-$default}"
}

confirm() {
    local prompt="$1" default="${2:-y}"
    local yn
    [[ $default == y ]] && prompt+=" [Y/n] " || prompt+=" [y/N] "
    if [ -e /dev/tty ] && [ -r /dev/tty ]; then
        printf '%s' "$prompt" >/dev/tty
        read -r yn </dev/tty || yn="$default"
    else
        # Non-interactive (e.g. systemd-run has no /dev/tty): silently use default.
        yn="$default"
    fi
    yn="${yn:-$default}"
    [[ $yn =~ ^[Yy] ]]
}

# ── preflight ─────────────────────────────────────────────────────────────────
[[ $EUID -eq 0 ]] || error "Please run as root: sudo bash install.sh"
need_cmd curl
need_cmd systemctl

# The website and docs show the install command with a placeholder address;
# a copy-pasted placeholder makes the agent knock on the cloud forever unnoticed.
is_placeholder_email() {
    [[ ${1,,} =~ @(.+\.)?example\.(com|org|net)$ ]]
}

MODE="install"
DB_URL=""
CLOUD_ACCOUNT=""
for arg in "$@"; do
    case $arg in
        --update)    MODE="update"    ;;
        --uninstall) MODE="uninstall" ;;
        --db-url=*)  DB_URL="${arg#--db-url=}" ;;
        --cloud-account=*)
            CLOUD_ACCOUNT="${arg#--cloud-account=}"
            [[ $CLOUD_ACCOUNT == *@* ]] || error "--cloud-account expects the email you signed up to ScreenGuard Cloud with, got: ${CLOUD_ACCOUNT}"
            is_placeholder_email "$CLOUD_ACCOUNT" \
                && error "--cloud-account=${CLOUD_ACCOUNT} is the example from the instructions. Replace it with the email you signed up to ScreenGuard Cloud with."
            ;;
        --help|-h)
            echo "Usage: sudo bash install.sh [--update | --uninstall] [--db-url=<postgres://...>] [--cloud-account=<email>]"
            echo "  (no flag)                 Fresh install — interactive, SQLite by default"
            echo "  --update                  Download latest binaries, restart services"
            echo "  --uninstall               Stop services and remove all ScreenGuard files"
            echo "  --db-url=<URL>            Use Postgres instead of SQLite (server only)"
            echo "                            Example: --db-url=postgres://user:pass@host/dbname"
            echo "  --cloud-account=<email>   Agent reports to the hosted cloud service instead"
            echo "                            of a LAN server (experimental). Fresh agent-only installs."
            exit 0
            ;;
    esac
done

# --cloud-account only makes sense on a fresh install; --update / --uninstall
# never reach the config writer, so a switch there would silently do nothing.
if [[ -n $CLOUD_ACCOUNT && $MODE != install ]]; then
    error "--cloud-account only applies to a fresh install. To switch an existing agent, add 'cloud_account = \"${CLOUD_ACCOUNT}\"' to ${CONFIG_DIR}/agent.toml and restart screenguard-agent."
fi

# ── architecture ──────────────────────────────────────────────────────────────
ARCH=$(uname -m)
case $ARCH in
    x86_64)  BIN_ARCH="x86_64"  ;;
    aarch64) BIN_ARCH="aarch64" ;;
    armv7l)  error "armv7 is not yet supported. Only x86_64 and aarch64 are available." ;;
    *)       error "Unsupported architecture: $ARCH" ;;
esac

# ════════════════════════════════════════════════════════════════════════════
# UNINSTALL
# ════════════════════════════════════════════════════════════════════════════
if [[ $MODE == uninstall ]]; then
    header "ScreenGuard uninstaller"

    AGENT_INSTALLED=0; SERVER_INSTALLED=0; WEBUI_INSTALLED=0
    [[ -f "${INSTALL_DIR}/screenguard-agent"  ]] && AGENT_INSTALLED=1
    [[ -f "${INSTALL_DIR}/screenguard-server" ]] && SERVER_INSTALLED=1
    [[ -f "${WEBUI_DIR}/app.py"               ]] && WEBUI_INSTALLED=1

    if [[ $AGENT_INSTALLED -eq 0 && $SERVER_INSTALLED -eq 0 && $WEBUI_INSTALLED -eq 0 ]]; then
        warn "No ScreenGuard components found. Nothing to uninstall."
        exit 0
    fi

    header "This will remove:"
    [[ $SERVER_INSTALLED -eq 1 ]] && echo "  • screenguard-server binary and systemd unit"
    if [[ $AGENT_INSTALLED -eq 1 ]]; then
        echo "  • screenguard-agent binary and systemd unit"
        echo "  • screenguard-tray binary and XDG autostart entry"
    fi
    [[ $WEBUI_INSTALLED -eq 1 ]] && echo "  • screenguard-webui (${WEBUI_DIR}) and systemd unit"
    echo "  • Systemd units in ${SYSTEMD_DIR}/"
    echo
    echo "  Config and data directories will be removed only if you confirm separately."
    echo

    confirm "Proceed with uninstall?" n || { echo "Aborted."; exit 0; }

    header "Stopping and disabling services"
    for svc in screenguard-server screenguard-agent screenguard-webui; do
        if systemctl is-active --quiet "$svc" 2>/dev/null; then
            systemctl stop "$svc"
            info "Stopped $svc"
        fi
        if systemctl is-enabled --quiet "$svc" 2>/dev/null; then
            systemctl disable "$svc"
            info "Disabled $svc"
        fi
    done

    header "Removing files"
    for bin in screenguard-server screenguard-agent screenguard-tray; do
        if [[ -f "${INSTALL_DIR}/${bin}" ]]; then
            rm -f "${INSTALL_DIR}/${bin}"
            info "Removed ${INSTALL_DIR}/${bin}"
        fi
    done
    for unit in screenguard-server.service screenguard-agent.service screenguard-webui.service; do
        if [[ -f "${SYSTEMD_DIR}/${unit}" ]]; then
            rm -f "${SYSTEMD_DIR}/${unit}"
            info "Removed ${SYSTEMD_DIR}/${unit}"
        fi
    done
    if [[ $WEBUI_INSTALLED -eq 1 && -d "${WEBUI_DIR}" ]]; then
        rm -rf "${WEBUI_DIR}"
        info "Removed ${WEBUI_DIR}"
    fi
    if [[ -f "/etc/xdg/autostart/screenguard-tray.desktop" ]]; then
        rm -f "/etc/xdg/autostart/screenguard-tray.desktop"
        info "Removed /etc/xdg/autostart/screenguard-tray.desktop"
    fi
    if [[ -f "/etc/dbus-1/system.d/screenguard-dbus.conf" ]]; then
        rm -f "/etc/dbus-1/system.d/screenguard-dbus.conf"
        info "Removed D-Bus policy /etc/dbus-1/system.d/screenguard-dbus.conf"
        systemctl reload dbus 2>/dev/null || true
    fi
    systemctl daemon-reload

    # Restore nsswitch.conf if we patched it during install.
    if [[ -f "${CONFIG_DIR}/.nsswitch_hosts_orig" ]]; then
        orig_line=$(cat "${CONFIG_DIR}/.nsswitch_hosts_orig")
        sed -i "s|^hosts:.*|${orig_line}|" /etc/nsswitch.conf
        rm -f "${CONFIG_DIR}/.nsswitch_hosts_orig"
        info "Restored /etc/nsswitch.conf hosts line"
    fi

    echo
    if confirm "Also remove config directory ${CONFIG_DIR}/ (agent.toml, server.toml)?" n; then
        rm -rf "${CONFIG_DIR}"
        info "Removed ${CONFIG_DIR}"
    fi
    if [[ -d "${DATA_DIR}" ]]; then
        if confirm "Also remove data directory ${DATA_DIR}/ (database — this deletes all profiles, schedules, usage history)?" n; then
            rm -rf "${DATA_DIR}"
            info "Removed ${DATA_DIR}"
        fi
    fi

    header "Done — ScreenGuard has been removed."
    exit 0
fi

# ════════════════════════════════════════════════════════════════════════════
# UPDATE
# ════════════════════════════════════════════════════════════════════════════
if [[ $MODE == update ]]; then
    header "ScreenGuard updater"
    info "Architecture: ${ARCH}"

    AGENT_INSTALLED=0; SERVER_INSTALLED=0; WEBUI_INSTALLED=0
    [[ -f "${INSTALL_DIR}/screenguard-agent"  ]] && AGENT_INSTALLED=1
    [[ -f "${INSTALL_DIR}/screenguard-server" ]] && SERVER_INSTALLED=1
    [[ -f "${WEBUI_DIR}/app.py"               ]] && WEBUI_INSTALLED=1

    if [[ $AGENT_INSTALLED -eq 0 && $SERVER_INSTALLED -eq 0 ]]; then
        error "No ScreenGuard binaries found in ${INSTALL_DIR}. Run without --update to do a fresh install."
    fi

    header "Will update:"
    [[ $SERVER_INSTALLED -eq 1 ]] && echo "  • screenguard-server"
    if [[ $AGENT_INSTALLED -eq 1 ]]; then
        echo "  • screenguard-agent"
        echo "  • screenguard-tray"
    fi
    [[ $WEBUI_INSTALLED -eq 1 ]] && echo "  • screenguard-webui"
    echo "  • systemd service units"
    echo "  Configs in ${CONFIG_DIR}/ will NOT be touched."
    echo
    confirm "Proceed?" || { echo "Aborted."; exit 0; }

    TMP=$(mktemp -d)
    trap 'rm -rf "$TMP"' EXIT

    header "Downloading latest binaries"
    if [[ $SERVER_INSTALLED -eq 1 ]]; then
        info "Downloading screenguard-server..."
        download "${RELEASES_URL}/screenguard-server-${BIN_ARCH}" "${TMP}/screenguard-server"
        verify_checksum "${TMP}/screenguard-server" "${RELEASES_URL}/screenguard-server-${BIN_ARCH}.sha256"
        chmod +x "${TMP}/screenguard-server"
        download "${RELEASES_URL}/screenguard-server.service" "${TMP}/screenguard-server.service"
    fi
    if [[ $AGENT_INSTALLED -eq 1 ]]; then
        info "Downloading screenguard-agent..."
        download "${RELEASES_URL}/screenguard-agent-${BIN_ARCH}" "${TMP}/screenguard-agent"
        verify_checksum "${TMP}/screenguard-agent" "${RELEASES_URL}/screenguard-agent-${BIN_ARCH}.sha256"
        chmod +x "${TMP}/screenguard-agent"
        download "${RELEASES_URL}/screenguard-agent.service" "${TMP}/screenguard-agent.service"
        info "Downloading screenguard-tray..."
        download "${RELEASES_URL}/screenguard-tray-${BIN_ARCH}" "${TMP}/screenguard-tray"
        verify_checksum "${TMP}/screenguard-tray" "${RELEASES_URL}/screenguard-tray-${BIN_ARCH}.sha256"
        chmod +x "${TMP}/screenguard-tray"
        download "${RELEASES_URL}/screenguard-tray.desktop" "${TMP}/screenguard-tray.desktop"
        download "${RELEASES_URL}/screenguard-dbus.conf" "${TMP}/screenguard-dbus.conf"
    fi
    if [[ $WEBUI_INSTALLED -eq 1 ]]; then
        info "Downloading screenguard-webui..."
        download "${RELEASES_URL}/screenguard-webui.tar.gz" "${TMP}/screenguard-webui.tar.gz"
        download "${RELEASES_URL}/screenguard-webui.service" "${TMP}/screenguard-webui.service"
    fi

    header "Stopping services"
    if [[ $SERVER_INSTALLED -eq 1 ]]; then
        systemctl stop screenguard-server 2>/dev/null && info "Stopped screenguard-server" || true
    fi
    if [[ $AGENT_INSTALLED -eq 1 ]]; then
        systemctl stop screenguard-agent 2>/dev/null && info "Stopped screenguard-agent" || true
    fi
    if [[ $WEBUI_INSTALLED -eq 1 ]]; then
        systemctl stop screenguard-webui 2>/dev/null && info "Stopped screenguard-webui" || true
    fi

    header "Installing"
    if [[ $SERVER_INSTALLED -eq 1 ]]; then
        cp "${TMP}/screenguard-server" "${INSTALL_DIR}/screenguard-server"
        cp "${TMP}/screenguard-server.service" "${SYSTEMD_DIR}/screenguard-server.service"
        info "Updated screenguard-server"
    fi
    if [[ $AGENT_INSTALLED -eq 1 ]]; then
        cp "${TMP}/screenguard-agent" "${INSTALL_DIR}/screenguard-agent"
        cp "${TMP}/screenguard-agent.service" "${SYSTEMD_DIR}/screenguard-agent.service"
        info "Updated screenguard-agent"
        # screenguard-tray runs as a desktop autostart (not a systemd unit), so stop
        # any running instance before replacing the binary to avoid ETXTBSY.
        pkill -x screenguard-tray 2>/dev/null || true
        # Use `install` (which creates a new inode via rename) instead of cp so the
        # copy is atomic and safe even if a stale instance is still shutting down.
        install -m 755 "${TMP}/screenguard-tray" "${INSTALL_DIR}/screenguard-tray"
        cp "${TMP}/screenguard-tray.desktop" "/etc/xdg/autostart/screenguard-tray.desktop"
        mkdir -p /etc/dbus-1/system.d
        cp "${TMP}/screenguard-dbus.conf" "/etc/dbus-1/system.d/screenguard-dbus.conf"
        systemctl reload dbus 2>/dev/null || true
        info "Updated screenguard-tray"
        if grep -qE '^hosts:.*( resolve | resolve$)' /etc/nsswitch.conf; then
            mkdir -p "${CONFIG_DIR}"
            grep '^hosts:' /etc/nsswitch.conf > "${CONFIG_DIR}/.nsswitch_hosts_orig"
            sed -i -E 's/ resolve(\s+\[[^]]*\])?//' /etc/nsswitch.conf
            sed -i -E 's/  +/ /g' /etc/nsswitch.conf
            info "Removed nss-resolve from /etc/nsswitch.conf (required for web filtering)"
        fi
        if ! command -v nft &>/dev/null; then
            warn "nftables not found — web content filtering will be disabled (install nftables to enable it)"
        fi
    fi
    if [[ $WEBUI_INSTALLED -eq 1 ]]; then
        tar -xzf "${TMP}/screenguard-webui.tar.gz" -C "${WEBUI_DIR}"
        "${WEBUI_DIR}/venv/bin/pip" install --quiet -r "${WEBUI_DIR}/requirements.txt"
        cp "${TMP}/screenguard-webui.service" "${SYSTEMD_DIR}/screenguard-webui.service"
        info "Updated screenguard-webui"
    fi

    header "Restarting services"
    systemctl daemon-reload
    if [[ $SERVER_INSTALLED -eq 1 ]]; then
        systemctl restart screenguard-server
        info "screenguard-server restarted"
    fi
    if [[ $AGENT_INSTALLED -eq 1 ]]; then
        systemctl restart screenguard-agent
        info "screenguard-agent restarted"
    fi
    if [[ $WEBUI_INSTALLED -eq 1 ]]; then
        systemctl restart screenguard-webui
        info "screenguard-webui restarted"
    fi

    header "Done — ScreenGuard updated to latest release."
    exit 0
fi

# ════════════════════════════════════════════════════════════════════════════
# INSTALL (fresh)
# ════════════════════════════════════════════════════════════════════════════
header "ScreenGuard installer"
echo "  GitHub: https://github.com/${REPO}"
echo
info "Architecture: ${ARCH}"

# ── what to install ───────────────────────────────────────────────────────────
header "What would you like to install?"
echo "  1) Agent only   — managed machine (child's computer)"
echo "  2) Server only  — management server"
echo "  3) Both         — server + agent on this machine"
echo
while true; do
    ask "Enter choice [1-3]" choice
    case $choice in
        1) INSTALL_AGENT=1; INSTALL_SERVER=0; break ;;
        2) INSTALL_AGENT=0; INSTALL_SERVER=1; break ;;
        3) INSTALL_AGENT=1; INSTALL_SERVER=1; break ;;
        *) warn "Please enter 1, 2, or 3" ;;
    esac
done

# Cloud mode is an agent-only path — it makes no sense alongside a local server.
if [[ -n $CLOUD_ACCOUNT && ${INSTALL_SERVER:-0} -eq 1 ]]; then
    error "--cloud-account is for agent-only installs (choice 1), not a local server."
fi

# ── agent: server discovery ───────────────────────────────────────────────────
SERVER_URL=""
if [[ -n $CLOUD_ACCOUNT ]]; then
    # --cloud-account was passed on the command line: skip the discovery prompt.
    warn "Cloud mode is experimental and unsupported — see README 'Cloud mode'."
    info "Agent will report to cloud account: ${CLOUD_ACCOUNT}"
elif [[ ${INSTALL_AGENT:-0} -eq 1 && ${INSTALL_SERVER:-0} -eq 0 ]]; then
    header "How should the agent find the server?"
    echo "  1) mDNS auto-discovery  — server broadcasts itself on the local network"
    echo "  2) Fixed URL            — you know the server's address"
    echo "  3) Cloud account        — hosted service at api.screenguard.cc (experimental)"
    echo
    while true; do
        ask "Enter choice [1-3]" disc
        case $disc in
            1) SERVER_URL=""; break ;;
            2)
                ask "Server URL (e.g. http://192.168.1.100:8080)" SERVER_URL
                [[ -n $SERVER_URL ]] && break || warn "URL cannot be empty"
                ;;
            3)
                warn "Cloud mode is experimental and unsupported — see README 'Cloud mode'."
                ask "Cloud account email" CLOUD_ACCOUNT
                if [[ -z $CLOUD_ACCOUNT ]]; then
                    warn "Account cannot be empty"
                elif [[ $CLOUD_ACCOUNT != *@* ]]; then
                    warn "That doesn't look like an email address"
                    CLOUD_ACCOUNT=""
                elif is_placeholder_email "$CLOUD_ACCOUNT"; then
                    warn "That's the example address. Enter the email you signed up with."
                    CLOUD_ACCOUNT=""
                else
                    SERVER_URL=""; break
                fi
                ;;
            *) warn "Please enter 1, 2, or 3" ;;
        esac
    done
elif [[ ${INSTALL_AGENT:-0} -eq 1 && ${INSTALL_SERVER:-0} -eq 1 ]]; then
    SERVER_URL="http://127.0.0.1:8080"
fi

# ── server: port ──────────────────────────────────────────────────────────────
SERVER_PORT=8080
if [[ ${INSTALL_SERVER:-0} -eq 1 ]]; then
    header "Server configuration"
    ask "Listen port" SERVER_PORT "8080"
fi

# ── web UI ────────────────────────────────────────────────────────────────────
INSTALL_WEBUI=0
WEBUI_PORT=5000
if [[ ${INSTALL_SERVER:-0} -eq 1 ]]; then
    echo
    if confirm "Install web UI? (requires Python 3)" y; then
        need_cmd python3
        INSTALL_WEBUI=1
        ask "Web UI listen port" WEBUI_PORT "5000"
    fi
fi

# ── confirm ───────────────────────────────────────────────────────────────────
header "Summary"
if [[ ${INSTALL_SERVER:-0} -eq 1 ]]; then
    echo "  • Install server  (port ${SERVER_PORT})"
    if [[ -n $DB_URL ]]; then
        echo "  • Database        Postgres  (${DB_URL})"
    else
        echo "  • Database        SQLite    (${DATA_DIR}/server.db)"
    fi
fi
[[ $INSTALL_WEBUI -eq 1 ]] && echo "  • Install web UI  (port ${WEBUI_PORT})"
if [[ ${INSTALL_AGENT:-0} -eq 1 ]]; then
    if [[ -n $CLOUD_ACCOUNT ]]; then
        echo "  • Install agent   (cloud account: ${CLOUD_ACCOUNT} — experimental)"
    elif [[ -n $SERVER_URL ]]; then
        echo "  • Install agent   (server: ${SERVER_URL})"
    else
        echo "  • Install agent   (mDNS auto-discovery)"
    fi
fi
echo "  • Binaries    → ${INSTALL_DIR}/"
echo "  • Config      → ${CONFIG_DIR}/"
[[ ${INSTALL_SERVER:-0} -eq 1 ]] && echo "  • Database    → ${DATA_DIR}/"
echo
confirm "Proceed?" || { echo "Aborted."; exit 0; }

# ── download ──────────────────────────────────────────────────────────────────
header "Downloading binaries"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

if [[ ${INSTALL_SERVER:-0} -eq 1 ]]; then
    info "Downloading screenguard-server..."
    download "${RELEASES_URL}/screenguard-server-${BIN_ARCH}" "${TMP}/screenguard-server"
    verify_checksum "${TMP}/screenguard-server" "${RELEASES_URL}/screenguard-server-${BIN_ARCH}.sha256"
    chmod +x "${TMP}/screenguard-server"
fi

if [[ ${INSTALL_AGENT:-0} -eq 1 ]]; then
    info "Downloading screenguard-agent..."
    download "${RELEASES_URL}/screenguard-agent-${BIN_ARCH}" "${TMP}/screenguard-agent"
    verify_checksum "${TMP}/screenguard-agent" "${RELEASES_URL}/screenguard-agent-${BIN_ARCH}.sha256"
    chmod +x "${TMP}/screenguard-agent"
    info "Downloading screenguard-tray..."
    download "${RELEASES_URL}/screenguard-tray-${BIN_ARCH}" "${TMP}/screenguard-tray"
    verify_checksum "${TMP}/screenguard-tray" "${RELEASES_URL}/screenguard-tray-${BIN_ARCH}.sha256"
    chmod +x "${TMP}/screenguard-tray"
    download "${RELEASES_URL}/screenguard-tray.desktop" "${TMP}/screenguard-tray.desktop"
    download "${RELEASES_URL}/screenguard-dbus.conf" "${TMP}/screenguard-dbus.conf"
fi

if [[ $INSTALL_WEBUI -eq 1 ]]; then
    info "Downloading screenguard-webui..."
    download "${RELEASES_URL}/screenguard-webui.tar.gz" "${TMP}/screenguard-webui.tar.gz"
    download "${RELEASES_URL}/screenguard-webui.service" "${TMP}/screenguard-webui.service"
fi

download "${RELEASES_URL}/screenguard-server.service" "${TMP}/screenguard-server.service"
download "${RELEASES_URL}/screenguard-agent.service"  "${TMP}/screenguard-agent.service"

# ── install ───────────────────────────────────────────────────────────────────
header "Installing"

mkdir -p "${CONFIG_DIR}"

if [[ ${INSTALL_SERVER:-0} -eq 1 ]]; then
    cp "${TMP}/screenguard-server" "${INSTALL_DIR}/screenguard-server"
    info "Installed ${INSTALL_DIR}/screenguard-server"

    # root only: the databases hold the agent token and admin password hash (#44)
    [[ -z $DB_URL ]] && mkdir -p "${DATA_DIR}" && chmod 700 "${DATA_DIR}"

    if [[ ! -f "${CONFIG_DIR}/server.toml" ]]; then
        if [[ -n $DB_URL ]]; then
            cat > "${CONFIG_DIR}/server.toml" <<EOF
listen_addr  = "0.0.0.0"
listen_port  = ${SERVER_PORT}
database_url = "${DB_URL}"
enable_mdns  = true
EOF
        else
            cat > "${CONFIG_DIR}/server.toml" <<EOF
listen_addr = "0.0.0.0"
listen_port = ${SERVER_PORT}
db_path     = "${DATA_DIR}/server.db"
enable_mdns = true
EOF
        fi
        chmod 600 "${CONFIG_DIR}/server.toml"  # may hold a database password
        info "Created ${CONFIG_DIR}/server.toml"
    else
        warn "Config already exists, skipping: ${CONFIG_DIR}/server.toml"
    fi

    cp "${TMP}/screenguard-server.service" "${SYSTEMD_DIR}/screenguard-server.service"
    info "Installed systemd unit: screenguard-server.service"

    if [[ $INSTALL_WEBUI -eq 1 ]]; then
        mkdir -p "${WEBUI_DIR}"
        tar -xzf "${TMP}/screenguard-webui.tar.gz" -C "${WEBUI_DIR}"
        info "Extracted web UI to ${WEBUI_DIR}"
        python3 -m venv "${WEBUI_DIR}/venv"
        "${WEBUI_DIR}/venv/bin/pip" install --quiet -r "${WEBUI_DIR}/requirements.txt"
        info "Installed Python dependencies"
        if [[ ! -f "${CONFIG_DIR}/webui.env" ]]; then
            WEBUI_SECRET=$(python3 -c "import secrets; print(secrets.token_hex(32))")
            cat > "${CONFIG_DIR}/webui.env" <<EOF
SERVER_URL=http://127.0.0.1:${SERVER_PORT}
SECRET_KEY=${WEBUI_SECRET}
UI_PORT=${WEBUI_PORT}
EOF
            chmod 600 "${CONFIG_DIR}/webui.env"
            info "Created ${CONFIG_DIR}/webui.env"
        else
            warn "Config already exists, skipping: ${CONFIG_DIR}/webui.env"
        fi
        cp "${TMP}/screenguard-webui.service" "${SYSTEMD_DIR}/screenguard-webui.service"
        info "Installed systemd unit: screenguard-webui.service"
    fi
fi

if [[ ${INSTALL_AGENT:-0} -eq 1 ]]; then
    cp "${TMP}/screenguard-agent" "${INSTALL_DIR}/screenguard-agent"
    info "Installed ${INSTALL_DIR}/screenguard-agent"
    cp "${TMP}/screenguard-tray" "${INSTALL_DIR}/screenguard-tray"
    info "Installed ${INSTALL_DIR}/screenguard-tray"
    mkdir -p /etc/xdg/autostart
    cp "${TMP}/screenguard-tray.desktop" "/etc/xdg/autostart/screenguard-tray.desktop"
    info "Installed /etc/xdg/autostart/screenguard-tray.desktop"
    mkdir -p /etc/dbus-1/system.d
    cp "${TMP}/screenguard-dbus.conf" "/etc/dbus-1/system.d/screenguard-dbus.conf"
    systemctl reload dbus 2>/dev/null || true
    info "Installed D-Bus policy /etc/dbus-1/system.d/screenguard-dbus.conf"

    # Remove the nss-resolve module from /etc/nsswitch.conf so that
    # getaddrinfo() sends UDP DNS packets (interceptable by nftables per-UID
    # DNAT) instead of going via D-Bus to systemd-resolved, which bypasses
    # the web filter entirely.
    if grep -qE '^hosts:.*( resolve | resolve$)' /etc/nsswitch.conf; then
        # Save the original hosts line so uninstall can restore it exactly.
        mkdir -p "${CONFIG_DIR}"
        grep '^hosts:' /etc/nsswitch.conf > "${CONFIG_DIR}/.nsswitch_hosts_orig"
        # Strip 'resolve' and any immediately following bracketed flags like [!UNAVAIL=return]
        sed -i -E 's/ resolve(\s+\[[^]]*\])?//' /etc/nsswitch.conf
        # Collapse any double-spaces left behind
        sed -i -E 's/  +/ /g' /etc/nsswitch.conf
        info "Removed nss-resolve from /etc/nsswitch.conf (required for web filtering)"
    fi

    mkdir -p "${DATA_DIR}"
    chmod 700 "${DATA_DIR}"  # root only: the agent database holds its auth token (#44)

    if [[ ! -f "${CONFIG_DIR}/agent.toml" ]]; then
        # Derive web UI URL: same host as server, web UI port.
        if [[ -n $CLOUD_ACCOUNT ]]; then
            cat > "${CONFIG_DIR}/agent.toml" <<EOF
# Cloud mode (experimental) — this agent reports to the hosted service instead
# of a LAN server. mDNS discovery and server_url are ignored while this is set.
cloud_account = "${CLOUD_ACCOUNT}"
# cloud_url = "wss://api.screenguard.cc/ws"   # override the endpoint if needed
EOF
        elif [[ -n $SERVER_URL ]]; then
            _server_host=$(echo "$SERVER_URL" | sed 's|^[a-z]*://||;s|:.*||;s|/.*||')
            _webui_port=${WEBUI_PORT:-5000}
            cat > "${CONFIG_DIR}/agent.toml" <<EOF
server_url = "${SERVER_URL}"
webui_url = "http://${_server_host}:${_webui_port}"
EOF
        else
            cat > "${CONFIG_DIR}/agent.toml" <<EOF
# server_url = "http://192.168.1.100:8080"
# Leave commented out to use mDNS auto-discovery.
# webui_url = "http://192.168.1.100:5000"
#
# Cloud mode (experimental): report to the hosted service instead of a LAN server.
# cloud_account = "you@example.com"
EOF
        fi
        info "Created ${CONFIG_DIR}/agent.toml"
    elif [[ -n $CLOUD_ACCOUNT ]]; then
        warn "Config already exists: ${CONFIG_DIR}/agent.toml"
        warn "Add this line to it manually to enable cloud mode, then restart the agent:"
        warn "  cloud_account = \"${CLOUD_ACCOUNT}\""
    else
        warn "Config already exists, skipping: ${CONFIG_DIR}/agent.toml"
    fi

    cp "${TMP}/screenguard-agent.service" "${SYSTEMD_DIR}/screenguard-agent.service"
    info "Installed systemd unit: screenguard-agent.service"

    # Web content filtering requires nftables.
    if ! command -v nft &>/dev/null; then
        echo
        warn "nftables not found — web content filtering will be disabled."
        warn "To enable it, install nftables and restart the agent:"
        if command -v apt-get &>/dev/null; then
            warn "  sudo apt-get install nftables"
        elif command -v dnf &>/dev/null; then
            warn "  sudo dnf install nftables"
        elif command -v pacman &>/dev/null; then
            warn "  sudo pacman -S nftables"
        else
            warn "  (install the 'nftables' package for your distribution)"
        fi
        warn "  sudo systemctl restart screenguard-agent"
        echo
    else
        info "nftables found — web content filtering available"
    fi
fi

# ── enable & start ────────────────────────────────────────────────────────────
header "Starting services"
systemctl daemon-reload

if [[ ${INSTALL_SERVER:-0} -eq 1 ]]; then
    systemctl enable --now screenguard-server
    info "screenguard-server enabled and started"
fi

if [[ $INSTALL_WEBUI -eq 1 ]]; then
    systemctl enable --now screenguard-webui
    info "screenguard-webui enabled and started"
fi

PAIRING_CODE=""
if [[ ${INSTALL_AGENT:-0} -eq 1 ]]; then
    systemctl enable --now screenguard-agent
    info "screenguard-agent enabled and started"
    # Wait for the agent to find the server and open a pairing request — local
    # and cloud alike: both servers require the code to accept the machine.
    # Exit status 3 = already paired (e.g. reinstall over an existing pairing).
    info "Waiting for the agent to contact the server..."
    for _ in $(seq 30); do
        if PAIRING_CODE=$("${INSTALL_DIR}/screenguard-agent" --show-pairing-code 2>/dev/null); then
            break
        elif [[ $? -eq 3 ]]; then
            PAIRING_CODE="(already paired)"
            break
        fi
        PAIRING_CODE=""
        sleep 1
    done
fi

# ── done ──────────────────────────────────────────────────────────────────────
header "Done!"

if [[ ${INSTALL_SERVER:-0} -eq 1 ]]; then
    echo -e "  Server running on port ${SERVER_PORT}"
    if [[ -n $DB_URL ]]; then
        echo -e "  Database: Postgres (${DB_URL})"
    else
        echo -e "  Database: SQLite   (${DATA_DIR}/server.db)"
    fi
    if [[ $INSTALL_WEBUI -eq 1 ]]; then
        LOCAL_IP=$(hostname -I 2>/dev/null | awk '{print $1}')
        echo -e "  Web UI:  http://${LOCAL_IP:-localhost}:${WEBUI_PORT}"
        echo -e "  Web UI logs:  journalctl -u screenguard-webui -f"
    fi
    echo -e "  Logs:    journalctl -u screenguard-server -f"
    echo -e "  Config:  ${CONFIG_DIR}/server.toml"
    echo
    if command -v ufw &>/dev/null && ufw status 2>/dev/null | grep -q "Status: active"; then
        warn "ufw firewall is active. Agents on other machines will not reach the server until you run:"
        warn "  sudo ufw allow ${SERVER_PORT}/tcp"
        [[ $INSTALL_WEBUI -eq 1 ]] && warn "  sudo ufw allow ${WEBUI_PORT}/tcp"
    fi
fi

if [[ ${INSTALL_AGENT:-0} -eq 1 ]]; then
    echo -e "  Logs:    journalctl -u screenguard-agent -f"
    echo -e "  Config:  ${CONFIG_DIR}/agent.toml"
    echo -e "  Reset:   screenguard-agent --reset"
    if [[ -n $CLOUD_ACCOUNT ]]; then
        echo
        echo -e "  Cloud mode (experimental): account ${CLOUD_ACCOUNT}"
    fi
    if [[ $PAIRING_CODE == "(already paired)" ]]; then
        echo -e "  Pairing: this machine is already paired with the server."
    elif [[ -n $PAIRING_CODE ]]; then
        echo
        echo -e "  ${BOLD}Pairing code: ${PAIRING_CODE}${RESET}"
        echo -e "  In the web UI open Agents, click Accept on this machine and enter the code."
        echo -e "  The code is valid for 5 minutes; a new one is issued after that. Show the current one with:"
        echo -e "    sudo screenguard-agent --show-pairing-code"
    else
        echo -e "  Pairing: the agent hasn't reached the server yet. Once it does, show its code with:"
        echo -e "    sudo screenguard-agent --show-pairing-code"
        echo -e "  then enter it in the web UI (Agents → Accept)."
        if [[ -n $CLOUD_ACCOUNT ]]; then
            echo -e "  If no code ever appears, check that ${CLOUD_ACCOUNT} is your family's confirmed sign-up email."
        fi
    fi
fi

echo
echo -e "  To update later:    sudo bash install.sh --update"
echo -e "  To uninstall later: sudo bash install.sh --uninstall"
echo
