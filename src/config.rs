use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_CONFIG_PATH: &str = "/etc/vm/config.yml";

/// Top-level config. Every field has a default, so the entire file is optional.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub paths: Paths,
    pub network: Network,
    pub defaults: Defaults,
    pub vnc: Vnc,
    pub tui: Tui,
    pub motd: Motd,
    pub qemu: Qemu,
    pub ssh_keys: Vec<String>,
    /// Distro registry. Key = "name:version" (docker-style).
    /// Empty = use the baked-in defaults.
    pub distros: BTreeMap<String, Distro>,
    /// Config file this was loaded from (not part of the YAML schema).
    #[serde(skip)]
    pub source_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Paths {
    pub images: PathBuf,
    pub vms: PathBuf,
    pub cloudinit: PathBuf,
    /// Runtime sockets / pidfiles, e.g. `<run>/<vm>.qmp`.
    pub run: PathBuf,
}

/// Advanced QEMU configuration. All fields are optional; defaults discover
/// QEMU on PATH and use KVM acceleration.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Qemu {
    /// Override the `qemu-system-*` binary path.
    pub system_bin: Option<PathBuf>,
    /// Override the `qemu-img` binary path.
    pub img_bin: Option<PathBuf>,
    /// `kvm` (default) or `tcg` (software emulation; mainly for testing).
    pub accel: String,
    /// Override the UEFI code firmware file for this host architecture.
    pub firmware_code: Option<PathBuf>,
    /// Override the UEFI vars template file copied per VM.
    pub firmware_vars: Option<PathBuf>,
}

/// How a VM's virtio NIC is connected to the host/network.
///
/// - `user`: QEMU user-mode (SLIRP) NAT. Needs no bridge or host network
///   configuration; guests get outbound internet and SSH is forwarded to a
///   loopback port on the host.
/// - `bridge`: attach to an existing Linux bridge for a real LAN address.
/// - `none`: no network device at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    #[default]
    User,
    Bridge,
    None,
}

impl NetworkMode {
    pub const ALL: [NetworkMode; 3] = [Self::User, Self::Bridge, Self::None];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Bridge => "bridge",
            Self::None => "none",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "user" => Ok(Self::User),
            "bridge" => Ok(Self::Bridge),
            "none" => Ok(Self::None),
            other => Err(Error::User(format!(
                "unknown network mode '{other}'. Use one of: user, bridge, none."
            ))),
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::User => Self::Bridge,
            Self::Bridge => Self::None,
            Self::None => Self::User,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::User => Self::None,
            Self::Bridge => Self::User,
            Self::None => Self::Bridge,
        }
    }
}

impl fmt::Display for NetworkMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Network {
    /// Default network mode for new VMs.
    pub mode: NetworkMode,
    /// Linux bridge used when mode is `bridge`.
    pub bridge: String,
    /// Upstream DNS resolvers used for new VMs with a static IP
    /// (`vm run --ip ...`). Empty = vm falls back to 1.1.1.1 + 8.8.8.8
    /// at create time so a static VM is never DNS-broken from boot.
    pub dns: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Defaults {
    pub distro: String,
    pub cpus: u32,
    pub memory_gb: u32,
    pub disk_gb: u32,
    pub autostart: bool,
    pub grub_timeout: Option<u32>,
    /// Default for nested virtualization in new VMs. `true` means guests
    /// see vmx/svm via `--cpu host-passthrough` and can themselves run
    /// KVM. `false` switches to `host-model,-vmx,-svm`. Overridable per
    /// VM via `vm run --no-nested`.
    pub nested: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Vnc {
    /// "127.0.0.1" (default) or "0.0.0.0" to expose on LAN.
    pub bind: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Tui {
    /// Theme name. `"mocha"` (dark, default) or `"latte"` (light).
    pub theme: String,
}

/// MOTD installation knob.
///
/// When `enable = true` (the default), `vm` drops a small POSIX shell
/// script into `/etc/profile.d/vm-motd.sh` via the cloud-init seed,
/// and the first-boot script silences the distro's default banners
/// (`/etc/update-motd.d/*`, `/etc/motd`).
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Motd {
    pub enable: bool,
    /// `"auto"` (respects NO_COLOR + TTY), `"always"`, or `"never"`.
    pub color: String,
    /// Optional palette override. Values are ANSI escape sequences
    /// WITHOUT the leading `\033` (e.g. `"[0;36m"` for cyan). Any
    /// subset of fields may be set; unset fields fall back to the
    /// baked-in defaults (16-colour ANSI).
    pub colors: MotdColors,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct MotdColors {
    /// Field labels (`IP:`, `Uptime:`, …).
    pub label: String,
    /// Bold attribute used for the hostname banner.
    pub bold: String,
    /// CPU / RAM colour when below 60%.
    pub ok: String,
    /// CPU / RAM colour when 60–79%.
    pub warn: String,
    /// CPU / RAM colour when ≥ 80%.
    pub crit: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Distro {
    /// Login shell. Default /bin/bash; Alpine uses /bin/sh.
    #[serde(default = "default_shell")]
    pub shell: String,
    /// UEFI required on x86? On aarch64 UEFI is mandatory regardless.
    #[serde(default)]
    pub uefi: bool,
    /// Per-architecture variants. Keys are `uname -m` values:
    /// `"x86_64"`, `"aarch64"`. Built-ins populate both.
    pub arch: BTreeMap<String, DistroVariant>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DistroVariant {
    pub image: String,
    pub url: String,
}

impl Distro {
    /// Resolve `(image, url)` for the given host arch (`uname -m` value).
    pub fn variant_for(&self, host_arch: &str) -> Result<(&str, &str)> {
        let v = self.arch.get(host_arch).ok_or_else(|| {
            Error::User(format!(
                "distro has no variant for arch '{host_arch}'. Add an `arch.{host_arch}` entry under distros.<name> in config.yml."
            ))
        })?;
        Ok((&v.image, &v.url))
    }
}

fn default_shell() -> String {
    "/bin/bash".into()
}

// --- defaults baked into the binary -----------------------------------------

impl Default for Paths {
    fn default() -> Self {
        Self {
            images: "/var/lib/vm/images".into(),
            vms: "/var/lib/vm/vms".into(),
            cloudinit: "/var/lib/vm/cloudinit".into(),
            run: "/run/vm".into(),
        }
    }
}

impl Default for Network {
    fn default() -> Self {
        Self {
            mode: NetworkMode::User,
            bridge: "br0".into(),
            dns: vec![],
        }
    }
}

impl Default for Defaults {
    fn default() -> Self {
        // Numeric defaults are fine. Username + password are intentionally
        // NOT defaulted anywhere — every `vm run` requires `-u` and `-p`.
        Self {
            distro: "debian:13".into(),
            cpus: 2,
            memory_gb: 4,
            disk_gb: 50,
            autostart: true,
            grub_timeout: Some(0),
            nested: true,
        }
    }
}

impl Default for Vnc {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1".into(),
        }
    }
}

impl Default for Qemu {
    fn default() -> Self {
        Self {
            system_bin: None,
            img_bin: None,
            accel: "kvm".into(),
            firmware_code: None,
            firmware_vars: None,
        }
    }
}

impl Default for Tui {
    fn default() -> Self {
        Self {
            theme: "mocha".into(),
        }
    }
}

impl Default for Motd {
    fn default() -> Self {
        Self {
            enable: true,
            color: "auto".into(),
            colors: MotdColors::default(),
        }
    }
}

impl Default for MotdColors {
    fn default() -> Self {
        // ANSI escapes WITHOUT the leading \033, matching the form the
        // shell script expects. 16-colour ANSI for portability.
        Self {
            label: "[0;36m".into(), // cyan
            bold: "[1m".into(),
            ok: "[0;32m".into(),   // green
            warn: "[1;33m".into(), // yellow
            crit: "[0;31m".into(), // red
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            paths: Paths::default(),
            network: Network::default(),
            defaults: Defaults::default(),
            vnc: Vnc::default(),
            tui: Tui::default(),
            motd: Motd::default(),
            qemu: Qemu::default(),
            ssh_keys: vec![],
            distros: builtin_distros(),
            source_path: None,
        }
    }
}

/// Ten current cloud distros, on stable/release URLs where upstream offers
/// them. Every vm-created VM disk is a full copy, so a later image update
/// never changes an existing VM.
///
/// Each distro carries both amd64 (`x86_64`) and arm64 (`aarch64`)
/// variants. `pull::pull_one` and `create::run` look the right one up
/// via `crate::arch::host()`.
pub fn builtin_distros() -> BTreeMap<String, Distro> {
    let mut m = BTreeMap::new();

    m.insert("ubuntu:24.04".into(), Distro {
        shell: "/bin/bash".into(),
        uefi: false,
        arch: variants(&[
            ("x86_64", "ubuntu-24.04-amd64.qcow2",
             "https://cloud-images.ubuntu.com/releases/noble/release/ubuntu-24.04-server-cloudimg-amd64.img"),
            ("aarch64", "ubuntu-24.04-arm64.qcow2",
             "https://cloud-images.ubuntu.com/releases/noble/release/ubuntu-24.04-server-cloudimg-arm64.img"),
        ]),
    });

    m.insert("ubuntu:26.04".into(), Distro {
        shell: "/bin/bash".into(),
        uefi: false,
        arch: variants(&[
            ("x86_64", "ubuntu-26.04-amd64.qcow2",
             "https://cloud-images.ubuntu.com/releases/26.04/release/ubuntu-26.04-server-cloudimg-amd64.img"),
            ("aarch64", "ubuntu-26.04-arm64.qcow2",
             "https://cloud-images.ubuntu.com/releases/26.04/release/ubuntu-26.04-server-cloudimg-arm64.img"),
        ]),
    });

    m.insert("debian:13".into(), Distro {
        shell: "/bin/bash".into(),
        uefi: false,
        arch: variants(&[
            ("x86_64", "debian-13-amd64.qcow2",
             "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2"),
            ("aarch64", "debian-13-arm64.qcow2",
             "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-arm64.qcow2"),
        ]),
    });

    m.insert("fedora:45".into(), Distro {
        shell: "/bin/bash".into(),
        uefi: false,
        arch: variants(&[
            ("x86_64", "fedora-45-amd64.qcow2",
             "https://download.fedoraproject.org/pub/fedora/linux/releases/45/Cloud/x86_64/images/Fedora-Cloud-Base-Generic-45-1.4.x86_64.qcow2"),
            ("aarch64", "fedora-45-arm64.qcow2",
             "https://download.fedoraproject.org/pub/fedora/linux/releases/45/Cloud/aarch64/images/Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2"),
        ]),
    });

    m.insert("alpine:3.25".into(), Distro {
        shell: "/bin/sh".into(),
        uefi: true,
        arch: variants(&[
            ("x86_64", "alpine-3.25-amd64.qcow2",
             "https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/cloud/alpine-3.25.0-x86_64-cloudinit-r0.qcow2"),
            ("aarch64", "alpine-3.25-arm64.qcow2",
             "https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/cloud/alpine-3.25.0-aarch64-cloudinit-r0.qcow2"),
        ]),
    });

    m.insert("rocky:10".into(), Distro {
        shell: "/bin/bash".into(),
        uefi: false,
        arch: variants(&[
            ("x86_64", "rocky-10-amd64.qcow2",
             "https://download.rockylinux.org/pub/rocky/10/images/x86_64/Rocky-10-GenericCloud-Base.latest.x86_64.qcow2"),
            ("aarch64", "rocky-10-arm64.qcow2",
             "https://download.rockylinux.org/pub/rocky/10/images/aarch64/Rocky-10-GenericCloud-Base.latest.aarch64.qcow2"),
        ]),
    });

    m.insert("almalinux:10".into(), Distro {
        shell: "/bin/bash".into(),
        uefi: false,
        arch: variants(&[
            ("x86_64", "almalinux-10-amd64.qcow2",
             "https://repo.almalinux.org/almalinux/10/cloud/x86_64/images/AlmaLinux-10-GenericCloud-latest.x86_64.qcow2"),
            ("aarch64", "almalinux-10-arm64.qcow2",
             "https://repo.almalinux.org/almalinux/10/cloud/aarch64/images/AlmaLinux-10-GenericCloud-latest.aarch64.qcow2"),
        ]),
    });

    m.insert("opensuse:16.1".into(), Distro {
        shell: "/bin/bash".into(),
        uefi: false,
        arch: variants(&[
            ("x86_64", "opensuse-16.1-amd64.qcow2",
             "https://download.opensuse.org/distribution/leap/16.1/appliances/Leap-16.1-Minimal-VM.x86_64-Cloud.qcow2"),
            ("aarch64", "opensuse-16.1-arm64.qcow2",
             "https://download.opensuse.org/distribution/leap/16.1/appliances/Leap-16.1-Minimal-VM.aarch64-Cloud.qcow2"),
        ]),
    });

    m.insert("centos-stream:10".into(), Distro {
        shell: "/bin/bash".into(),
        uefi: false,
        arch: variants(&[
            ("x86_64", "centos-stream-10-amd64.qcow2",
             "https://cloud.centos.org/centos/10-stream/x86_64/images/CentOS-Stream-GenericCloud-10-latest.x86_64.qcow2"),
            ("aarch64", "centos-stream-10-arm64.qcow2",
             "https://cloud.centos.org/centos/10-stream/aarch64/images/CentOS-Stream-GenericCloud-10-latest.aarch64.qcow2"),
        ]),
    });

    // Arch ships only an x86_64 cloud image upstream and uses a rolling
    // "latest" URL because it has no pinned cloud point releases.
    m.insert(
        "arch".into(),
        Distro {
            shell: "/bin/bash".into(),
            uefi: false,
            arch: variants(&[(
                "x86_64",
                "arch-amd64.qcow2",
                "https://geo.mirror.pkgbuild.com/images/latest/Arch-Linux-x86_64-cloudimg.qcow2",
            )]),
        },
    );

    m
}

fn variants(rows: &[(&str, &str, &str)]) -> BTreeMap<String, DistroVariant> {
    rows.iter()
        .map(|(arch, img, url)| {
            (
                (*arch).to_string(),
                DistroVariant {
                    image: (*img).to_string(),
                    url: (*url).to_string(),
                },
            )
        })
        .collect()
}

// --- loader -----------------------------------------------------------------

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let p = path.unwrap_or_else(|| Path::new(DEFAULT_CONFIG_PATH));
        let mut cfg = if p.exists() {
            let raw = fs::read_to_string(p)?;
            let doc: serde_yaml::Value = serde_yaml::from_str(&raw)?;
            let has_distros = doc
                .as_mapping()
                .is_some_and(|m| m.contains_key(serde_yaml::Value::String("distros".into())));
            let mut parsed: Config = serde_yaml::from_value(doc)?;
            // User entries add to / override the baked-in registry; defining
            // one custom distro must not make all built-ins disappear.
            if has_distros {
                let user = std::mem::take(&mut parsed.distros);
                let mut merged = builtin_distros();
                merged.extend(user);
                parsed.distros = merged;
            }
            parsed
        } else {
            Config::default()
        };
        if cfg.distros.is_empty() {
            cfg.distros = builtin_distros();
        }
        cfg.source_path = Some(p.to_path_buf());
        Ok(cfg)
    }

    /// Resolve `<images>/<filename>` for a given distro key, picking the
    /// variant that matches this host's architecture.
    pub fn image_path(&self, distro: &str) -> Result<PathBuf> {
        let d = self.distros.get(distro).ok_or_else(|| {
            Error::User(format!(
                "unknown distro '{distro}'. Run `vm distros` to list available."
            ))
        })?;
        let (image, _) = d.variant_for(crate::arch::host())?;
        Ok(self.paths.images.join(image))
    }

    /// Same idea for the download URL.
    pub fn image_url(&self, distro: &str) -> Result<String> {
        let d = self.distros.get(distro).ok_or_else(|| {
            Error::User(format!(
                "unknown distro '{distro}'. Run `vm distros` to list available."
            ))
        })?;
        let (_, url) = d.variant_for(crate::arch::host())?;
        Ok(url.to_string())
    }

    /// Per-VM disk file `<vms>/<name>.qcow2`.
    pub fn vm_disk(&self, name: &str) -> PathBuf {
        self.paths.vms.join(format!("{name}.qcow2"))
    }

    /// Per-VM cloud-init seed ISO `<cloudinit>/<name>.iso`.
    pub fn vm_seed_iso(&self, name: &str) -> PathBuf {
        self.paths.cloudinit.join(format!("{name}.iso"))
    }

    /// Per-VM cloud-init working directory `<cloudinit>/<name>/`.
    pub fn vm_ci_dir(&self, name: &str) -> PathBuf {
        self.paths.cloudinit.join(name)
    }

    pub fn distro(&self, key: &str) -> Result<&Distro> {
        self.distros.get(key).ok_or_else(|| {
            Error::User(format!(
                "unknown distro '{key}'. Run `vm distros` to list available."
            ))
        })
    }

    /// Ensure /var/lib/vm/{images,vms,cloudinit} and the runtime dir exist.
    /// Managed directories are kept private (0700) because VM disks and
    /// cloud-init seeds contain credentials.
    pub fn ensure_dirs(&self) -> Result<()> {
        for p in [
            &self.paths.images,
            &self.paths.vms,
            &self.paths.cloudinit,
            &self.paths.run,
        ] {
            crate::util::ensure_private_dir(p)?;
        }
        Ok(())
    }
}

/// Render the bootstrap config that `vm init` writes if none exists.
pub fn sample_yaml() -> &'static str {
    include_str!("config.sample.yml")
}
