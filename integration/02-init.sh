#!/usr/bin/env bash
# 02-init.sh - vm init creates config, prepares directories, distros are listed.

set -euo pipefail
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

require_root
require_vm

# Bare `vm init` opens the TUI wizard (interactive); the test harness
# uses --yes for the silent path.
if [ -f /etc/vm/config.yml ]; then
    pass "config already exists at /etc/vm/config.yml (leaving it)"
else
    vm init --yes >/dev/null 2>&1
    if [ -f /etc/vm/config.yml ]; then
        pass "config written to /etc/vm/config.yml"
    else
        fail "vm init --yes did not create /etc/vm/config.yml"
    fi
fi

# Distros should print the baked-in set (arm64 has 9: Arch is x86_64-only).
n="$(vm distros | tail -n +2 | wc -l)"
if [ "$n" -ge 9 ]; then
    pass "distros listed (>=9 entries: $n)"
else
    fail "expected >=9 distros, got $n"
fi

# Data dirs created.
for d in /var/lib/vm/images /var/lib/vm/vms /var/lib/vm/cloudinit /run/vm; do
    if [ -d "$d" ]; then pass "data dir present: $d"
    else fail "missing data dir: $d"
    fi
done
