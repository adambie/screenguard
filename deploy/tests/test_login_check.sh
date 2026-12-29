#!/usr/bin/env bash
# Tests the login check install.sh puts in front of login screens (#40).
#   bash deploy/tests/test_login_check.sh
# Everything happens in a temporary directory; nothing on the machine is touched.
set -uo pipefail
cd "$(dirname "$0")/../.."
exec </dev/null

# Only these functions, cut out of install.sh (sourcing the script would run it).
for f in write_login_check login_check_line is_login_check_wrapper write_login_check_wrapper add_login_check_line install_login_check remove_login_check; do
    eval "$(sed -n "/^$f() {.*}\$/p;/^$f() {\$/,/^}/p" install.sh)"
    declare -F "$f" >/dev/null || { echo "$f not found in install.sh"; exit 1; }
done
eval "$(grep '^LOGIN_CHECK_SERVICES=' install.sh)"
info() { :; }
warn() { echo "warn: $*"; }

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
failures=0
check() {
    local name=$1 expected=$2 got=$3
    if [[ $got == "$expected" ]]; then echo "ok   $name"; else echo "FAIL $name: expected '$expected', got '$got'"; failures=$((failures + 1)); fi
}

# ── the script ───────────────────────────────────────────────────────────────
mkdir "$T/bin"
write_login_check "$T/check"
# the script sets its own PATH: point it at the fake busctl for the test
sed -i "s|^PATH=|PATH=$T/bin:|" "$T/check"
# $1: what the fake agent prints, $2: busctl's exit code
agent() { printf '#!/bin/sh\nprintf "%%s\\n" %q\nexit %s\n' "$1" "$2" > "$T/bin/busctl"; chmod +x "$T/bin/busctl"; }
printf '#!/bin/sh\nexit 0\n' > "$T/bin/sleep"; chmod +x "$T/bin/sleep"
run() { out=$(PAM_USER=${1-$(id -un)} PAM_SERVICE=${2-sddm} sh "$T/check"); code=$?; }

agent '{"type":"s","data":[""]}' 0;  run;  check "allowed"                       "0:"  "$code:$out"
agent '{"type":"s","data":["Nie masz teraz czasu ekranu."]}' 0
run;                                 check "refused, with the reason"      "3:Nie masz teraz czasu ekranu." "$code:$out"
run "$(id -un)" gdm-password;        check "refused at GNOME's screen"     "3:Nie masz teraz czasu ekranu." "$code:$out"
run no-such-user;                    check "unknown user gets in"          "0:"  "$code:$out"
run "";                              check "no user name gets in"          "0:"  "$code:$out"
agent 'Call failed: Unknown method' 1; run; check "older agent: gets in"   "0:"  "$code:$out"
agent 'something else entirely' 0;   run;  check "unexpected answer: gets in" "0:" "$code:$out"
rm "$T/bin/busctl"; printf '#!/bin/sh\nkill -SEGV $$\n' > "$T/bin/busctl"; chmod +x "$T/bin/busctl"
run;                                 check "crashing busctl: gets in"      "0:"  "$code:$out"

# ── the PAM files ────────────────────────────────────────────────────────────
PAM_DIR=$T/pam PAM_VENDOR_DIR=$T/vendor INSTALL_DIR=$T/inst
mkdir "$PAM_DIR" "$PAM_VENDOR_DIR" "$INSTALL_DIR"
# Ubuntu's GNOME, SteamOS's KDE, a file with only an include, and autologin
printf '#%%PAM-1.0\nauth    requisite       pam_nologin.so\n@include common-auth\n@include common-account\n' > "$PAM_DIR/gdm-password"
printf '#%%PAM-1.0\n\nauth       include    system-local-login\naccount    include    system-local-login\n' > "$PAM_DIR/kde"
printf '#%%PAM-1.0\n@include common-auth\n' > "$PAM_DIR/sddm"
printf 'auth required pam_permit.so\n' > "$PAM_DIR/gdm-autologin"
printf 'auth required pam_permit.so\n' > "$PAM_DIR/sddm-autologin"
chmod 644 "$PAM_DIR"/*
cp -r "$PAM_DIR" "$T/before"

install_login_check >/dev/null
line="auth requisite pam_exec.so quiet stdout /bin/sh -c [$INSTALL_DIR/screenguard-may-login; test \$? -ne 3]"
check "after the password (GNOME)"        "$line" "$(sed -n 4p "$PAM_DIR/gdm-password")"
check "after the password (KDE)"          "$line" "$(sed -n 4p "$PAM_DIR/kde")"
check "after an include"                  "$line" "$(sed -n 3p "$PAM_DIR/sddm")"
printf 'auth required pam_unix.so\nauth optional pam_env.so\naccount required pam_unix.so\n' > "$T/plain"
add_login_check_line "$T/plain" "$INSTALL_DIR/screenguard-may-login"
check "no stack: after the last auth line" "$line" "$(sed -n 3p "$T/plain")"
printf 'account required pam_unix.so\n' > "$T/noauth"
check "no auth step: left alone" "1 account required pam_unix.so" "$(add_login_check_line "$T/noauth" x; echo $? "$(cat "$T/noauth")")"
check "file mode is kept"                 644     "$(stat -c %a "$PAM_DIR/kde")"
check "autologin is left alone" "" "$(diff "$T/before/gdm-autologin" "$PAM_DIR/gdm-autologin"; diff "$T/before/sddm-autologin" "$PAM_DIR/sddm-autologin")"
check "no temporary files left"           "5"     "$(ls -A "$PAM_DIR" | wc -l)"
check "the script is executable"          755     "$(stat -c %a "$INSTALL_DIR/screenguard-may-login")"

# a missing script must not refuse anyone: the command as PAM runs it
cmd=${line#*-c [}; cmd=${cmd%]}
sh -c "${cmd/$INSTALL_DIR/$T\/gone}" 2>/dev/null; check "script gone: gets in" 0 "$?"
printf '#!/bin/sh\nexit 3\n' > "$T/no"; chmod +x "$T/no"
sh -c "${cmd/$INSTALL_DIR\/screenguard-may-login/$T\/no}"; check "exit 3 refuses" 1 "$?"

install_login_check >/dev/null   # an update
check "updating keeps one line"           1       "$(grep -c screenguard-may-login "$PAM_DIR/gdm-password")"

remove_login_check >/dev/null
check "uninstall restores every file"     ""      "$(diff -r "$T/before" "$PAM_DIR")"
check "uninstall removes the script"      no      "$([[ -e $INSTALL_DIR/screenguard-may-login ]] && echo yes || echo no)"

# ── files that only exist in /usr/lib (Plasma Login Manager) ─────────────────
rm "$PAM_DIR"/*
printf 'auth include system-login\n' > "$PAM_VENDOR_DIR/plasmalogin"
printf 'auth include system-local-login\n' > "$PAM_VENDOR_DIR/kde"
printf 'auth required pam_permit.so\n' > "$PAM_VENDOR_DIR/plasmalogin-autologin"
printf 'auth include system-login\n' > "$PAM_VENDOR_DIR/sddm"
printf '#%%PAM-1.0\nauth include system-login\n' > "$PAM_DIR/sddm"   # /etc wins
cp -r "$PAM_DIR" "$T/before-vendor"
install_login_check >/dev/null
check "a wrapper runs the original"  "auth      substack $PAM_VENDOR_DIR/plasmalogin" "$(sed -n 3p "$PAM_DIR/plasmalogin")"
check "then the check"               "$line" "$(sed -n 4p "$PAM_DIR/plasmalogin")"
check "and includes the other steps" 3       "$(grep -c "include  $PAM_VENDOR_DIR/kde" "$PAM_DIR/kde")"
check "an /etc file is not replaced" 0       "$(grep -c 'include  ' "$PAM_DIR/sddm")"
check "autologin gets no wrapper"    no      "$([[ -e $PAM_DIR/plasmalogin-autologin ]] && echo yes || echo no)"
check "the original is untouched"    "auth include system-login" "$(cat "$PAM_VENDOR_DIR/plasmalogin")"
cp "$PAM_DIR/plasmalogin" "$T/wrapper"
install_login_check >/dev/null
check "updating rewrites it the same" ""     "$(diff "$T/wrapper" "$PAM_DIR/plasmalogin")"
rm "$PAM_VENDOR_DIR/kde"; install_login_check >/dev/null
check "original gone: wrapper goes"  no      "$([[ -e $PAM_DIR/kde ]] && echo yes || echo no)"
remove_login_check >/dev/null
check "uninstall removes wrappers"   ""      "$(diff -r "$T/before-vendor" "$PAM_DIR")"

rm "$PAM_DIR"/* "$PAM_VENDOR_DIR"/*
check "no login screen known: says so" "warn: No supported login screen found: a child with no time left is locked after logging in" "$(install_login_check)"

[[ $failures -eq 0 ]] && echo "all passed" || { echo "$failures failed"; exit 1; }
