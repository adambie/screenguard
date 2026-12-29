#!/usr/bin/env bash
set -euo pipefail

# ── config ────────────────────────────────────────────────────────────────────
REPO="adambie/screenguard"
RELEASES_URL="https://github.com/${REPO}/releases/latest/download"
DEFAULT_INSTALL_DIR="/usr/local/bin"
# For SteamOS and other systems where /usr/local is part of a read-only image (#76).
# Which of the two is used: choose_install_dir.
ALT_INSTALL_DIR="/opt/screenguard/bin"
INSTALL_DIR="$DEFAULT_INSTALL_DIR"
# SteamOS throws away /etc on a system update, except for the files listed here.
KEEP_LIST_DIR="/etc/atomic-update.conf.d"
CONFIG_DIR="/etc/screenguard"
DATA_DIR="/var/lib/screenguard"
WEBUI_DIR="/opt/screenguard/webui"
SYSTEMD_DIR="/etc/systemd/system"
# Login screens and screen locks that ask the agent first (#40). Only ones tested
# to work, and never an autologin file: a refused autologin leaves some systems
# on the boot screen with no way to log in.
PAM_DIR="/etc/pam.d"
# some systems keep their PAM files here instead (Plasma Login Manager on Arch)
PAM_VENDOR_DIR="/usr/lib/pam.d"
LOGIN_CHECK_SERVICES="gdm-password sddm plasmalogin kde"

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
# The child's dashboard window (#48), opened from the tray. Optional: a release
# without it (or a failed download) still installs everything else, the tray
# then just has no window to open. Sets HAVE_DASHBOARD=1 on success.
download_dashboard() {
    HAVE_DASHBOARD=0
    local expected actual
    info "Downloading screenguard-dashboard..."
    if curl -fsSL "${RELEASES_URL}/screenguard-dashboard-${BIN_ARCH}" -o "${TMP}/screenguard-dashboard" \
        && expected=$(curl -fsSL "${RELEASES_URL}/screenguard-dashboard-${BIN_ARCH}.sha256") \
        && actual=$(sha256sum "${TMP}/screenguard-dashboard" | awk '{print $1}') \
        && [[ "$expected" == "$actual" ]]; then
        chmod +x "${TMP}/screenguard-dashboard"
        info "Checksum OK: screenguard-dashboard"
        HAVE_DASHBOARD=1
    else
        rm -f "${TMP}/screenguard-dashboard"
        echo "  ! screenguard-dashboard not available for ${BIN_ARCH}, skipping (the tray works without it)"
    fi
}
install_dashboard() {
    [[ ${HAVE_DASHBOARD:-0} -eq 1 ]] || return 0
    # a running window holds the binary: close it, `install` replaces by rename
    pkill -f "^${INSTALL_DIR}/screenguard-dashboard( |\$)" 2>/dev/null || true
    install -m 755 "${TMP}/screenguard-dashboard" "${INSTALL_DIR}/screenguard-dashboard"
    info "Installed ${INSTALL_DIR}/screenguard-dashboard"
}

# ── install location ─────────────────────────────────────────────────────────
is_steamos() { grep -qE '^ID="?steamos"?$' "${1:-/etc/os-release}" 2>/dev/null; }
dir_writable() {
    local probe
    mkdir -p "$1" 2>/dev/null && probe=$(mktemp "$1/.sg-write-test.XXXXXX" 2>/dev/null) && rm -f "$probe"
}
has_screenguard() { [[ -f "$1/screenguard-agent" || -f "$1/screenguard-server" ]]; }
# An installation stays where it is: --update, also the one the web UI starts,
# has to find it. Only a fresh install picks the other directory.
choose_install_dir() {
    if has_screenguard "$DEFAULT_INSTALL_DIR"; then
        echo "$DEFAULT_INSTALL_DIR"
    elif has_screenguard "$ALT_INSTALL_DIR" || is_steamos || ! dir_writable "$DEFAULT_INSTALL_DIR"; then
        echo "$ALT_INSTALL_DIR"
    else
        echo "$DEFAULT_INSTALL_DIR"
    fi
}
# The released agent unit and tray autostart entry name /usr/local/bin. In the
# other directory they need that path, and the unit has to wait for its mount
# (/opt is one on SteamOS). Changes nothing for the default directory.
adapt_to_install_dir() {
    [[ $INSTALL_DIR != "$DEFAULT_INSTALL_DIR" ]] || return 0
    sed -i -e "s|${DEFAULT_INSTALL_DIR}/|${INSTALL_DIR}/|g" \
        -e "s|^\[Unit\]$|[Unit]\nRequiresMountsFor=${INSTALL_DIR}|" "$@"
}
# The agent as typed in a shell: /opt/screenguard/bin is not on the PATH.
agent_cmd() {
    if [[ $INSTALL_DIR == "$DEFAULT_INSTALL_DIR" ]]; then
        echo "screenguard-agent"
    else
        echo "${INSTALL_DIR}/screenguard-agent"
    fi
}
# Keeps the agent's files in /etc across SteamOS updates. Its systemd unit is
# kept by SteamOS itself, /var/lib is copied over. Does nothing elsewhere.
write_keep_list() {
    [[ -d $KEEP_LIST_DIR ]] || return 0
    {
        echo "# Written by ScreenGuard's install.sh: kept across system updates."
        echo "${CONFIG_DIR}/**"
        echo "/etc/dbus-1/system.d/screenguard-dbus.conf"
        echo "/etc/xdg/autostart/screenguard-tray.desktop"
        # only if we took nss-resolve out of it (see below)
        if [[ -f "${CONFIG_DIR}/.nsswitch_hosts_orig" ]]; then echo "/etc/nsswitch.conf"; fi
    } > "${KEEP_LIST_DIR}/screenguard.conf"
    info "Installed ${KEEP_LIST_DIR}/screenguard.conf (settings survive system updates)"
}

# ── refusing a blocked child at login (#40) ──────────────────────────────────
# The script the login screen runs. It can only say no with exit code 3, and the
# PAM line refuses on nothing else: a missing or broken script lets everyone in.
write_login_check() {
    cat > "$1" <<'LOGINCHECK'
#!/bin/sh
# ScreenGuard: asks the agent whether PAM_USER may log in or unlock right now.
# Installed by install.sh and run by PAM. Exit 3 means no. Anything else, this
# script failing included, lets the user in.
PATH=/usr/bin:/bin:/usr/sbin:/sbin
[ -n "${PAM_USER:-}" ] || exit 0
uid=$(id -u -- "$PAM_USER" 2>/dev/null) || exit 0
# the answer is the reason for refusing, empty if the user may get in
answer=$(timeout 5 busctl --system --timeout=4 --json=short call org.screenguard.Agent \
    /org/screenguard/Agent org.screenguard.Agent1 MayLogin u "$uid" 2>/dev/null) || exit 0
case $answer in
    '{"type":"s","data":["'*'"]}') ;;
    *) exit 0 ;;
esac
message=${answer#'{"type":"s","data":["'}
message=${message%'"]}'}
[ -n "$message" ] || exit 0
printf '%s\n' "$message"
# GNOME's login screen drops the message if the refusal follows at once
case ${PAM_SERVICE:-} in gdm*) sleep 3 ;; esac
exit 3
LOGINCHECK
    chmod 755 "$1"
}
# The PAM line: exit code 3 is the only refusal.
login_check_line() {
    echo "auth requisite pam_exec.so quiet stdout /bin/sh -c [$1; test \$? -ne 3]"
}
# Where the system's PAM file lives in /usr/lib: a file of our own in /etc that
# adds the check and includes the original, so package updates still count.
is_login_check_wrapper() { grep -qs 'screenguard-may-login-wrapper' "$1"; }
write_login_check_wrapper() {
    local file=$1 vendor=$2 script=$3 tmp type
    tmp=$(mktemp "${file}.XXXXXX") || return 1
    {
        echo "#%PAM-1.0"
        echo "# screenguard-may-login-wrapper: made by ScreenGuard's install.sh, removed on uninstall."
        # substack: a "sufficient" module in the original can't skip the check
        printf 'auth      substack %s\n' "$vendor"
        login_check_line "$script"
        for type in account password session; do
            printf '%-9s include  %s\n' "$type" "$vendor"
        done
    } > "$tmp" && chmod 644 "$tmp" && mv "$tmp" "$file" || { rm -f "$tmp"; return 1; }
}
# Puts the check right after the password in one PAM file: after the included
# stack that asks for it, else after the last auth line. Asked before the
# password, KDE's screen lock would retry a refusal every few seconds for as long
# as it is shown. In the auth step, not account: GNOME unlocks the screen whatever
# that one says, and KDE never runs it. Replaces the file in one move.
add_login_check_line() {
    local file=$1 script=$2 tmp line after
    line=$(login_check_line "$script")
    after=$(awk '
        /screenguard-may-login/ { next }
        { n++ }
        /^-?auth[ \t]+(include|substack)[ \t]|^@include[ \t]+common-auth/ { stack = n }
        /^-?auth[ \t]/ { last = n }
        END { print stack ? stack : last }' "$file") || return 1
    [[ -n $after ]] || return 1
    tmp=$(mktemp "${file}.XXXXXX") || return 1
    if cp -p "$file" "$tmp" && awk -v line="$line" -v after="$after" '
            /screenguard-may-login/ { next }
            { print }
            ++n == after { print line }' "$file" > "$tmp"; then
        mv "$tmp" "$file"
    else
        rm -f "$tmp"
        return 1
    fi
}
install_login_check() {
    local script="${INSTALL_DIR}/screenguard-may-login" service added=""
    write_login_check "$script" || { warn "Could not write ${script}, login screens left as they are"; return 0; }
    for service in $LOGIN_CHECK_SERVICES; do
        local file="${PAM_DIR}/${service}" vendor="${PAM_VENDOR_DIR}/${service}" done_ok=0
        [[ -L $file ]] && continue
        if [[ ! -e $file ]] || is_login_check_wrapper "$file"; then
            if [[ -f $vendor ]]; then
                write_login_check_wrapper "$file" "$vendor" "$script" && done_ok=1
            else
                # the original is gone: a file that includes it would refuse everyone
                rm -f "$file"
                continue
            fi
        else
            add_login_check_line "$file" "$script" && done_ok=1
        fi
        if [[ $done_ok -eq 1 ]]; then
            added+=" ${service}"
        else
            warn "Could not change ${file}, left as it is"
        fi
    done
    if [[ -n $added ]]; then
        info "A child with no time left is now refused at:${added}"
    else
        warn "No supported login screen found: a child with no time left is locked after logging in"
    fi
}
# The lines first, then the script they run.
remove_login_check() {
    local service
    for service in $LOGIN_CHECK_SERVICES; do
        if is_login_check_wrapper "${PAM_DIR}/${service}"; then
            rm -f "${PAM_DIR}/${service}"
            info "Removed ${PAM_DIR}/${service}"
        elif grep -qs 'screenguard-may-login' "${PAM_DIR}/${service}"; then
            sed -i '/screenguard-may-login/d' "${PAM_DIR}/${service}"
            info "Removed the login check from ${PAM_DIR}/${service}"
        fi
    done
    rm -f "${INSTALL_DIR}/screenguard-may-login"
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

# How the docs run this script; used in the hints it prints.
RUN_CMD="curl -fsSL ${RELEASES_URL}/install.sh | sudo bash -s --"

# Web UI address for an agent paired with server address $1: same host, port 5000
# (or WEBUI_PORT). The tray's "Open Admin Page" opens it.
webui_url_for() {
    local host
    host=$(echo "$1" | sed 's|^[a-z]*://||;s|:.*||;s|/.*||')
    echo "http://${host}:${WEBUI_PORT:-5000}"
}

# Wait for the agent to find the server and open a pairing request — local and
# cloud alike: both servers require the code to accept the machine. Sets
# PAIRING_CODE: the code, "(already paired)", or empty if not reached yet.
wait_for_pairing_code() {
    info "Waiting for the agent to contact the server..."
    for _ in $(seq 30); do
        if PAIRING_CODE=$("${INSTALL_DIR}/screenguard-agent" --show-pairing-code 2>/dev/null); then
            return 0
        elif [[ $? -eq 3 ]]; then
            PAIRING_CODE="(already paired)"
            return 0
        fi
        PAIRING_CODE=""
        sleep 1
    done
}

# After a restart: true if screenguard-agent is running and still the same
# process ~20 s later. A new binary that crashes on start fails this (systemd
# keeps restarting it), and the update then puts the previous one back.
agent_stays_up() {
    local pid_first pid_later
    sleep "${AGENT_SETTLE_SECS:-5}"
    systemctl is-active --quiet screenguard-agent || return 1
    pid_first=$(systemctl show -p MainPID --value screenguard-agent)
    sleep "${AGENT_WATCH_SECS:-15}"
    systemctl is-active --quiet screenguard-agent || return 1
    pid_later=$(systemctl show -p MainPID --value screenguard-agent)
    [[ -n $pid_first && $pid_first != 0 && $pid_first == "$pid_later" ]]
}

print_pairing_code() {
    if [[ $PAIRING_CODE == "(already paired)" ]]; then
        echo -e "  Pairing: this machine is already paired with the server."
    elif [[ -n $PAIRING_CODE ]]; then
        echo
        echo -e "  ${BOLD}Pairing code: ${PAIRING_CODE}${RESET}"
        echo -e "  In the web UI open Agents, click Accept on this machine and enter the code."
        echo -e "  The code is valid for 5 minutes; a new one is issued after that. Show the current one with:"
        echo -e "    sudo $(agent_cmd) --show-pairing-code"
    else
        echo -e "  Pairing: the agent hasn't reached the server yet. Once it does, show its code with:"
        echo -e "    sudo $(agent_cmd) --show-pairing-code"
        echo -e "  then enter it in the web UI (Agents → Accept)."
        if [[ -n $CLOUD_ACCOUNT ]]; then
            echo -e "  If no code ever appears, check that ${CLOUD_ACCOUNT} is your family's confirmed sign-up email."
        fi
    fi
}

MODE="install"
DB_URL=""
CLOUD_ACCOUNT=""
for arg in "$@"; do
    case $arg in
        --update)    MODE="update"    ;;
        --uninstall) MODE="uninstall" ;;
        --reset)     MODE="reset"     ;;
        --db-url=*)  DB_URL="${arg#--db-url=}" ;;
        --cloud-account=*)
            CLOUD_ACCOUNT="${arg#--cloud-account=}"
            [[ $CLOUD_ACCOUNT == *@* ]] || error "--cloud-account expects the email you signed up to ScreenGuard Cloud with, got: ${CLOUD_ACCOUNT}"
            is_placeholder_email "$CLOUD_ACCOUNT" \
                && error "--cloud-account=${CLOUD_ACCOUNT} is the example from the instructions. Replace it with the email you signed up to ScreenGuard Cloud with."
            ;;
        --help|-h)
            echo "Usage: sudo bash install.sh [--update | --reset | --uninstall] [--db-url=<postgres://...>] [--cloud-account=<email>]"
            echo "  (no flag)                 Fresh install — interactive, SQLite by default"
            echo "  --update                  Download latest binaries, restart services"
            echo "  --reset                   Pair the agent again, e.g. with a server at a new address"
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

INSTALL_DIR=$(choose_install_dir)
# Say so before anything is stopped or removed (SteamOS with its read-only mode
# switched off for the install, and on again since).
if [[ $MODE == update || $MODE == uninstall ]] && has_screenguard "$INSTALL_DIR" && ! dir_writable "$INSTALL_DIR"; then
    error "ScreenGuard is installed in ${INSTALL_DIR}, which is read-only now. Make it writable and run this again (SteamOS: sudo steamos-readonly disable). Nothing was changed."
fi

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
        echo "  • screenguard-tray and screenguard-dashboard binaries, XDG autostart entry"
    fi
    [[ $WEBUI_INSTALLED -eq 1 ]] && echo "  • screenguard-webui (${WEBUI_DIR}) and systemd unit"
    echo "  • Systemd units in ${SYSTEMD_DIR}/"
    # Agent only: config and data belong to the agent alone, so they go too. With a
    # server here they also hold its database, which is never deleted unasked.
    AGENT_ONLY=0
    [[ $AGENT_INSTALLED -eq 1 && $SERVER_INSTALLED -eq 0 && $WEBUI_INSTALLED -eq 0 \
        && ! -f "${DATA_DIR}/server.db" ]] && AGENT_ONLY=1
    if [[ $AGENT_ONLY -eq 1 ]]; then
        echo "  • Config ${CONFIG_DIR}/ and data ${DATA_DIR}/ (pairing, cached rules, usage)"
    else
        echo
        echo "  Config and data directories will be removed only if you confirm separately."
    fi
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
    if [[ $AGENT_INSTALLED -eq 1 ]]; then
        remove_login_check
    fi
    for bin in screenguard-server screenguard-agent screenguard-agent.prev screenguard-tray screenguard-dashboard; do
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
    if [[ -f "${KEEP_LIST_DIR}/screenguard.conf" ]]; then
        rm -f "${KEEP_LIST_DIR}/screenguard.conf"
        info "Removed ${KEEP_LIST_DIR}/screenguard.conf"
    fi
    if [[ $INSTALL_DIR == "$ALT_INSTALL_DIR" ]]; then
        # only when empty: the web UI may live next to it
        rmdir "$ALT_INSTALL_DIR" "${ALT_INSTALL_DIR%/bin}" 2>/dev/null || true
    fi
    systemctl daemon-reload

    # Restore nsswitch.conf if we patched it during install.
    if [[ -f "${CONFIG_DIR}/.nsswitch_hosts_orig" ]]; then
        orig_line=$(cat "${CONFIG_DIR}/.nsswitch_hosts_orig")
        sed -i "s|^hosts:.*|${orig_line}|" /etc/nsswitch.conf
        rm -f "${CONFIG_DIR}/.nsswitch_hosts_orig"
        info "Restored /etc/nsswitch.conf hosts line"
    fi

    if [[ $AGENT_ONLY -eq 1 ]]; then
        rm -rf "${CONFIG_DIR}" "${DATA_DIR}"
        info "Removed ${CONFIG_DIR} and ${DATA_DIR}"
    else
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
        echo "  • screenguard-dashboard"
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
        adapt_to_install_dir "${TMP}/screenguard-agent.service" "${TMP}/screenguard-tray.desktop"
        download_dashboard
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
        # Keep the version that ran until now: it goes back if the new one doesn't
        # stay up (see "Restarting services"). That works because the agent's
        # database only ever gains tables and columns, so an older agent still
        # reads what a newer one left; keep agent.db changes additive.
        cp -p "${INSTALL_DIR}/screenguard-agent" "${INSTALL_DIR}/screenguard-agent.prev"
        cp "${TMP}/screenguard-agent" "${INSTALL_DIR}/screenguard-agent"
        cp "${TMP}/screenguard-agent.service" "${SYSTEMD_DIR}/screenguard-agent.service"
        info "Updated screenguard-agent"
        # screenguard-tray runs as a desktop autostart (not a systemd unit), so stop
        # any running instance before replacing the binary to avoid ETXTBSY.
        # By path: the process name is cut to 15 characters ("screenguard-tra"),
        # so `pkill -x screenguard-tray` never matched and the old tray kept
        # running. The agent starts the new one when it comes back (#60).
        pkill -f "^${INSTALL_DIR}/screenguard-tray( |\$)" 2>/dev/null || true
        # Use `install` (which creates a new inode via rename) instead of cp so the
        # copy is atomic and safe even if a stale instance is still shutting down.
        install -m 755 "${TMP}/screenguard-tray" "${INSTALL_DIR}/screenguard-tray"
        cp "${TMP}/screenguard-tray.desktop" "/etc/xdg/autostart/screenguard-tray.desktop"
        mkdir -p /etc/dbus-1/system.d
        cp "${TMP}/screenguard-dbus.conf" "/etc/dbus-1/system.d/screenguard-dbus.conf"
        systemctl reload dbus 2>/dev/null || true
        info "Updated screenguard-tray"
        install_dashboard
        install_login_check
        if grep -qE '^hosts:.*( resolve | resolve$)' /etc/nsswitch.conf; then
            mkdir -p "${CONFIG_DIR}"
            grep '^hosts:' /etc/nsswitch.conf > "${CONFIG_DIR}/.nsswitch_hosts_orig"
            sed -i -E 's/ resolve(\s+\[[^]]*\])?//' /etc/nsswitch.conf
            sed -i -E 's/  +/ /g' /etc/nsswitch.conf
            info "Removed nss-resolve from /etc/nsswitch.conf (required for web filtering)"
        fi
        write_keep_list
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
    ROLLED_BACK=0
    if [[ $AGENT_INSTALLED -eq 1 ]]; then
        systemctl restart screenguard-agent
        info "screenguard-agent restarted"
        if ! agent_stays_up; then
            warn "The new screenguard-agent does not stay up. Its last log lines:"
            journalctl -u screenguard-agent -n 15 --no-pager 2>/dev/null || true
            warn "Putting the previous version back"
            install -m 755 "${INSTALL_DIR}/screenguard-agent.prev" "${INSTALL_DIR}/screenguard-agent"
            systemctl restart screenguard-agent
            ROLLED_BACK=1
            if agent_stays_up; then
                warn "The previous screenguard-agent is running again"
            else
                warn "The previous screenguard-agent does not stay up either. Check: journalctl -u screenguard-agent"
            fi
        fi
    fi
    if [[ $WEBUI_INSTALLED -eq 1 ]]; then
        systemctl restart screenguard-webui
        info "screenguard-webui restarted"
    fi

    if [[ $ROLLED_BACK -eq 1 ]]; then
        header "Done, but the agent update was rolled back: the agent runs the version it had before."
    else
        header "Done — ScreenGuard updated to latest release."
    fi
    # 0 also after a rollback: the machine is in a working state, and a remote
    # update must not leave a failed unit behind.
    exit 0
fi

# ════════════════════════════════════════════════════════════════════════════
# RESET — pair the agent again, e.g. with a server at a new address (#56)
# ════════════════════════════════════════════════════════════════════════════
if [[ $MODE == reset ]]; then
    header "ScreenGuard agent reset"
    [[ -f "${INSTALL_DIR}/screenguard-agent" ]] \
        || error "The agent is not installed on this machine. Run without --reset to install it."
    # An agent from before --show-server would ignore the flag and start up as a
    # second agent instead of answering. (The flag itself is compiled into
    # integer compares; this message of the new --reset is stored as text.)
    grep -qa 'with mDNS on its next start' "${INSTALL_DIR}/screenguard-agent" \
        || error "This agent is too old to be reset this way. Update it first: ${RUN_CMD} --update"

    CURRENT_SERVER=$("${INSTALL_DIR}/screenguard-agent" --show-server 2>/dev/null) || CURRENT_SERVER=""
    CLOUD_ACCOUNT=$(sed -nE 's/^[[:space:]]*cloud_account[[:space:]]*=[[:space:]]*"?([^"#]*)"?.*/\1/p' \
        "${CONFIG_DIR}/agent.toml" 2>/dev/null | head -1 | xargs) || CLOUD_ACCOUNT=""

    if [[ -n $CURRENT_SERVER ]]; then
        info "This agent is paired with the server at ${CURRENT_SERVER}"
    else
        info "This agent is not paired with a server."
    fi
    echo "  It will forget that pairing and pair again; the server has to accept it with"
    echo "  a new pairing code. Rules and usage it already has stay on this machine."

    SERVER_URL=""
    if [[ -n $CLOUD_ACCOUNT ]]; then
        info "Cloud mode: it pairs again with cloud account ${CLOUD_ACCOUNT}"
    else
        header "How should the agent find the server?"
        echo "  1) mDNS auto-discovery  — server broadcasts itself on the local network"
        echo "  2) Fixed URL            — you know the server's address"
        echo
        while true; do
            ask "Enter choice [1-2]" disc "$([[ -n $CURRENT_SERVER ]] && echo 2 || echo 1)"
            case $disc in
                1) SERVER_URL=""; break ;;
                2)
                    ask "Server URL (e.g. http://192.168.1.100:8080)" SERVER_URL "$CURRENT_SERVER"
                    [[ -n $SERVER_URL ]] && break || warn "URL cannot be empty"
                    ;;
                *) warn "Please enter 1 or 2" ;;
            esac
        done
    fi

    echo
    if [[ -n $SERVER_URL ]]; then
        confirm "Pair this agent again with ${SERVER_URL}?" || { echo "Aborted."; exit 0; }
    elif [[ -z $CLOUD_ACCOUNT ]]; then
        confirm "Pair this agent again with a server found by mDNS?" || { echo "Aborted."; exit 0; }
    else
        confirm "Pair this agent again?" || { echo "Aborted."; exit 0; }
    fi

    systemctl stop screenguard-agent 2>/dev/null || true
    RESET_ARGS=(--reset)
    if [[ -n $SERVER_URL ]]; then
        RESET_ARGS+=("--server-url=${SERVER_URL}" "--webui-url=$(webui_url_for "$SERVER_URL")")
    fi
    "${INSTALL_DIR}/screenguard-agent" "${RESET_ARGS[@]}" || error "Agent reset failed"
    # Installs from before the address moved to the agent database kept it in
    # agent.toml; there it would win again over mDNS, so retire those lines.
    if [[ -f "${CONFIG_DIR}/agent.toml" ]] \
        && grep -qE '^[[:space:]]*(server_url|webui_url)[[:space:]]*=' "${CONFIG_DIR}/agent.toml"; then
        sed -i -E 's/^[[:space:]]*(server_url|webui_url)[[:space:]]*=.*/# & (not used any more: the address is set by install.sh --reset)/' \
            "${CONFIG_DIR}/agent.toml"
        info "Commented out the old server address in ${CONFIG_DIR}/agent.toml"
    fi
    systemctl start screenguard-agent
    info "screenguard-agent restarted"

    PAIRING_CODE=""
    wait_for_pairing_code
    header "Done!"
    print_pairing_code
    echo
    exit 0
fi

# ════════════════════════════════════════════════════════════════════════════
# INSTALL (fresh)
# ════════════════════════════════════════════════════════════════════════════
# Running the installer again is not a way to change an installation: say what
# is here and how to update, reset or remove it, and change nothing.
AGENT_INSTALLED=0; SERVER_INSTALLED=0; WEBUI_INSTALLED=0
[[ -f "${INSTALL_DIR}/screenguard-agent"  ]] && AGENT_INSTALLED=1
[[ -f "${INSTALL_DIR}/screenguard-server" ]] && SERVER_INSTALLED=1
[[ -f "${WEBUI_DIR}/app.py"               ]] && WEBUI_INSTALLED=1
if [[ $AGENT_INSTALLED -eq 1 || $SERVER_INSTALLED -eq 1 || $WEBUI_INSTALLED -eq 1 ]]; then
    header "ScreenGuard is already installed on this machine:"
    [[ $AGENT_INSTALLED  -eq 1 ]] && echo "  • agent"
    [[ $SERVER_INSTALLED -eq 1 ]] && echo "  • server"
    [[ $WEBUI_INSTALLED  -eq 1 ]] && echo "  • web UI"
    echo
    echo "  Nothing was changed. Run this script again with one of these:"
    echo
    echo "  Update to the latest release (keeps settings and pairing):"
    echo "    ${RUN_CMD} --update"
    if [[ $AGENT_INSTALLED -eq 1 ]]; then
        echo "  Pair the agent again, e.g. with a server at a new address:"
        echo "    ${RUN_CMD} --reset"
    fi
    echo "  Remove ScreenGuard:"
    echo "    ${RUN_CMD} --uninstall"
    echo
    exit 0
fi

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

# The server's own computer is recognised by /usr/local/bin/screenguard-server.
if [[ ${INSTALL_SERVER:-0} -eq 1 && $INSTALL_DIR != "$DEFAULT_INSTALL_DIR" ]]; then
    error "The server can't be installed this way on SteamOS or with a read-only ${DEFAULT_INSTALL_DIR}. Run it elsewhere or in Docker (see docs/install.md) and install only the agent here."
fi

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
    download_dashboard
fi

if [[ $INSTALL_WEBUI -eq 1 ]]; then
    info "Downloading screenguard-webui..."
    download "${RELEASES_URL}/screenguard-webui.tar.gz" "${TMP}/screenguard-webui.tar.gz"
    download "${RELEASES_URL}/screenguard-webui.service" "${TMP}/screenguard-webui.service"
fi

download "${RELEASES_URL}/screenguard-server.service" "${TMP}/screenguard-server.service"
download "${RELEASES_URL}/screenguard-agent.service"  "${TMP}/screenguard-agent.service"
if [[ ${INSTALL_AGENT:-0} -eq 1 ]]; then
    adapt_to_install_dir "${TMP}/screenguard-agent.service" "${TMP}/screenguard-tray.desktop"
fi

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
    if [[ $INSTALL_DIR == "$ALT_INSTALL_DIR" ]]; then
        # 755 whatever the umask: the child's session runs the tray from here
        install -d -m 755 "${ALT_INSTALL_DIR%/bin}" "$ALT_INSTALL_DIR"
    fi
    cp "${TMP}/screenguard-agent" "${INSTALL_DIR}/screenguard-agent"
    info "Installed ${INSTALL_DIR}/screenguard-agent"
    cp "${TMP}/screenguard-tray" "${INSTALL_DIR}/screenguard-tray"
    info "Installed ${INSTALL_DIR}/screenguard-tray"
    install_dashboard
    mkdir -p /etc/xdg/autostart
    cp "${TMP}/screenguard-tray.desktop" "/etc/xdg/autostart/screenguard-tray.desktop"
    info "Installed /etc/xdg/autostart/screenguard-tray.desktop"
    mkdir -p /etc/dbus-1/system.d
    cp "${TMP}/screenguard-dbus.conf" "/etc/dbus-1/system.d/screenguard-dbus.conf"
    systemctl reload dbus 2>/dev/null || true
    info "Installed D-Bus policy /etc/dbus-1/system.d/screenguard-dbus.conf"
    install_login_check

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
        else
            # The server address is not kept here but in the agent's database,
            # with its pairing (#56); set below.
            cat > "${CONFIG_DIR}/agent.toml" <<EOF
# ScreenGuard agent settings.
# The server address is stored with the agent's pairing. To pair with another
# server (or the same one at a new address) run:
#   ${RUN_CMD} --reset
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

    # Start with no pairing (a database kept from an earlier install may hold
    # one) and the server to pair with, if one was given (#56).
    RESET_ARGS=(--reset)
    if [[ -n $SERVER_URL ]]; then
        RESET_ARGS+=("--server-url=${SERVER_URL}" "--webui-url=$(webui_url_for "$SERVER_URL")")
    fi
    "${INSTALL_DIR}/screenguard-agent" "${RESET_ARGS[@]}" >/dev/null || error "Could not set up the agent database"
    [[ -n $SERVER_URL ]] && info "The agent will pair with ${SERVER_URL}"

    write_keep_list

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
    wait_for_pairing_code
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
    if [[ -n $CLOUD_ACCOUNT ]]; then
        echo
        echo -e "  Cloud mode (experimental): account ${CLOUD_ACCOUNT}"
    fi
    print_pairing_code
fi

echo
echo -e "  To update later:    ${RUN_CMD} --update"
[[ ${INSTALL_AGENT:-0} -eq 1 ]] && echo -e "  To change server:   ${RUN_CMD} --reset"
echo -e "  To uninstall later: ${RUN_CMD} --uninstall"
echo
