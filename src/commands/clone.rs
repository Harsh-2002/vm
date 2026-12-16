//! `vm clone <src> <dst>` — duplicate an existing VM.
//!
//! Modes mirror export:
//!   - **Live** (`--live`): QMP external snapshot (overlay), qemu-img convert
//!     the frozen base into the clone, then QMP block-commit to pivot the
//!     source back. Requires qemu-guest-agent.
//!   - **Stop** (`--stop`): stop source cleanly, copy offline, restart.
//!   - **Auto**: live when running with responsive agent, offline when stopped,
//!     error when running without agent.

use crate::cloudinit::{login_user_of, Seed};
use crate::cmd::{run as cmd_run, run_inherit};
use crate::config::{Config, NetworkMode};
use crate::error::{Error, Result};
use crate::qemu::{validate_bridge_name, Vm, VmConfig};
use crate::util::{require_name, require_username};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Live,
    Stop,
}

#[derive(Debug)]
pub struct Args {
    pub src: String,
    pub dst: String,
    pub mode: Mode,
    pub cpus: Option<u32>,
    pub memory_gb: Option<u32>,
    pub disk_gb: Option<u32>,
    pub no_autostart: bool,
    pub nested: Option<bool>,
    pub network: Option<NetworkMode>,
    pub bridge: Option<String>,
}

enum Resolved {
    Live,
    Offline,
}

pub fn run(cfg: &Config, a: Args) -> Result<()> {
    let vm = Vm::new(cfg);
    require_name(&a.src)?;
    require_name(&a.dst)?;
    if a.src == a.dst {
        return Err(Error::User(
            "source and destination VM names must differ.".into(),
        ));
    }
    // Non-blocking locks acquired in name order; a concurrent clone in the
    // opposite direction fails fast instead of deadlocking.
    let (first, second) = if a.src < a.dst {
        (&a.src, &a.dst)
    } else {
        (&a.dst, &a.src)
    };
    let _lock_first = vm.lock_operation(first, "clone")?;
    let _lock_second = vm.lock_operation(second, "clone")?;
    vm.require_defined(&a.src)?;
    vm.recover_overlay(&a.src)?;

    let src_vm = vm.load_config(&a.src)?;
    vm.require_absent(&a.dst)?;
    let dst_network_mode = match (a.network, a.bridge.as_deref()) {
        (Some(NetworkMode::Bridge), _) => NetworkMode::Bridge,
        (Some(other), Some(_)) => {
            return Err(Error::User(format!(
                "--bridge only applies to bridge networking (got --network {other})."
            )));
        }
        (Some(mode), None) => mode,
        (None, Some(_)) => NetworkMode::Bridge,
        (None, None) => src_vm.network_mode,
    };
    if dst_network_mode == NetworkMode::Bridge {
        let bridge = a
            .bridge
            .as_deref()
            .or(src_vm.bridge.as_deref())
            .filter(|b| !b.trim().is_empty())
            .unwrap_or(&cfg.network.bridge);
        validate_bridge_name(bridge)?;
    }
    let was_running = vm.is_running(&a.src);

    let resolved = match a.mode {
        Mode::Stop => Resolved::Offline,
        Mode::Live => {
            if !was_running {
                return Err(Error::User(format!(
                    "--live requires '{}' to be running. Start it first or drop --live.",
                    a.src
                )));
            }
            vm.require_guest_agent(&a.src)?;
            Resolved::Live
        }
        Mode::Auto => {
            if !was_running {
                Resolved::Offline
            } else if vm.guest_agent_alive(&a.src) {
                Resolved::Live
            } else {
                return Err(Error::User(format!(
                    "source '{src}' is running but qemu-guest-agent is not responsive.\n  \
                     - install/start qemu-guest-agent in the guest, then retry, or\n  \
                     - pass --stop to allow a brief downtime (stop + clone + restart), or\n  \
                     - stop it manually first: vm stop {src}",
                    src = a.src,
                )));
            }
        }
    };

    let src_paths = vm.paths(&a.src);
    let src_disk = src_paths.disk;
    if !src_disk.exists() {
        return Err(Error::User(format!(
            "source disk not found at {}. Was '{}' created by vm?",
            src_disk.display(),
            a.src,
        )));
    }
    let src_disk_gb = vm.disk_virtual_size_gb(&src_disk).ok_or_else(|| {
        Error::User(format!(
            "could not read source disk size at {}",
            src_disk.display()
        ))
    })?;
    let cpus = a.cpus.unwrap_or(src_vm.cpus);
    let ram_gb = a.memory_gb.unwrap_or(src_vm.memory_gb);
    let disk_gb = match a.disk_gb {
        Some(n) if n < src_disk_gb => {
            return Err(Error::User(format!(
                "--disk {n}G is smaller than source ({src_disk_gb}G). qcow2 can't \
                 safely shrink without in-guest cooperation."
            )));
        }
        Some(n) => n,
        None => src_disk_gb,
    };

    let user = login_user_of(cfg, &a.src).ok_or_else(|| {
        Error::User(format!(
            "no .vmuser sidecar for '{}' — clone needs the source's login user. \
             Was the source created by vm?",
            a.src
        ))
    })?;
    require_username(&user)?;

    let src_userdata = src_paths.ci_dir.join("user-data");
    if !src_userdata.exists() {
        return Err(Error::User(format!(
            "source user-data missing at {}. Cannot recover credentials for \
             clone; re-create '{}' instead.",
            src_userdata.display(),
            a.src,
        )));
    }
    let src_ud = fs::read_to_string(&src_userdata)?;
    let pw_hash = extract_passwd_hash(&src_ud).ok_or_else(|| {
        Error::User(format!(
            "could not find passwd hash in {}. Source's cloud-init seed is missing \
             the user's password hash.",
            src_userdata.display(),
        ))
    })?;
    let shell = extract_shell(&src_ud).unwrap_or_else(|| "/bin/bash".to_string());

    cfg.ensure_dirs()?;
    let dst_paths = vm.paths(&a.dst);
    let img_bin = vm.qemu_img_bin();
    use crate::style as s;
    let mode_label = match resolved {
        Resolved::Live => "live",
        Resolved::Offline => "offline",
    };
    println!(
        "{} cloning '{}' → '{}' ({src_disk_gb}G disk, {mode_label})",
        s::label("clone:"),
        a.src,
        a.dst
    );

    let mut restart_guard = RestartGuard {
        vm: &vm,
        name: a.src.clone(),
        armed: false,
    };

    match resolved {
        Resolved::Live => {
            let overlay = vm.paths(&a.src).overlay;
            vm.create_external_snapshot(&a.src, &overlay)?;
            let convert_res = run_inherit(
                &img_bin,
                [
                    "convert",
                    "-p",
                    "-O",
                    "qcow2",
                    src_disk.to_string_lossy().as_ref(),
                    dst_paths.disk.to_string_lossy().as_ref(),
                ],
            );
            let commit_res = vm.commit_overlay(&a.src, &src_disk, &overlay);
            match (convert_res, commit_res) {
                (Ok(()), Ok(())) => {}
                (Err(e), Ok(())) => {
                    let _ = fs::remove_file(&dst_paths.disk);
                    return Err(Error::User(format!(
                        "live clone: disk convert failed mid-snapshot ({e}); source was restored with block-commit. Rerun with --stop for a clean offline clone."
                    )));
                }
                (Ok(()), Err(e)) => {
                    return Err(Error::User(format!(
                        "live clone: clone disk was written at {}, but committing the source overlay {} failed: {e}\nThe source may still be running on the overlay. Do not delete it; recover before retrying.",
                        dst_paths.disk.display(),
                        overlay.display()
                    )));
                }
                (Err(e), Err(commit_err)) => {
                    return Err(Error::User(format!(
                        "live clone: disk convert failed ({e}) AND overlay commit failed ({commit_err}). Source '{}' may still be running on overlay {} — do not delete it.",
                        a.src,
                        overlay.display()
                    )));
                }
            }
        }
        Resolved::Offline => {
            if was_running {
                println!(
                    "{} stopping '{}' for clean clone...",
                    s::label("clone:"),
                    a.src
                );
                vm.stop_and_wait(&a.src, Duration::from_secs(60))?;
                restart_guard.armed = true;
            }
            vm.recover_overlay(&a.src)?;
            let convert_res = run_inherit(
                &img_bin,
                [
                    "convert",
                    "-p",
                    "-O",
                    "qcow2",
                    src_disk.to_string_lossy().as_ref(),
                    dst_paths.disk.to_string_lossy().as_ref(),
                ],
            );
            if let Err(e) = convert_res {
                let _ = fs::remove_file(&dst_paths.disk);
                // Drop guard restarts the source on return.
                return Err(e);
            }
            restart_guard.restart_now()?;
        }
    }

    let cleanup_dst = |paths: &crate::qemu::VmPaths| {
        let _ = fs::remove_file(&paths.disk);
        let _ = fs::remove_file(&paths.seed_iso);
        let _ = fs::remove_dir_all(&paths.ci_dir);
    };

    if disk_gb > src_disk_gb {
        if let Err(e) = cmd_run(
            &img_bin,
            [
                "resize",
                "-q",
                dst_paths.disk.to_string_lossy().as_ref(),
                &format!("{disk_gb}G"),
            ],
        ) {
            cleanup_dst(&dst_paths);
            return Err(e);
        }
    }
    let _ = fs::set_permissions(&dst_paths.disk, fs::Permissions::from_mode(0o600));

    println!(
        "{} generating cloud-init seed for '{}'...",
        s::label("clone:"),
        a.dst
    );
    let seed = Seed {
        vm_name: &a.dst,
        login_user: &user,
        login_shell: &shell,
        password_hash: &pw_hash,
        ssh_keys: &cfg.ssh_keys,
        grub_timeout: cfg.defaults.grub_timeout,
        motd: if cfg.motd.enable {
            Some(&cfg.motd)
        } else {
            None
        },
        upgrade: false,
        swap_mb: None,
        network: None,
    };
    if let Err(e) = seed.build(&dst_paths.ci_dir, &dst_paths.seed_iso) {
        cleanup_dst(&dst_paths);
        return Err(e);
    }

    let nested = a.nested.unwrap_or(src_vm.nested);
    if src_vm.static_ip.is_some() {
        println!(
            "{} source had a static IP; clone will use DHCP to avoid address conflicts",
            s::label("note:")
        );
    }
    let mut dst_vm = VmConfig::new(
        cfg,
        &a.dst,
        &src_vm.distro,
        cpus,
        ram_gb,
        disk_gb,
        nested,
        src_vm.uefi || crate::arch::is_arm(),
        Some(user.clone()),
        None,
    );
    dst_vm.network_mode = dst_network_mode;
    dst_vm.bridge = if dst_network_mode == NetworkMode::Bridge {
        a.bridge.clone().or_else(|| src_vm.bridge.clone())
    } else {
        None
    };
    dst_vm.autostart = !a.no_autostart && cfg.defaults.autostart;
    if let Err(e) = vm.save_config(&dst_vm) {
        cleanup_dst(&dst_paths);
        return Err(e);
    }

    println!(
        "{} defining and starting '{}'...",
        s::label("clone:"),
        a.dst
    );
    if let Err(e) = vm.start(&a.dst) {
        cleanup_dst(&dst_paths);
        let _ = fs::remove_file(vm.paths(&a.dst).meta);
        return Err(e);
    }
    if dst_vm.autostart {
        let _ = vm.enable_autostart(&a.dst);
    }

    println!();
    println!(
        "{} {}",
        s::ok("✓"),
        s::ok(format!(
            "VM '{}' cloned from '{}' ({mode_label})",
            a.dst, a.src
        ))
    );
    println!(
        "  {} {cpus}   {} {ram_gb}G   {} {disk_gb}G   {} {user}",
        s::label("cpus"),
        s::label("ram"),
        s::label("disk"),
        s::label("user"),
    );
    println!();
    println!(
        "  {} {dst}        {}",
        s::cmd("vm ip"),
        s::dim("# wait ~30s for cloud-init to re-run"),
        dst = a.dst
    );
    println!(
        "  {} {dst}   {}",
        s::cmd("vm ssh-cmd"),
        s::dim("# same login as source"),
        dst = a.dst
    );
    Ok(())
}

struct RestartGuard<'a, 'b> {
    vm: &'a Vm<'b>,
    name: String,
    armed: bool,
}

impl RestartGuard<'_, '_> {
    fn restart_now(&mut self) -> Result<()> {
        if self.armed {
            self.vm.start(&self.name)?;
            self.armed = false;
        }
        Ok(())
    }
}

impl Drop for RestartGuard<'_, '_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.vm.start(&self.name);
        }
    }
}

/// Pull `passwd: "$6$..."` out of cloud-init user-data.
pub fn extract_passwd_hash(user_data: &str) -> Option<String> {
    for line in user_data.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("passwd:") {
            let rest = rest.trim();
            let unquoted = rest.trim_start_matches('"').trim_end_matches('"');
            if !unquoted.is_empty() {
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

/// Pull `shell: /bin/...` out of cloud-init user-data (first match).
pub fn extract_shell(user_data: &str) -> Option<String> {
    for line in user_data.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("shell:") {
            let s = rest.trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}
