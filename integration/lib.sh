#!/usr/bin/env bash
# Shared helpers for vm integration tests.
# Source this from each test script: . "$(dirname "$0")/lib.sh"

set -euo pipefail

# --- output ---
RED=$'\033[0;31m'; GREEN=$'\033[0;32m'; YELLOW=$'\033[0;33m'; RESET=$'\033[0m'

pass() { printf '%sPASS:%s %s\n' "$GREEN" "$RESET" "$*"; }
fail() { printf '%sFAIL:%s %s\n' "$RED"   "$RESET" "$*" >&2; exit 1; }
skip() { printf '%sSKIP:%s %s\n' "$YELLOW" "$RESET" "$*" >&2; exit 77; }
note() { printf '       %s\n' "$*"; }

# Optional custom config for all integration tests (passed via --config).
if [ -n "${VM_CONFIG:-}" ]; then
    vm() { command vm --config "$VM_CONFIG" "$@"; }
fi

# --- preconditions ---

require_root() {
    [ "$(id -u)" -eq 0 ] || fail "must run as root"
}

require_vm() {
    command -v vm >/dev/null 2>&1 || fail "vm not in PATH; install it first"
}

require_kvm() {
    [ -e /dev/kvm ] || skip "no /dev/kvm; cannot run guests"
    [ -r /dev/kvm ] || skip "/dev/kvm not readable"
}

# --- VM lifecycle helpers ---

# Wait for a VM's IP to appear. 180s default.
wait_for_ip() {
    local name="$1" timeout="${2:-180}" t=0
    while [ $t -lt "$timeout" ]; do
        if vm ip "$name" >/dev/null 2>&1; then
            vm ip "$name" | head -1
            return 0
        fi
        sleep 5
        t=$((t + 5))
    done
    return 1
}

# Parse `vm ssh-cmd` output: `ssh [-p PORT] user@host`.
# Echoes `host port` or returns 1.
parse_ssh_cmd() {
    local line="$1" port=22 host="" tok
    local -a toks
    read -r -a toks <<< "$line"
    local i=0
    while [ $i -lt ${#toks[@]} ]; do
        tok="${toks[$i]}"
        if [ "$tok" = "-p" ] && [ $((i + 1)) -lt ${#toks[@]} ]; then
            port="${toks[$((i + 1))]}"
            i=$((i + 2))
            continue
        fi
        case "$tok" in
            *@*) host="${tok#*@}" ;;
        esac
        i=$((i + 1))
    done
    [ -n "$host" ] || return 1
    printf '%s %s\n' "$host" "$port"
}

# Wait until the SSH endpoint printed by `vm ssh-cmd` accepts TCP.
# Works for both user mode (127.0.0.1:<forward port>) and bridge mode (guest:22).
# Echoes the ssh-cmd line on success.
wait_for_ssh() {
    local name="$1" timeout="${2:-180}" t=0 line parsed host port
    while [ $t -lt "$timeout" ]; do
        if line="$(vm ssh-cmd "$name" 2>/dev/null)" && parsed="$(parse_ssh_cmd "$line")"; then
            read -r host port <<< "$parsed"
            if (echo > /dev/tcp/"$host"/"$port") >/dev/null 2>&1; then
                echo "$line"
                return 0
            fi
        fi
        sleep 3
        t=$((t + 3))
    done
    return 1
}

# Force-cleanup a VM, swallowing all errors. Idempotent.
nuke() {
    local name="$1"
    vm kill "$name" >/dev/null 2>&1 || true
    vm rm "$name" -f >/dev/null 2>&1 || true
}

# Register a VM for cleanup on script exit (success or failure).
cleanup_on_exit() {
    local name="$1"
    # shellcheck disable=SC2064
    trap "nuke '$name'" EXIT
}
