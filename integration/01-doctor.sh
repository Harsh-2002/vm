#!/usr/bin/env bash
# 01-doctor.sh - host dependency check must pass with everything installed.

set -euo pipefail
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

require_root
require_vm

# vm doctor returns 0 only when all deps present.
if vm doctor >/dev/null 2>&1; then
    pass "vm doctor reports no missing dependencies"
else
    note "vm doctor output:"
    vm doctor || true
    fail "vm doctor reports missing deps - install them (or run 'vm doctor --install') before continuing"
fi

if [ -x /dev/kvm ] || [ -e /dev/kvm ]; then
    pass "/dev/kvm present"
else
    fail "/dev/kvm missing"
fi

if command -v qemu-system-x86_64 >/dev/null 2>&1 || command -v qemu-system-aarch64 >/dev/null 2>&1; then
    pass "QEMU system emulator reachable"
else
    fail "qemu-system-* not found"
fi
