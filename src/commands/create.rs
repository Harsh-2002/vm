use crate::cloudinit::{NetworkCfg, Seed};
use crate::cmd::{run as cmd_run, run_inherit};
use crate::config::{Config, NetworkMode};
use crate::error::{Error, Result};
use crate::qemu::{validate_bridge_name, Vm, VmConfig};
use crate::util::{hash_password, parse_size_mb, require_name, require_username};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

#[derive(Debug)]
pub struct Args {
    pub name: String,
    pub distro: Option<String>,
    pub cpus: Option<u32>,
    pub memory_gb: Option<u32>,
    pub disk_gb: Option<u32>,
    pub user: Option<String>,
    pub password: Option<String>,
    pub no_autostart: bool,
    /// `Some(true)` forces nested virt on, `Some(false)` forces off,
    /// `None` falls back to `cfg.defaults.nested`.
    pub nested: Option<bool>,
    /// Run `package_update` + `package_upgrade` on first boot.
    pub upgrade: bool,
    /// Persistent swap file size, e.g. `"2G"`, `"512M"`.
    pub swap: Option<String>,
    /// Static IPv4 in CIDR form (e.g. `"10.1.1.50/24"`). None = DHCP.
    pub ip: Option<String>,
    /// IPv4 default gateway. Required when `ip` is set.
    pub gateway: Option<String>,
    /// Network mode override (defaults to config network.mode, or bridge when
    /// `bridge` is supplied).
    pub network: Option<NetworkMode>,
    /// Per-VM bridge override for bridge mode.
    pub bridge: Option<String>,
}

pub fn run(cfg: &Config, a: Args) -> Result<()> {
    let vm = Vm::new(cfg);
    let name = a.name;
    require_name(&name)?;
    let _name_lock = vm.lock_operation(&name, "create")?;
    vm.require_absent(&name)?;

    let distro = a.distro.unwrap_or_else(|| cfg.defaults.distro.clone());
    let cpus = a.cpus.unwrap_or(cfg.defaults.cpus);
    let ram_gb = a.memory_gb.unwrap_or(cfg.defaults.memory_gb);
    let disk_gb = a.disk_gb.unwrap_or(cfg.defaults.disk_gb);

    // Username and password are NEVER defaulted.
    let user = a.user.ok_or_else(|| {
        Error::User(
            "--user is required. Pass -u <name> (or set the VM's login user in \
             the TUI Create form)."
                .into(),
        )
    })?;
    require_username(&user)?;

    let pw_plain = a.password.ok_or_else(|| {
        Error::User(
            "--password is required. Pass -p <password> (or set it in the TUI \
             Create form). vm intentionally has no default password."
                .into(),
        )
    })?;
    let pw_hash = hash_password(&pw_plain)?;

    if cpus == 0 || ram_gb == 0 || disk_gb == 0 {
        return Err(Error::User("cpus, memory, and disk must all be > 0".into()));
    }

    let swap_mb: Option<u64> = match a.swap.as_deref() {
        Some(s) => Some(parse_size_mb(s)?),
        None => None,
    };

    let network_mode = match (a.network, a.bridge.as_deref()) {
        (Some(NetworkMode::Bridge), _) => NetworkMode::Bridge,
        (Some(other), Some(_)) => {
            return Err(Error::User(format!(
                "--bridge only applies to bridge networking (got --network {other})."
            )));
        }
        (Some(mode), None) => mode,
        (None, Some(_)) => NetworkMode::Bridge,
        (None, None) => cfg.network.mode,
    };
    if network_mode == NetworkMode::Bridge {
        let bridge = a
            .bridge
            .as_deref()
            .filter(|b| !b.trim().is_empty())
            .unwrap_or(&cfg.network.bridge)
            .trim()
            .to_string();
        validate_bridge_name(&bridge)?;
        if !Path::new(&format!("/sys/class/net/{bridge}/bridge")).is_dir() {
            return Err(Error::User(format!(
                "network bridge '{bridge}' not found on this host. Create it, set network.bridge in config.yml, or use `--network user` (NAT, no bridge required)."
            )));
        }
    }
    if network_mode != NetworkMode::Bridge && (a.ip.is_some() || a.gateway.is_some()) {
        return Err(Error::User(format!(
            "--ip/--gateway require bridge networking (got network mode '{network_mode}'). Switch with `--network bridge --bridge <name>` or drop the static IP flags."
        )));
    }

    let netcfg_owned: Option<(String, String, Vec<String>)> =
        match (a.ip.as_deref(), a.gateway.as_deref()) {
            (Some(ip), Some(gw)) => {
                if !ip.contains('/') {
                    return Err(Error::User(format!(
                        "--ip '{ip}' must be in CIDR form (e.g. 10.1.1.50/24)."
                    )));
                }
                validate_ipv4_cidr(ip)?;
                validate_ipv4(gw, "gateway")?;
                let dns: Vec<String> = if cfg.network.dns.is_empty() {
                    vec!["1.1.1.1".into(), "8.8.8.8".into()]
                } else {
                    cfg.network.dns.clone()
                };
                for server in &dns {
                    validate_ipv4(server, "DNS server")?;
                }
                Some((ip.to_string(), gw.to_string(), dns))
            }
            (Some(_), None) => {
                return Err(Error::User(
                "--gateway is required when --ip is given (vm refuses to guess a default route)."
                    .into(),
            ));
            }
            (None, Some(_)) => {
                return Err(Error::User(
                    "--gateway without --ip has no effect. Drop the flag or also pass --ip <CIDR>."
                        .into(),
                ));
            }
            (None, None) => None,
        };

    let d = cfg.distro(&distro)?;
    let uefi = d.uefi || crate::arch::is_arm();
    cfg.ensure_dirs()?;

    let base = cfg.image_path(&distro)?;
    if !base.exists() {
        println!("Unable to find image '{distro}' locally, pulling...");
        crate::commands::pull::pull_one(cfg, &distro)?;
    }

    let paths = vm.paths(&name);
    let mut cleanup = CreateGuard {
        disk: paths.disk.clone(),
        seed_iso: paths.seed_iso.clone(),
        ci_dir: paths.ci_dir.clone(),
        armed: true,
    };
    let static_ip = netcfg_owned
        .as_ref()
        .filter(|_| network_mode == NetworkMode::Bridge)
        .map(|(ip, _, _)| ip.split('/').next().unwrap_or(ip).to_string());

    println!("Generating cloud-init seed...");
    let netcfg = netcfg_owned.as_ref().map(|(ip, gw, dns)| NetworkCfg {
        ip_cidr: ip.as_str(),
        gateway: gw.as_str(),
        dns: dns.as_slice(),
    });
    let seed = Seed {
        vm_name: &name,
        login_user: &user,
        login_shell: &d.shell,
        password_hash: &pw_hash,
        ssh_keys: &cfg.ssh_keys,
        grub_timeout: cfg.defaults.grub_timeout,
        motd: if cfg.motd.enable {
            Some(&cfg.motd)
        } else {
            None
        },
        upgrade: a.upgrade,
        swap_mb,
        network: netcfg,
    };
    seed.build(&paths.ci_dir, &paths.seed_iso)?;

    // Self-contained disk: convert the base image into a full qcow2 copy.
    // There is deliberately no backing file.
    let (image_name, _) = d.variant_for(crate::arch::host())?;
    println!("Creating {disk_gb}G self-contained disk from {image_name}...");
    let img_bin = vm.qemu_img_bin();
    run_inherit(
        &img_bin,
        [
            "convert",
            "-p",
            "-O",
            "qcow2",
            base.to_str().unwrap_or_default(),
            paths.disk.to_str().unwrap_or_default(),
        ],
    )?;
    cmd_run(
        &img_bin,
        [
            "resize",
            "-q",
            paths.disk.to_str().unwrap_or_default(),
            &format!("{disk_gb}G"),
        ],
    )?;
    let _ = fs::set_permissions(&paths.disk, fs::Permissions::from_mode(0o600));
    let _ = fs::set_permissions(&paths.seed_iso, fs::Permissions::from_mode(0o600));

    let nested = a.nested.unwrap_or(cfg.defaults.nested);
    let mut vmcfg = VmConfig::new(
        cfg,
        &name,
        &distro,
        cpus,
        ram_gb,
        disk_gb,
        nested,
        uefi,
        Some(user.clone()),
        static_ip,
    );
    vmcfg.network_mode = network_mode;
    vmcfg.bridge = if network_mode == NetworkMode::Bridge {
        a.bridge.clone()
    } else {
        None
    };
    vmcfg.autostart = !a.no_autostart && cfg.defaults.autostart;
    vm.save_config(&vmcfg)?;

    println!("Defining and starting VM...");
    vm.start(&name)?;
    cleanup.armed = false;
    if vmcfg.autostart {
        vm.enable_autostart(&name)?;
    }

    use crate::style as s;
    println!();
    println!("{} {}", s::ok("✓"), s::ok(format!("VM '{name}' created")));
    println!(
        "  {} {distro}   {} {cpus}   {} {ram_gb}G   {} {disk_gb}G   {} {user}   {} {network_mode}",
        s::label("distro"),
        s::label("cpus"),
        s::label("ram"),
        s::label("disk"),
        s::label("user"),
        s::label("network"),
    );
    if !nested {
        println!(
            "  {} {}",
            s::label("nested virtualization:"),
            s::warn("disabled")
        );
    }
    println!();
    println!(
        "  {} {name}        {}",
        s::cmd("vm ip"),
        s::dim("# address (wait ~30s for boot)")
    );
    println!(
        "  {} {name}   {}",
        s::cmd("vm ssh-cmd"),
        s::dim("# ssh command")
    );
    Ok(())
}

struct CreateGuard {
    disk: std::path::PathBuf,
    seed_iso: std::path::PathBuf,
    ci_dir: std::path::PathBuf,
    armed: bool,
}

impl Drop for CreateGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.disk);
            let _ = fs::remove_file(&self.seed_iso);
            let _ = fs::remove_dir_all(&self.ci_dir);
        }
    }
}

fn validate_ipv4(ip: &str, label: &str) -> Result<()> {
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() != 4
        || parts.iter().any(|p| {
            p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) || p.parse::<u8>().is_err()
        })
    {
        return Err(Error::User(format!("invalid IPv4 {label} '{ip}'.")));
    }
    Ok(())
}

fn validate_ipv4_cidr(value: &str) -> Result<()> {
    let Some((ip, prefix)) = value.split_once('/') else {
        return Err(Error::User(format!("invalid CIDR '{value}'.")));
    };
    validate_ipv4(ip, "address")?;
    let prefix_num: u8 = prefix
        .parse()
        .map_err(|_| Error::User(format!("invalid CIDR prefix in '{value}'.")))?;
    if !(1..=32).contains(&prefix_num) {
        return Err(Error::User(format!(
            "invalid CIDR prefix in '{value}' (expected 1-32)."
        )));
    }
    Ok(())
}
