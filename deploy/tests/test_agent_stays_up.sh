#!/usr/bin/env bash
# Tests install.sh's agent_stays_up, the check that decides whether
# `install.sh --update` puts the previous agent back (#60).
#   bash deploy/tests/test_agent_stays_up.sh
# systemctl and sleep are replaced by fakes; nothing on the machine is touched.
set -uo pipefail
cd "$(dirname "$0")/../.."

# Only the function, cut out of install.sh (sourcing the script would run it).
eval "$(sed -n '/^agent_stays_up() {/,/^}/p' install.sh)"
declare -F agent_stays_up >/dev/null || { echo "agent_stays_up not found in install.sh"; exit 1; }

sleep() { :; }
# Each scenario lists the answers is-active and MainPID give, one per call.
systemctl() {
    case "$1 $2" in
        "is-active --quiet") local a=${ACTIVE[$ai]}; ai=$((ai + 1)); [[ $a == active ]] ;;
        # called in $(...), a subshell: its counter lives in a file
        "show -p")           local n; n=$(<"$PI_FILE"); echo "${PIDS[$n]}"; echo $((n + 1)) >"$PI_FILE" ;;
        *) echo "unexpected: systemctl $*" >&2; return 2 ;;
    esac
}

PI_FILE=$(mktemp)
trap 'rm -f "$PI_FILE"' EXIT
failures=0
check() {
    local name=$1 expected=$2
    ACTIVE=($3) PIDS=($4) ai=0
    echo 0 >"$PI_FILE"
    if agent_stays_up; then got=up; else got=down; fi
    if [[ $got == "$expected" ]]; then echo "ok   $name"; else echo "FAIL $name: expected $expected, got $got"; failures=$((failures + 1)); fi
}

check "runs and stays the same process"     up   "active active"     "4242 4242"
check "not running after the restart"       down "inactive"          ""
check "restarted by systemd in between"     down "active active"     "4242 4300"
check "stopped by the second look"          down "active inactive"   "4242"
check "no main process"                     down "active active"     "0 0"

[[ $failures -eq 0 ]] && echo "all passed" || { echo "$failures failed"; exit 1; }
