#!/usr/bin/env bash
# 06-credentials.sh - create requires explicit -u/-p and persists them.

set -euo pipefail
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

require_root
require_vm
require_kvm

NAME="vmtest-06-cred"
cleanup_on_exit "$NAME"
nuke "$NAME"

vm pull debian:13 >/dev/null 2>&1 || true

if out="$(vm run "$NAME" debian:13 -c 1 -m 1 -s 8 --no-autostart 2>&1)"; then
    fail "vm run without -u/-p unexpectedly succeeded"
else
    echo "$out" | grep -q -- "--user is required" \
        || fail "missing-user error not shown: $out"
    pass "create refuses missing -u/-p"
fi

if out="$(vm run "$NAME" debian:13 -u vmtest -c 1 -m 1 -s 8 --no-autostart 2>&1)"; then
    fail "vm run without -p unexpectedly succeeded"
else
    echo "$out" | grep -q -- "--password is required" \
        || fail "missing-password error not shown: $out"
    pass "create refuses missing password"
fi

vm run "$NAME" debian:13 -u vmtest -p vmtest-pass-123 -c 1 -m 1 -s 8 --no-autostart >/dev/null
recorded="$(tr -d '[:space:]' < /var/lib/vm/cloudinit/"$NAME"/.vmuser 2>/dev/null || true)"
if [ "$recorded" = "vmtest" ]; then
    pass ".vmuser sidecar matches explicit user"
else
    fail ".vmuser mismatch (sidecar=$recorded)"
fi
