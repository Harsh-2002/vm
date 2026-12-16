//! `vm doctor` - check host dependencies and optionally install them.

use crate::cmd::{have, run_inherit};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::util::{self, prompt_bool};
use std::fs;

/// Every external program vm depends on, plus what package provides it
/// on each distro family.
#[derive(Debug, Clone, Copy)]
pub struct Dep {
    pub binary: &'static str,
    pub why: &'static str,
    pub packages: Packages,
}

#[derive(Debug, Clone, Copy)]
pub struct Packages {
    pub apt: &'static str,    // debian, ubuntu
    pub dnf: &'static str,    // fedora, rocky, alma, rhel
    pub apk: &'static str,    // alpine
    pub pacman: &'static str, // arch
}

/// Arch-independent dependencies. The arch-dependent QEMU binary is
/// appended at runtime in [`deps_for_host`].
pub const DEPS_BASE: &[Dep] = &[Dep {
    binary: "qemu-img",
    why: "create, convert, and resize per-VM qcow2 disks",
    packages: Packages {
        apt: "qemu-utils",
        dnf: "qemu-img",
        apk: "qemu-img",
        pacman: "qemu-img",
    },
}];

/// Per-arch QEMU emulator dep, picked from [`crate::arch::host()`].
/// Firmware packages are included here so fresh installs support UEFI VMs
/// (Alpine on amd64, all arm64 guests).
const QEMU_X86_64: Dep = Dep {
    binary: "qemu-system-x86_64",
    why: "the actual VM emulator (KVM acceleration on amd64)",
    packages: Packages {
        apt: "qemu-system-x86 ovmf",
        dnf: "qemu-system-x86 edk2-ovmf",
        apk: "qemu-system-x86_64 ovmf",
        pacman: "qemu-system-x86 edk2-ovmf",
    },
};

const QEMU_AARCH64: Dep = Dep {
    binary: "qemu-system-aarch64",
    why: "the actual VM emulator (KVM acceleration on arm64)",
    packages: Packages {
        apt: "qemu-system-arm qemu-efi-aarch64",
        dnf: "qemu-system-aarch64 edk2-aarch64",
        apk: "qemu-system-aarch64 edk2-aarch64",
        pacman: "qemu-system-aarch64 edk2-aarch64",
    },
};

/// All deps the running host needs, including the right qemu emulator.
pub fn deps_for_host() -> Vec<Dep> {
    let qemu = if crate::arch::is_arm() {
        QEMU_AARCH64
    } else {
        QEMU_X86_64
    };
    let mut out: Vec<Dep> = DEPS_BASE.to_vec();
    out.push(qemu);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Debian, // debian, ubuntu, mint, ...
    Fedora, // fedora, rocky, alma, rhel, centos
    Alpine,
    Arch,
    Unknown,
}

impl Family {
    pub fn from_os_release() -> Self {
        let raw = match fs::read_to_string("/etc/os-release") {
            Ok(s) => s,
            Err(_) => return Family::Unknown,
        };
        let mut id = String::new();
        let mut id_like = String::new();
        for line in raw.lines() {
            if let Some(v) = line.strip_prefix("ID=") {
                id = v.trim_matches('"').to_ascii_lowercase();
            } else if let Some(v) = line.strip_prefix("ID_LIKE=") {
                id_like = v.trim_matches('"').to_ascii_lowercase();
            }
        }
        let blob = format!("{id} {id_like}");
        if blob.contains("debian") || blob.contains("ubuntu") {
            Family::Debian
        } else if blob.contains("fedora")
            || blob.contains("rhel")
            || blob.contains("rocky")
            || blob.contains("centos")
        {
            Family::Fedora
        } else if blob.contains("alpine") {
            Family::Alpine
        } else if blob.contains("arch") {
            Family::Arch
        } else {
            Family::Unknown
        }
    }

    pub fn install_cmd(&self) -> Option<&'static str> {
        match self {
            Family::Debian => Some("apt-get install -y"),
            Family::Fedora => Some("dnf install -y"),
            Family::Alpine => Some("apk add"),
            Family::Arch => Some("pacman -S --noconfirm"),
            Family::Unknown => None,
        }
    }

    pub fn packages<'a>(&self, p: &'a Packages) -> &'a str {
        match self {
            Family::Debian => p.apt,
            Family::Fedora => p.dnf,
            Family::Alpine => p.apk,
            Family::Arch => p.pacman,
            Family::Unknown => p.apt,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Family::Debian => "Debian/Ubuntu",
            Family::Fedora => "Fedora/RHEL/Rocky/Alma",
            Family::Alpine => "Alpine",
            Family::Arch => "Arch",
            Family::Unknown => "unknown distro",
        }
    }
}

fn kvm_available() -> bool {
    let path = std::path::Path::new("/dev/kvm");
    if !path.exists() {
        return false;
    }
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .is_ok()
}

fn firmware_package(family: Family) -> Option<&'static str> {
    let arm = crate::arch::is_arm();
    match family {
        Family::Debian => Some(if arm { "qemu-efi-aarch64" } else { "ovmf" }),
        Family::Fedora | Family::Arch => Some(if arm { "edk2-aarch64" } else { "edk2-ovmf" }),
        Family::Alpine => Some(if arm { "edk2-aarch64" } else { "ovmf" }),
        Family::Unknown => None,
    }
}

fn binary_present(cfg: &Config, dep: &Dep) -> bool {
    if dep.binary.starts_with("qemu-system") {
        if let Some(bin) = &cfg.qemu.system_bin {
            return have(bin.to_string_lossy().as_ref());
        }
    }
    if dep.binary == "qemu-img" {
        if let Some(bin) = &cfg.qemu.img_bin {
            return have(bin.to_string_lossy().as_ref());
        }
    }
    have(dep.binary)
}

pub fn run_doctor(cfg: &Config, install: bool, assume_yes: bool) -> Result<()> {
    use crate::style as s;
    let family = Family::from_os_release();
    println!(
        "{} {}  ({} host)",
        s::label("Host:"),
        family.name(),
        crate::arch::host()
    );
    println!();

    // 1. Binary presence check (arch-aware, honoring configured QEMU paths)
    let deps = deps_for_host();
    println!("{}", s::label("Dependencies:"));
    let mut missing: Vec<Dep> = Vec::new();
    for d in &deps {
        let present = binary_present(cfg, d);
        if present {
            println!("  {} {:<22} {}", s::ok("✓"), d.binary, s::dim(d.why));
        } else {
            println!("  {} {:<22} {}", s::err("✗"), d.binary, s::dim(d.why));
            missing.push(*d);
        }
    }

    // 2. KVM access + UEFI firmware
    println!();
    println!("{}", s::label("Virtualization:"));
    let kvm_ok = kvm_available();
    if kvm_ok {
        println!("  {} /dev/kvm accessible", s::ok("✓"));
    } else if std::path::Path::new("/dev/kvm").exists() {
        println!(
            "  {} /dev/kvm exists but is not accessible (add user to kvm group or run as root)",
            s::err("✗")
        );
    } else {
        println!(
            "  {} /dev/kvm missing — enable hardware virtualization in BIOS and load kvm",
            s::err("✗")
        );
    }
    let firmware_ok = crate::qemu::firmware_paths_available(cfg);
    if firmware_ok {
        println!("  {} UEFI firmware found", s::ok("✓"));
    } else {
        println!(
            "  {} UEFI firmware not found (needed for Alpine/arm64 guests)",
            s::err("✗")
        );
    }

    // 2b. Network mode diagnostics
    println!();
    println!("{}", s::label("Network:"));
    match cfg.network.mode {
        crate::config::NetworkMode::User => {
            println!(
                "  {} mode user — QEMU user-mode NAT; no bridge required for new VMs",
                s::ok("✓")
            );
        }
        crate::config::NetworkMode::None => {
            println!(
                "  {} mode none — new VMs get no network device",
                s::dim("·")
            );
        }
        crate::config::NetworkMode::Bridge => {
            let bridge = cfg.network.bridge.as_str();
            if std::path::Path::new(&format!("/sys/class/net/{bridge}/bridge")).is_dir() {
                println!("  {} mode bridge — bridge '{bridge}' exists", s::ok("✓"));
            } else {
                println!(
                    "  {} mode bridge — bridge '{}' not found (use --network user or create the bridge)",
                    s::warn("!"),
                    bridge
                );
            }
        }
    }

    // 3. Root check (informational for diagnostics; required for mutations)
    println!();
    if util::is_root() {
        println!("  {} running as root", s::ok("✓"));
    } else {
        println!(
            "  {} vm must be run as root for VM operations",
            s::warn("!")
        );
    }

    if missing.is_empty() && kvm_ok && firmware_ok {
        println!();
        println!("{}", s::ok("All required host capabilities are available."));
        print_examples();
        return Ok(());
    }

    // 4. Install hint or actual install
    let mut pkgs: Vec<&str> = Vec::new();
    if missing.is_empty() && firmware_ok {
        // Only KVM is missing; package installation cannot fix host firmware/BIOS.
        return Err(Error::User(
            "KVM is not available (/dev/kvm missing or inaccessible); enable virtualization/KVM access first."
                .into(),
        ));
    }
    if !missing.is_empty() {
        println!();
        println!("{} {} package(s).", s::warn("Missing"), missing.len());
    } else if !firmware_ok {
        println!();
        println!("{} UEFI firmware package(s).", s::warn("Missing"));
    }

    let install_cmd = match family.install_cmd() {
        Some(c) => c,
        None => {
            println!("Unknown distro - install these yourself:");
            for d in &missing {
                println!(
                    "  {}: provided by package similar to '{}'",
                    d.binary, d.packages.apt
                );
            }
            if !firmware_ok {
                println!(
                    "  UEFI firmware: install ovmf (x86_64) or qemu-efi-aarch64/edk2-aarch64 (arm64)"
                );
            }
            return Err(Error::User("dependencies missing; see above".into()));
        }
    };

    for d in &missing {
        for p in family.packages(&d.packages).split_whitespace() {
            if !pkgs.contains(&p) {
                pkgs.push(p);
            }
        }
    }
    if !firmware_ok {
        if let Some(pkg) = firmware_package(family) {
            if !pkgs.contains(&pkg) {
                pkgs.push(pkg);
            }
        }
    }
    if pkgs.is_empty() {
        return Err(Error::User(
            "configured QEMU binary/firmware not found; fix config paths or PATH".into(),
        ));
    }
    let full = format!("{install_cmd} {}", pkgs.join(" "));

    if !install {
        use crate::style as s;
        println!();
        println!("{}", s::label("Run this to install missing pieces:"));
        println!("  {}", s::cmd(&full));
        println!();
        println!("Or let vm do it: {}", s::cmd("vm doctor --install"));
        return Err(Error::User("host prerequisites missing".into()));
    }

    if !util::is_root() {
        return Err(Error::User("--install requires root".into()));
    }
    println!();
    println!("About to run:");
    println!("  {full}");
    if !assume_yes && !prompt_bool("Proceed?", false) {
        return Err(Error::User("aborted".into()));
    }

    if family == Family::Debian {
        let _ = run_inherit("apt-get", ["update"]);
    }

    let mut parts = install_cmd.split_whitespace();
    let prog = parts
        .next()
        .ok_or_else(|| Error::User(format!("invalid install command: '{install_cmd}'")))?;
    let cmd_args: Vec<&str> = parts.collect();
    let mut final_args: Vec<&str> = cmd_args;
    for p in &pkgs {
        final_args.push(p);
    }

    run_inherit(prog, final_args)?;

    println!();
    println!("Re-running checks...");
    run_doctor(cfg, false, assume_yes)
}

fn print_examples() {
    use crate::style as s;
    println!();
    println!("{}", s::label("Next:"));
    println!("  {}    {}", s::cmd("vm"), s::dim("# opens the TUI"));
    println!(
        "  {} <vm> <distro> -u <user> -p <pw>   {}",
        s::cmd("vm run"),
        s::dim("# create a VM")
    );
    println!(
        "  {} <vm> --browser                    {}",
        s::cmd("vm vnc"),
        s::dim("# console in a browser")
    );
    println!(
        "  {}                                  {}",
        s::cmd("vm --help"),
        s::dim("# every command")
    );
}
