# CLAUDE.md

Companion document for AI assistants and contributors. `README.md` is user
documentation; `ARCHITECTURE.md` describes the design. This file records the
non-obvious rules and constraints.

---

## 1. What vm is

A single-host KVM/QEMU VM manager (CLI + TUI) in Rust. It controls
`qemu-system-*` directly via QMP and qemu-guest-agent; it does **not** use
libvirt, virt-install, genisoimage, or an external tar binary. No daemon.

The critical invariant from the project's history remains: **every VM disk is
a full self-contained qcow2 copy; never create a backing file.** Two early VMs
were nearly lost when a shared base image was overwritten under thin overlays.

---

## 2. Hard rules

1. **No backing files** in `qemu-img convert`/create paths. Import must reject
   images with a backing file. Tests guard this.
2. **Do not reintroduce libvirt.** VM metadata lives in
   `<cloudinit>/<name>/vm.json`; QEMU is launched directly; state comes from
   QMP. `virsh`/`virt-install` must not appear in runtime requirements.
3. **No daemon and no async runtime.** vm exits after start; QEMU is the
   running process. QMP/QGA clients are synchronous blocking Unix-socket code.
4. **Shell out only where unavoidable** (`qemu-img`, `hostname`/`date` for
   metadata). ISO creation, tar archiving, HTTP download, password hashing, and
   QMP/QGA all stay in Rust. Keep command wrappers in `src/cmd.rs`.
5. **No per-distro branches.** Distro data lives in `config.rs::builtin_distros()`.
   Cross-distro guest behavior is feature-detected in the first-boot script.
6. **Secrets are private.** Managed dirs are `0700`; seed files, metadata,
   disks, sockets/pidfiles, exports, and config files are `0600`. Use
   `util::ensure_private_dir` / `write_private_file` / `write_private_atomic`.
7. **Safe destructive error paths.** Stop/restart guards around offline
   clone/export; never remove a live overlay unless block-commit + pivot
   succeeded and `query-block` verified the active disk (or QMP confirmed the
   snapshot command failed while the VM is still on its base disk). Live
   overlays are hidden `.vm-overlay-<name>.qcow2` files (collision-free with
   VM disks) and `recover_overlay` merges leftovers before
   start/clone/export/snapshots.
   Locking: `Vm::lock_operation` is a reentrant per-thread `flock(2)` lock
   whose file is never unlinked (stale-lock deletion race removed). All
   mutating VM operations (create/clone/import/delete/start/stop/kill/restart,
   snapshots, live snapshot/commit, resize, config update, autostart, cleanup)
   take it; clone takes source+destination locks in name order; cleanup skips
   locked names. `start` also takes `.start.lock` while choosing VNC/SSH ports
   and launching QEMU. `pull_one` takes a per-image lock and writes a unique
   temp file before atomic rename. `util::write_file_atomic` uses unique
   `create_new` temp files. `destroy`/start-timeout kill use pidfd (with
   cmdline re-verification) to avoid signaling a reused PID.
8. **Strict schema, no legacy compatibility.** Distro entries use only the
   per-arch `arch` map (`#[serde(deny_unknown_fields)]` rejects the old flat
   `image`/`url` form); `VmConfig` requires `network_mode`/`ssh_port` fields
   (old metadata without them is rejected); import requires `vm.json`.
   Do not add legacy migration shims or old-name fallbacks.
9. **Snapshot names are validated** before interpolation into QMP/HMP
   commands (`[A-Za-z0-9._-]` only). VM names/usernames are validated by
   `util.rs` before use in paths, YAML, or QEMU args. Running snapshots are
   explicitly refused for UEFI VMs (writable pflash cannot be saved by QEMU);
   stopped/disk-only snapshots remain supported.
10. **Never chmod arbitrary parents.** `ensure_private_dir` is only for
    vm-owned data/runtime dirs; file writes must not change `/etc`,
    `/etc/systemd/system`, `/tmp`, or other existing parent permissions.
    Systemd units use `write_system_file` (0644) with atomic symlink
    replacement and `stop --wait` for ExecStop.
11. **Networking modes.** `network.mode` defaults to `user` (QEMU user-mode
    NAT, no bridge required; SSH hostfwd to 127.0.0.1 port saved in
    `VmConfig.ssh_port`); `bridge` uses an existing Linux bridge and is the
    only mode allowing `--ip`/`--gateway`; `none` gives `-nic none`. Bridge
    ACL updates are locked + atomic. Per-VM overrides are stored in `vm.json`
    (`network_mode`, `bridge`).

---

## 3. Module map

```
src/main.rs        CLI dispatch; root check (completions + doctor exempt)
src/lib.rs         module re-exports for tests
src/arch.rs        uname normalization, qemu-system binary name
src/config.rs      YAML config, built-in distros + user overlay, paths
src/cloudinit.rs   cloud-config, firstboot script, MOTD, seed files/ISO
src/cmd.rs         run / run_inherit / run_tty / exec / require
src/error.rs       Error: User, Command, Io, Yaml, Toml
src/style.rs       CLI colors (NO_COLOR/TTY)
src/util.rs        validation, password hash, private file/dir helpers
src/qemu/mod.rs     Vm: VmConfig, state, launch, lifecycle, VNC, IP, snapshots,
                   live external snapshot/commit helpers
src/qemu/qmp.rs     QMP JSON-line client (greeting, capabilities, commands)
src/qemu/qga.rs     guest-agent sync/commands, IPv4 extraction
src/qemu/iso9660.rs ISO9660 + Rock Ridge writer for cidata seed
src/commands/*     one file per CLI command group
src/tui/*          ratatui UI: mod/app/events/forms/refresh/theme/ui/onboard
tests/*            pure unit tests (no hypervisor required)
integration/*      manual host smoke tests (KVM + QEMU required)
```

Key APIs in `vm`:

- `Vm::new(&Config)`, `paths(name)`, `load_config/save_config/list_configs`
- `require_defined/require_absent/require_running/is_running/domains`
- `start/shutdown/reboot/destroy/stop_and_wait`
- `qmp(name, cmd, args, timeout)`, `qga(name)`, `human_monitor`
- `ipv4`, `vnc_endpoint`, `dominfo`
- `snapshot_list/create/revert/delete`
- `create_external_snapshot`, `commit_overlay`

---

## 4. Runtime details to preserve

- QEMU disk drive uses `id=disk0`; block jobs/query-block look up device
  `disk0`. If you change the launch args, update `DISK_ID` and block helpers.
- Runtime files: `<run>/<name>.{qmp,qga,serial,pid,lock}` plus `.start.lock`;
  `paths.run` defaults to `/run/vm`. QMP is `-qmp unix:...,server=on,wait=off`;
  QGA/serial use `-chardev socket,...,server=on,wait=off`.
- `pid_is_ours` verifies `/proc/<pid>/cmdline` is a `qemu-system-*` process
  whose args include exact `guest=<name>`; do not weaken this to a substring
  match or bare pidfile check.
- Bridge helper: QEMU's `-netdev bridge` invokes `qemu-bridge-helper`, which
  reads `/etc/qemu/bridge.conf` even as root. `start` ensures
  `allow <bridge>` is present via a locked atomic update. Keep this or startup
  on fresh hosts breaks.
- User-mode networking uses `-netdev user,id=net0,hostfwd=tcp:127.0.0.1:<port>-:22`;
  `vm ssh-cmd`/`ssh`/`exec` resolve that endpoint automatically. `vm ip` may
  return the informational guest address `10.0.2.15` in user mode.
- `start` waits for QMP handshake before returning and cleans runtime files
  on launch failure.
- `Vm::commit_overlay` starts `block-commit` with a unique job-id, polls
  `query-block-jobs` until `ready`, sends `block-job-complete`, waits until
  gone, then verifies `query-block`'s active filename equals the base disk.
  Never delete the overlay before that verification.
- Snapshots: running VMs use HMP `savevm`/`loadvm`/`delvm`; stopped VMs use
  `qemu-img snapshot`. `human_monitor_checked` treats HMP "Error:" text as an
  error (human-monitor-command itself returns text with QMP success).
- Import extracts only allowlisted regular top-level files from tar (GNU
  sparse regular entries emitted by `tar::Builder` for qcow2 disks are
  allowed and expanded; directories/symlinks/`..` remain rejected). It
  requires `disk_sha256` unless `--skip-verify`; do not silently skip missing
  hashes. `disk_virtual_size_gb` retries `qemu-img info -U` when a running
  QEMU holds the image lock (needed by live clone and TUI resize).
- Autostart uses a generated systemd unit `vm-<name>.service` when systemd is
  running; no vm daemon. Skip unit writes when `/run/systemd/system` is absent.

---

## 5. Tests and checks

Run before handing back:

```sh
cargo fmt
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```

- Unit tests live in `tests/` (external to `src/`) and must not require KVM,
  QEMU, libvirt, network, or root. Use fake Unix sockets for QMP/QGA clients
  (see `tests/qemu_qmp_tests.rs`) and temp dirs for metadata/permission tests.
- `integration/` scripts are manual, real-host smoke tests. Keep them in sync
  with CLI changes (explicit `-u`/`-p`, YAML config, QEMU logs not libvirt).
- For clean-host testing, use a disposable microsandbox (not the host): install
  `qemu-system-x86 qemu-utils ovmf`, use a config with `qemu.accel: tcg` when
  nested KVM is unavailable, and test create/start/ls/VNC/snapshot/kill/
  export/import/clone. Default `network.mode: user` needs no bridge; create a
  dummy bridge only when testing bridge mode. Remove the sandbox afterward.
- `vm pull --all --force` updates every base image; existing VM disks are
  full copies and stay untouched.

---

## 6. Build / release

- Local: `cargo build --release`.
- Static musl binaries per arch are built by CI/release workflows; CI runs
  clippy/tests and cross-compile checks.
- Release policy: **one active GitHub Release**, CalVer `YYYY.M.D`; release
  workflow deletes prior releases/tags and attaches `vm-linux-amd64-static.zip`
  and `vm-linux-arm64-static.zip`. `install.sh` downloads from
  `releases/latest/download/...`.
- Keep dependencies lean; do not add `anyhow`, `tokio`, or a web UI. Keep
  error handling in `error.rs` / `commands`. No daemon, no plugins.
