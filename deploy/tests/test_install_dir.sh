#!/usr/bin/env bash
# Tests where install.sh puts ScreenGuard and what it changes for that (#76).
#   bash deploy/tests/test_install_dir.sh
# Everything happens in a temporary directory; nothing on the machine is touched.
set -uo pipefail
cd "$(dirname "$0")/../.."

# Only these functions, cut out of install.sh (sourcing the script would run it).
for f in is_steamos dir_writable has_screenguard choose_install_dir adapt_to_install_dir agent_cmd write_keep_list; do
    eval "$(sed -n "/^$f() {.*}\$/p;/^$f() {\$/,/^}/p" install.sh)"
    declare -F "$f" >/dev/null || { echo "$f not found in install.sh"; exit 1; }
done
info() { :; }

T=$(mktemp -d)
trap 'chmod -R u+w "$T"; rm -rf "$T"' EXIT
failures=0
check() {
    local name=$1 expected=$2 got=$3
    if [[ $got == "$expected" ]]; then echo "ok   $name"; else echo "FAIL $name: expected '$expected', got '$got'"; failures=$((failures + 1)); fi
}
yn() { if "$@"; then echo yes; else echo no; fi; }

printf 'NAME="SteamOS"\nID=steamos\nID_LIKE=arch\n' >"$T/steamos"
printf 'NAME="Bazzite"\nID=bazzite\nID_LIKE="fedora"\nVARIANT_ID=steamos-like\n' >"$T/other"
check "SteamOS is recognised"       yes "$(yn is_steamos "$T/steamos")"
check "another system is not"       no  "$(yn is_steamos "$T/other")"

# choose_install_dir, with a made-up system per case
is_steamos() { [[ $STEAMOS == 1 ]]; }
new_case() {
    STEAMOS=$1
    DEFAULT_INSTALL_DIR=$T/$2/usr ALT_INSTALL_DIR=$T/$2/opt/screenguard/bin
    mkdir -p "$DEFAULT_INSTALL_DIR" "$ALT_INSTALL_DIR"
}
new_case 0 normal;   check "normal system: as before"        "$DEFAULT_INSTALL_DIR" "$(choose_install_dir)"
new_case 1 deck;     check "SteamOS, fresh"                  "$ALT_INSTALL_DIR"     "$(choose_install_dir)"
new_case 1 oldsteam; touch "$DEFAULT_INSTALL_DIR/screenguard-agent"
check "existing install stays, SteamOS too"                  "$DEFAULT_INSTALL_DIR" "$(choose_install_dir)"
new_case 0 moved;    touch "$ALT_INSTALL_DIR/screenguard-agent"
check "install in /opt is found again"                       "$ALT_INSTALL_DIR"     "$(choose_install_dir)"
new_case 0 server;   touch "$DEFAULT_INSTALL_DIR/screenguard-server"
check "server-only install stays"                            "$DEFAULT_INSTALL_DIR" "$(choose_install_dir)"
if [[ $EUID -ne 0 ]]; then
    new_case 0 ro;   chmod a-w "$DEFAULT_INSTALL_DIR"
    check "read-only, not SteamOS"                           "$ALT_INSTALL_DIR"     "$(choose_install_dir)"
    new_case 0 roold; touch "$DEFAULT_INSTALL_DIR/screenguard-agent"; chmod a-w "$DEFAULT_INSTALL_DIR"
    check "existing install stays when turned read-only"     "$DEFAULT_INSTALL_DIR" "$(choose_install_dir)"
fi
check "the write probe leaves nothing behind" "" "$(ls -A "$T/normal/usr")"

# adapt_to_install_dir, on the files that are released
DEFAULT_INSTALL_DIR=/usr/local/bin ALT_INSTALL_DIR=/opt/screenguard/bin
copy() { cp deploy/screenguard-agent.service deploy/screenguard-tray.desktop "$T/"; }
FILES=("$T/screenguard-agent.service" "$T/screenguard-tray.desktop")

INSTALL_DIR=$DEFAULT_INSTALL_DIR; copy; adapt_to_install_dir "${FILES[@]}"
check "default: unit untouched"  yes "$(yn cmp -s deploy/screenguard-agent.service "${FILES[0]}")"
check "default: entry untouched" yes "$(yn cmp -s deploy/screenguard-tray.desktop "${FILES[1]}")"
check "default: agent by name"   screenguard-agent "$(agent_cmd)"

INSTALL_DIR=$ALT_INSTALL_DIR; copy; adapt_to_install_dir "${FILES[@]}"
check "unit starts the moved agent" "ExecStart=/opt/screenguard/bin/screenguard-agent" "$(grep ^ExecStart= "${FILES[0]}")"
check "unit waits for the mount"    "RequiresMountsFor=/opt/screenguard/bin"           "$(sed -n '/^\[Unit\]/{n;p}' "${FILES[0]}")"
check "autostart runs the moved tray" "Exec=/opt/screenguard/bin/screenguard-tray"     "$(grep ^Exec= "${FILES[1]}")"
check "no /usr/local left"          "" "$(grep -h /usr/local "${FILES[@]}")"
check "full path in hints"          /opt/screenguard/bin/screenguard-agent "$(agent_cmd)"

# write_keep_list
CONFIG_DIR=$T/etc KEEP_LIST_DIR=$T/keep
mkdir -p "$CONFIG_DIR"
write_keep_list
check "no keep list dir: nothing written" no "$(yn test -e "$KEEP_LIST_DIR")"
mkdir -p "$KEEP_LIST_DIR"
write_keep_list
check "nsswitch.conf not listed unless changed" no "$(yn grep -qx /etc/nsswitch.conf "$KEEP_LIST_DIR/screenguard.conf")"
check "config is listed" yes "$(yn grep -qxF "$CONFIG_DIR/**" "$KEEP_LIST_DIR/screenguard.conf")"
touch "$CONFIG_DIR/.nsswitch_hosts_orig"
write_keep_list
check "nsswitch.conf listed once changed" yes "$(yn grep -qx /etc/nsswitch.conf "$KEEP_LIST_DIR/screenguard.conf")"

[[ $failures -eq 0 ]] && echo "all passed" || { echo "$failures failed"; exit 1; }
