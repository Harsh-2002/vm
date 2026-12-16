#!/usr/bin/env bash
# 03-create-debian.sh - full create + boot + ssh + rm on debian:13 (BIOS path).

set -euo pipefail
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

require_root
require_vm
require_kvm

NAME="vmtest-03-debian"
USER_NAME="vmtest"
PASS="vmtest-pass-123"
cleanup_on_exit "$NAME"
nuke "$NAME"

vm pull debian:13 >/dev/null 2>&1 || true
vm run "$NAME" debian:13 -u "$USER_NAME" -p "$PASS" -c 1 -m 1 -s 8 --no-autostart >/dev/null

if vm ls | grep -q "$NAME"; then pass "VM '$NAME' is listed"
else fail "VM not listed"
fi

note "waiting for SSH (up to 180s)..."
sshline="$(wait_for_ssh "$NAME" 180)" || fail "VM never reached SSH"
pass "VM booted and SSH reachable via: $sshline"

if echo "$sshline" | grep -qE "^ssh (-p [0-9]+ )?${USER_NAME}@"; then
    pass "ssh-cmd prints a usable ssh command"
else
    fail "ssh-cmd output unexpected: $sshline"
fi

vm rm "$NAME" -f >/dev/null
if vm ls | grep -q "$NAME"; then fail "VM still listed after rm"
else pass "VM cleanly deleted"
fi

if [ -f /var/lib/vm/vms/"$NAME".qcow2 ]; then fail "qcow2 disk left behind"
else pass "disk file removed"
fi
