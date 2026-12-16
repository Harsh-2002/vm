# vm — architecture

## 1. Mission and non-goals

`vm` is a single-host KVM/QEMU VM manager for operators who want Docker-like
ergonomics without a management stack. It is a CLI + interactive TUI in one
static Rust binary.

**In scope:** create/start/stop/kill/restart, SSH/exec/console/VNC, snapshots,
clone, export/import, disk/cpu/ram changes, cleanup, image pulling/updating,
onboarding, cloud-init seed generation, and multiple network modes (user NAT,
bridge, none).

**Out of scope:** multi-host clustering, live migration, storage pools,
containers, web admin UI, a background vm daemon.

### Design change: direct QEMU, no libvirt

Earlier versions wrapped libvirt (`virsh`, `virt-install`) plus `genisoimage`.
The current implementation controls `qemu-system-*` directly:

- VM definition is vm's own per-VM `vm.json`.
- Control/status/snapshots/block jobs use **QMP** over a Unix socket.
- Guest IP, reboot/poweroff, filesystem freeze/thaw use **qemu-guest-agent**
  over a virtio-serial socket.
- Cloud-init NoCloud seed ISOs are written in-process (minimal ISO9660 + Rock
  Ridge).
- Export/import uses the Rust `tar` crate and a strict file allowlist.

Host dependencies are therefore only QEMU (`qemu-system-*`, `qemu-img`),
KVM, and UEFI firmware when needed. No libvirtd, Python/virt-install,
genisoimage, or external tar binary.

## 2. Hard invariants

1. **Every VM disk is a full copy.** `qemu-img convert` is used for creation
   and clone; import rejects any qcow2 with a backing file. No thin clones.
2. **vm metadata is the VM registry.** A VM is defined iff
   `<cloudinit>/<name>/vm.json` exists. `libvirt` is not present as a source
   of truth or fallback.
3. **No daemon.** `vm start` launches a detached QEMU process (`-daemonize`)
   and exits; QEMU itself is the long-running process. vm never stays running.
4. **No per-distro code branches.** Distro differences are data in
   `config.rs` (image, URL, shell, UEFI) and are feature-detected in the guest
   by the cloud-init first-boot script.
5. **Sensitive files are private.** Managed directories are `0700`; seed
   files, metadata, disks, runtime files, and export tarballs are `0600`.
6. **Safe state transitions.** Offline clone/export restart a source VM even
   on failure; live external-snapshot failures never delete an active overlay
   unless QMP confirms the VM is still on its base disk and the pivot
   succeeded. A hidden collision-free overlay (`.vm-overlay-<name>.qcow2`) is
   automatically merged into the base disk by `Vm::recover_overlay` on the
   next start/clone/export/snapshot. Mutating operations use a reentrant
   `flock(2)` per-VM lock (registered in-process, auto-released by the kernel
   if a process dies) plus a runtime start lock for VNC/SSH port allocation;
   lock files are never unlinked, eliminating stale-lock deletion races.
   Image pulls use a per-image flock and unique temp files; config/metadata
   writes use unique atomic temp files; PID signaling uses pidfd where
   available so a reused PID cannot be killed accidentally.

## 3. Module map

```
src/
├── main.rs          clap CLI dispatch, root check (completions/doctor exempt)
├── lib.rs           library surface for tests
├── arch.rs          host arch + QEMU binary selection
├── config.rs        YAML config, distro registry (built-ins + user overlay)
├── cloudinit.rs     cloud-config user-data, firstboot script, MOTD, seed ISO builder
├── cmd.rs           external process helpers (run / run_inherit / run_tty / exec)
├── error.rs         Error enum (User, Command, Io, Yaml, Toml)
├── style.rs         CLI colors (NO_COLOR/TTY aware)
├── util.rs          validation, password hashing, private file/dir helpers
├── motd.sh          embedded guest MOTD template
├── qemu/
│   ├── mod.rs       VmConfig, Vm API, QEMU argv, lifecycle, snapshots, live block jobs
│   ├── qmp.rs       QMP JSON-line client over Unix socket
│   ├── qga.rs       QEMU guest-agent client + IPv4 extraction
│   └── iso9660.rs   minimal ISO9660/Rock Ridge writer for cidata ISO
├── commands/
│   ├── create.rs    validate, pull base, seed ISO, full-copy disk, launch
│   ├── lifecycle.rs start/stop/restart/kill + batch --all
│   ├── delete.rs    force stop, remove metadata/disk/seed/runtime/autostart
│   ├── info.rs      ls/inspect/ip/ssh-cmd/ssh/exec
│   ├── console.rs   raw-terminal serial console over Unix socket
│   ├── vnc.rs       native VNC info + websockify/noVNC browser bridge
│   ├── snap.rs      internal snapshots (QMP savevm/loadvm/delvm or qemu-img)
│   ├── clone.rs     live QMP snapshot+commit or offline full copy
│   ├── export.rs    live/offline tar export, SHA-256 metadata, rotation
│   ├── import.rs    allowlisted tar extract, arch/hash/backing checks, restore
│   ├── cleanup.rs   orphan scan based on vm.json metadata (skips locked names)
│   ├── resources.rs metadata CPU/RAM updates, offline disk resize
│   ├── doctor.rs    QEMU/qemu-img/KVM/firmware checks + install hints
│   ├── init.rs      config sample + onboarding config YAML writer
│   ├── images.rs    distro/image listings + JSON
│   ├── pull.rs      atomic HTTPS image download (ureq + rustls)
│   └── completions.rs
└── tui/             ratatui TUI (pure state/render + background refresh worker + onboarding)
```

## 4. Per-VM files and runtime state

```
/var/lib/vm/
  images/<base-image>.qcow2
  vms/<name>.qcow2                 full-copy VM disk
  cloudinit/<name>/
    vm.json                        VmConfig (name, uuid, distro, cpus, ram, disk, uefi, mac, network_mode, ssh_port, ...)
    user-data / meta-data          cloud-init source files (0600)
    network-config                 optional static networking
    .vmuser                        login user sidecar
    nvram.fd                       per-VM UEFI vars (only UEFI VMs)
  cloudinit/<name>.iso             NoCloud cidata ISO (0600)

/run/vm/                          dir 0700
  <name>.qmp                       QMP Unix socket (server=on,wait=off)
  <name>.qga                       guest-agent chardev socket
  <name>.serial                    serial console socket
  <name>.pid                       QEMU pidfile
  <name>.lock                      per-VM flock lock (persistent, mode 0600)
  .start.lock, image locks         runtime port/launch and image-pull locks
```

VM state = QMP `query-status` (`running`, `paused`, `crashed`); if QMP does
not answer, a live pidfile process whose `/proc/<pid>/cmdline` is our
`qemu-system-* ... guest=<name>` is treated as running, otherwise `shut off`.
Stale sockets/pidfiles are cleaned before launch.

## 5. QEMU launch

`qemu::Vm::start` launches QEMU with:

- `-name guest=<name>`, `-accel kvm` (config override `tcg` for tests),
  `-cpu host` (or `host,-vmx,-svm` when nested disabled), `-smp`, `-m`
- x86 BIOS default machine; x86 UEFI `-machine q35` + OVMF pflash code/vars;
  arm64 `-machine virt` + AAVMF/EDK2 pflash (QEMU's aarch64 binary is selected)
- disk: `-drive file=<disk>,if=virtio,format=qcow2,id=disk0`
- seed ISO: `-drive file=<seed>,media=cdrom,readonly=on,format=raw`
- network (`vm.network_mode`):
  - `user` (default): `-netdev user,id=net0,hostfwd=tcp:127.0.0.1:<ssh_port>-:22`
    + virtio-net with stored MAC. No host setup; SSH connects to
    `127.0.0.1:<ssh_port>`; guest DHCP/RPC uses 10.0.2.0/24. The host port
    (2222–2999) is chosen/validated at start under `.start.lock` and saved in
    metadata.
  - `bridge`: `-netdev bridge,id=net0,br=<bridge>` + virtio-net with stored
    MAC. `/etc/qemu/bridge.conf` is updated under a lock + atomic write to
    allow the bridge because QEMU's bridge helper requires it even as root.
    Static IP is supported only in this mode.
  - `none`: `-nic none`.
- qemu-guest-agent: virtio-serial chardev socket
- serial console: chardev socket
- VNC on the configured bind + first free port in 5900–5999
- QMP socket, `-pidfile`, `-daemonize`

`vm start` waits until the QMP handshake succeeds before returning; a failed
launch cleans runtime files.

## 6. Snapshots, live clone/export, import/export

- **Snapshots (`vm snap`)** use QEMU internal qcow2 snapshots:
  running VM -> QMP `human-monitor-command` `savevm`/`loadvm`/`delvm` around
  `info snapshots` (BIOS VMs; running UEFI snapshots are refused explicitly
  because QEMU cannot snapshot writable pflash NVRAM); stopped VM ->
  `qemu-img snapshot -c/-a/-d/-l`. Snapshot names are restricted to
  `[A-Za-z0-9._-]` before HMP interpolation. `--quiesce` freezes/thaws via
  guest agent (thaw failures are surfaced).
- **Live clone/export** use QMP `blockdev-snapshot-sync` (after QGA freeze),
  `qemu-img convert` of the frozen base, then QMP `block-commit` +
  `block-job-complete` to pivot back, verify via `query-block`, and remove the
  overlay. If commit fails, the overlay is left in place with a loud error.
- **Export** writes staged files into a private dir under `/run/vm`, hashes
  the disk (SHA-256), writes `vm-meta.toml` including distro/UEFI metadata,
  builds `.vm.tar` via the Rust tar crate to a sibling temp file, then
  atomically renames. Contents: `disk.qcow2`, `cloud-init.iso`, `.vmuser`,
  `vm.json`, seed source files, optional `nvram.fd`, `vm-meta.toml`.
- **Import** extracts only allowlisted regular top-level files (no symlinks,
  no `..`), verifies arch, requires `disk_sha256` unless `--skip-verify`,
  rejects backing files, rebuilds the cloud-init ISO (renaming hostname /
  instance-id when `--name` changes), restores metadata, and starts the VM.
  Export's tar builder emits GNU sparse entries for mostly-hole qcow2 files;
  import accepts sparse regular entries and expands holes transparently.
- **Clone** recovers the source's login user/password hash/shell from its
  sidecar + user-data, writes a fresh seed with new instance-id/hostname,
  copies the disk full, preserves nested-virt and network mode/bridge settings
  (overridable via `--network`/`--bridge`), and launches a new VM. Static IP
  configuration is dropped to avoid collisions. Both source and destination
  locks are acquired in name order.
- **Autostart** writes a `0644` systemd unit `vm-<name>.service` with
  `ExecStop=... stop --wait`, calls `systemctl daemon-reload` when systemd is
  active, and removes unit/symlink on delete. No vm daemon runs.

## 7. Cloud-init and distro registry

`cloudinit.rs` emits `#cloud-config` with the user + root SSH keys, SHA-512
crypt password hash, `package_update: true`, optional upgrade, NTP servers,
optional swap file, optional static network config, and a POSIX first-boot
script that sets GRUB timeout and enables qemu-guest-agent (systemd or
OpenRC). The embedded MOTD script is written to `/etc/profile.d/vm-motd.sh`
when `motd.enable` is true.

`config.rs::builtin_distros()` defines 10 current distros with per-arch
image/url variants (Ubuntu 24.04/26.04, Debian 13, Fedora 45, Alpine 3.25,
Rocky 10, AlmaLinux 10, openSUSE Leap 16.1, CentOS Stream 10, Arch). User
`distros:` entries overlay the built-ins rather than replacing them; distro
entries require the per-arch `arch` map (legacy flat `image`/`url` fields are
rejected). `vm pull <distro>` atomically updates one image and
`vm pull --all [--force]` pulls missing/all images under a per-image lock.

## 8. TUI

Ratatui split-pane UI in `src/tui/`:

- `mod.rs` owns terminal raw mode / alternate screen and suspend boundaries
  for child processes (console, browser VNC, create).
- `app.rs` holds pure state, optimistic pending states, inline forms, snapshot
  view, and refresh application.
- `refresh.rs` runs a 2s background worker using direct QMP queries (fast Unix
  socket calls, no per-tick process spawn); errors preserve existing rows.
- `events.rs` maps keys to actions; `ui.rs` renders; `forms.rs` is a minimal
  UTF-8-safe text input; `onboard.rs` is the first-run wizard.
- Sidebar scrolls to keep the selected VM visible; narrow terminals fall back
  to sidebar-only rendering.
- Create form exposes network mode (`user`/`bridge`/`none`), static IP/gateway
  (bridge only), autostart, nested virt, upgrade, and swap; form state is kept
  on validation/command errors. Onboarding selects the default network mode
  (default `user`; no bridge required) and only shows bridge selection in
  bridge mode. Background refreshes carry a generation number so stale
  snapshots cannot overwrite newer action results.

## 9. Testing

- `tests/`: pure unit tests (`cargo test`): config/YAML, cloud-init, ISO9660
  output, QMP/QGA clients against fake Unix sockets, snapshot parsers,
  export metadata, clone credential parsing, util/name/size/permissions,
  network argument generation, reentrant/threaded locking, concurrent atomic
  writes, cleanup lock skipping, TUI state/render tests.
- `integration/`: manual shell smoke tests against a real KVM/QEMU host
  (create/boot/SSH/delete, Alpine UEFI, self-contained disk, credentials,
  completions). Not run in CI.
- CI (`.github/workflows/build.yml`): clippy `-D warnings`, `cargo test`,
  static musl compile-check for amd64 and arm64.

## 10. Build and release

Local: `cargo build --release`.
Static musl builds cross-compiled per arch by CI/release workflows.
Release policy remains CalVer `YYYY.M.D` with exactly one active GitHub
Release (see `.github/workflows/release.yml` and `install.sh`).
