#!/usr/bin/env bash
# 04-create-alpine.sh - UEFI path. Alpine cloud image requires UEFI.

set -euo pipefail
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

require_root
require_vm
require_kvm

have_ovmf=0
for d in /usr/share/OVMF /usr/share/edk2 /usr/share/qemu/firmware /usr/share/AAVMF; do
    [ -e "$d" ] && have_ovmf=1
done
[ $have_ovmf -eq 1 ] || skip "no OVMF/edk2 firmware found; install 'ovmf'"

NAME="vmtest-04-alpine"
USER_NAME="vmtest"
PASS="vmtest-pass-123"
cleanup_on_exit "$NAME"
nuke "$NAME"

vm pull alpine:3.25 >/dev/null 2>&1 || true
vm run "$NAME" alpine:3.25 -u "$USER_NAME" -p "$PASS" -c 1 -m 1 -s 8 --no-autostart >/dev/null

if vm ls | grep -q "$NAME"; then pass "alpine VM listed"
else fail "alpine VM missing from ls"
fi

note "waiting for SSH (up to 180s, UEFI boot is slower)..."
sshline="$(wait_for_ssh "$NAME" 180)" \
    || fail "alpine UEFI VM never reached SSH - check vm inspect $NAME"
pass "alpine UEFI VM booted ($sshline)"

if [ -f /var/lib/vm/cloudinit/"$NAME"/nvram.fd ]; then
    pass "UEFI NVRAM provisioned"
else
    fail "expected per-VM nvram.fd but found none"
fi

vm rm "$NAME" -f >/dev/null
if vm ls | grep -q "$NAME"; then
    fail "alpine VM still defined after rm (NVRAM cleanup bug)"
else
    pass "alpine UEFI VM cleanly deleted (NVRAM included)"
fi
