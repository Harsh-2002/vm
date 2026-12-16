# vm

Thin, opinionated KVM/QEMU CLI + TUI for a single host. No daemon.
Self-contained VM disks (no qcow2 overlay corruption).

- Direct QEMU control over QMP — **no libvirt, virt-install, genisoimage, or external tar**
- Keyboard-driven terminal UI · in-browser VNC console · auto-pulls base images
- Pure-Rust cloud-init NoCloud ISO generation
- Snapshots, clone, export/import, cleanup, onboarding wizard
- Multiple network modes: zero-setup user-mode NAT (default), LAN bridge, or none
- 10 current cloud distros built in — amd64 + arm64 where upstream ships both
- A single static binary per arch

## Requirements

Only standard QEMU host pieces:

- Linux with KVM (`/dev/kvm`)
- `qemu-system-x86_64` on amd64, or `qemu-system-aarch64` on arm64
- `qemu-img` (part of QEMU tooling)
- UEFI firmware (`ovmf` on amd64, `qemu-efi-aarch64`/AAVMF on arm64) for
  UEFI guests such as Alpine and all arm64 guests
- **No Linux bridge is required by default.** New VMs use QEMU user-mode
  networking (`user`), which needs no host network setup. Create a Linux
  bridge only if you want LAN-attached guests (`bridge` mode).

`vm doctor` checks these and can install the packages for your distro
(`vm doctor --install`). Guest IP lookup uses `qemu-guest-agent`, which
cloud-init installs inside new VMs; static IPs are supported in bridge mode.

## Install

```
curl -fsSL https://raw.githubusercontent.com/Harsh-2002/vm/main/install.sh | sudo sh
```

Installs the latest static binary to `/usr/local/bin/vm`, ensures QEMU
dependencies via `vm doctor --install --yes`, and sets up shell completions.
HTTPS image downloads are handled by the binary itself.

## Use

```
sudo vm                                # opens the TUI (or onboarding on first run)
sudo vm run web01 debian:13 -u me -p 'change-this'
sudo vm ip web01
sudo vm ssh-cmd web01
sudo vm stop web01 --wait              # graceful stop, confirm it exited
sudo vm vnc web01 --browser            # opens a noVNC bridge + QR for mobile
sudo vm snap create web01 before-upgrade
sudo vm clone web01 web02
sudo vm export web01 backup/web01.vm.tar --stop
sudo vm rm web01
```

Username and password are required at create time; vm intentionally has no
default for either. CPU / RAM / disk default to 2 / 4 GB / 50 GB and can be
overridden with `-c` / `-m` / `-s`.

## Networking

Each VM has a network mode; the default comes from `network.mode` in
`/etc/vm/config.yml` and is **`user`** out of the box. Override per VM with
`--network MODE` (and `--bridge NAME` for bridge mode) or in the TUI Create
form's Network field.

| Mode | What it does | Host setup | SSH / IP |
|---|---|---|---|
| `user` (default) | QEMU user-mode (SLIRP) NAT | None | Outbound internet/NAT; `vm ssh-cmd` prints `ssh -p <port> user@127.0.0.1` (guest sees `10.0.2.15`) |
| `bridge` | Guest NIC attached to an existing Linux bridge for a real LAN address | Create a bridge (e.g. `br0`) and configure it on the host; `vm` only adds `allow <bridge>` to `/etc/qemu/bridge.conf` | DHCP by default; static IP with `--ip 10.1.1.50/24 --gateway 10.1.1.1`. `vm ssh-cmd` prints `ssh user@<lan-ip>` |
| `none` | No network device | None | Isolated guest |

```
# Zero-setup NAT (default):
sudo vm run web01 debian:13 -u me -p 'secret'
sudo vm ssh-cmd web01

# LAN via an existing bridge, DHCP:
sudo vm run lan01 debian:13 -u me -p 'secret' --network bridge --bridge br0

# LAN via bridge with a static address:
sudo vm run lan02 debian:13 -u me -p 'secret' \
  --network bridge --bridge br0 --ip 10.1.1.50/24 --gateway 10.1.1.1
```

User mode needs no bridge even on hosts whose IP is assigned directly to a
physical interface; static `--ip`/`--gateway` is rejected outside bridge mode.
Cloning copies the source VM's network mode (and bridge override unless
overridden with `--network`/`--bridge`); importing preserves the tarball's
mode unless overridden.

## Images and updates

Base images are downloaded atomically with a lock per image, so concurrent
pulls/creates cannot corrupt each other; existing VMs are unaffected because
every VM disk is a full copy.

```
sudo vm images                 # list downloaded base images
sudo vm pull debian:13         # download or update one distro image
sudo vm pull --all             # download all missing images for this arch
sudo vm pull --all --force     # re-download/update every image
```

Built-in distro URLs point at current releases (see table below). After a
distro release bump or whenever you want the newest build, run
`sudo vm pull --all --force` (or `vm pull <distro>`) and create new VMs;
existing VMs keep their disks.

## Supported distros

Every entry below ships with amd64 **and** arm64 cloud-init NoCloud images
(except Arch, which is x86_64-only upstream). Firmware is shown for amd64; on
arm64 QEMU `virt` always boots via UEFI.

| Distro | Key | Firmware |
|---|---|---|
| Ubuntu 24.04 LTS | `ubuntu:24.04` | BIOS |
| Ubuntu 26.04 LTS | `ubuntu:26.04` | BIOS |
| Debian 13 | `debian:13` | BIOS |
| Fedora 45 | `fedora:45` | BIOS |
| Alpine 3.25 | `alpine:3.25` | UEFI |
| Rocky Linux 10 | `rocky:10` | BIOS |
| AlmaLinux 10 | `almalinux:10` | BIOS |
| openSUSE Leap 16.1 | `opensuse:16.1` | BIOS |
| CentOS Stream 10 | `centos-stream:10` | BIOS |
| Arch Linux | `arch` | BIOS |

Exact image URLs live in `src/config.rs::builtin_distros()`. Want another
distro? Add a `distros: { "your:key": { ... } }` entry with per-arch variants
to `/etc/vm/config.yml` — custom entries merge with the baked-in set.

## Files and configuration

Configuration defaults to `/etc/vm/config.yml` (all keys optional; see
`src/config.sample.yml`). Managed data lives under `/var/lib/vm`:

- `images/` — downloaded base images
- `vms/<name>.qcow2` — full-copy VM disks
- `cloudinit/<name>/` — cloud-init seed files + `vm.json` metadata + UEFI NVRAM
- `cloudinit/<name>.iso` — generated NoCloud seed ISO
- `/run/vm/` — per-VM QMP, guest-agent, serial sockets, pidfiles and locks

Managed data/runtime directories (`/var/lib/vm`, `/run/vm`) are kept `0700`;
disks, seeds, metadata, sockets/pidfiles, and exported tarballs are `0600`.
`/etc/vm/config.yml` is `0600`. `vm doctor` and `vm completions` can run as
non-root; other commands require root for KVM, bridges, and managed storage.

`vm stop` sends a guest-agent poweroff when available (otherwise ACPI
powerdown) and returns immediately; use `vm stop --wait` to block until QEMU
exits (forcing power-off after timeout).

Notes: live `vm clone`/`vm export` require `qemu-guest-agent`; if a live
operation is interrupted, the next `vm start`/clone/export automatically
merges the leftover `.vm-overlay-<name>.qcow2` into the base disk. Running
snapshots are available for BIOS VMs; UEFI VMs support stopped/disk-only
snapshots (`vm stop <vm> && vm snap create ...`) because QEMU cannot snapshot
writable pflash NVRAM.

## Docs

- **`ARCHITECTURE.md`** — design, invariants, lifecycle, module map
- **`vm --help`** — every command + flag (clap-generated, always current)
- **`sudo vm doctor`** — check (and optionally install) host dependencies

## License

MIT.
