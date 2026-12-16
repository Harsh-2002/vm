#!/usr/bin/env bash
# 05-self-contained.sh - VM disks MUST NOT have a backing file.
#
# This is THE regression test. If this ever fails, the Dev/Hermes
# disaster can happen again.

set -euo pipefail
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

require_root
require_vm
require_kvm

NAME="vmtest-05-selfcontained"
cleanup_on_exit "$NAME"
nuke "$NAME"

vm pull debian:13 >/dev/null 2>&1 || true
vm run "$NAME" debian:13 -u vmtest -p vmtest-pass-123 -c 1 -m 1 -s 8 --no-autostart >/dev/null

disk="/var/lib/vm/vms/${NAME}.qcow2"
[ -f "$disk" ] || fail "disk file does not exist: $disk"

info="$(qemu-img info "$disk")"
note "$info"

if echo "$info" | grep -qi 'backing file'; then
    fail "VM disk has a backing file! Self-contained disks rule violated."
fi
pass "VM disk is self-contained (no backing file)"

if qemu-img check "$disk" >/dev/null 2>&1; then
    pass "qemu-img check passes"
else
    fail "qcow2 disk did not pass qemu-img check"
fi
