//! `vm import <in.vm.tar>` — restore a VM from an export tarball.
//!
//! Archives are extracted safely (allowlisted regular files only) into a
//! private staging directory under the vm runtime dir, verified, then moved
//! into the managed directories and defined for direct QEMU launch.

use crate::cmd;
use crate::commands::export::Meta;
use crate::config::{Config, NetworkMode};
use crate::error::{Error, Result};
use crate::qemu::{fresh_mac, fresh_uuid, validate_bridge_name, Vm, VmConfig};
use crate::util;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

#[derive(Debug)]
pub struct Args {
    pub tarball: PathBuf,
    pub name: Option<String>,
    pub bridge: Option<String>,
    pub network: Option<NetworkMode>,
    pub skip_verify: bool,
}

const ALLOWED_FILES: &[&str] = &[
    "disk.qcow2",
    "cloud-init.iso",
    ".vmuser",
    "vm.json",
    "user-data",
    "meta-data",
    "network-config",
    "nvram.fd",
    "vm-meta.toml",
];

pub fn run(cfg: &Config, a: Args) -> Result<()> {
    use crate::style as s;
    let vm = Vm::new(cfg);
    if !a.tarball.exists() {
        return Err(Error::User(format!("not found: {}", a.tarball.display())));
    }
    cfg.ensure_dirs()?;

    let staging = mkstaging(cfg)?;
    let _guard = StagingGuard(&staging);

    println!(
        "{} extracting {} (allowlisted files only)",
        s::label("import:"),
        a.tarball.display()
    );
    extract_safe(&a.tarball, &staging)?;

    let meta_path = staging.join("vm-meta.toml");
    if !meta_path.exists() {
        return Err(Error::User(
            "tarball is missing vm-meta.toml — not a vm export?".into(),
        ));
    }
    let meta_raw = fs::read_to_string(&meta_path)?;
    let meta = Meta::parse(&meta_raw);

    let target_arch = crate::arch::host().to_string();
    if !meta.arch.is_empty() && meta.arch != target_arch {
        return Err(Error::User(format!(
            "arch mismatch: tarball was exported for '{}', this host is '{}'.\n  \
             - cross-arch import is not supported; reinstall the guest OS on \
             this architecture instead.",
            meta.arch, target_arch
        )));
    }

    let old_name = meta.name.clone();
    let new_name = match a.name.as_deref() {
        Some(n) => n.to_string(),
        None => {
            if meta.name.is_empty() {
                return Err(Error::User(
                    "tarball has no name and --name was not supplied.".into(),
                ));
            }
            meta.name.clone()
        }
    };
    util::require_name(&new_name)?;
    let _name_lock = vm.lock_operation(&new_name, "import")?;
    vm.require_absent(&new_name)?;
    let reset_network = old_name != new_name || a.bridge.is_some() || a.network.is_some();

    let staged_disk = staging.join("disk.qcow2");
    if !staged_disk.exists() {
        return Err(Error::User("tarball is missing disk.qcow2.".into()));
    }
    if !a.skip_verify {
        let expected = meta.disk_sha256.as_deref().filter(|s| !s.is_empty());
        let Some(expected) = expected else {
            return Err(Error::User(
                "tarball metadata has no disk_sha256 checksum; refusing unverified import (pass --skip-verify to override).".into(),
            ));
        };
        print!("{} verifying disk sha256… ", s::label("verify:"));
        let actual = sha256_file(&staged_disk)?;
        if actual != expected {
            println!("{}", s::err("MISMATCH"));
            return Err(Error::User(format!(
                "disk.qcow2 sha256 mismatch:\n  expected {expected}\n  actual   {actual}\n\
                 The tarball is corrupted or was modified."
            )));
        }
        println!("{}", s::ok("ok"));
    }

    // Defensive sanity checks: must be a self-contained qcow2 image.
    let img_bin = vm.qemu_img_bin();
    let info = cmd::run(
        &img_bin,
        [
            "info",
            "--output=json",
            staged_disk.to_string_lossy().as_ref(),
        ],
    )?;
    let info_val: serde_json::Value = serde_json::from_str(&info)
        .map_err(|e| Error::User(format!("cannot parse qemu-img info: {e}")))?;
    if info_val.get("format").and_then(|v| v.as_str()) != Some("qcow2") {
        return Err(Error::User(format!(
            "tarball disk is not qcow2 (detected format: {})",
            info_val
                .get("format")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
        )));
    }
    if info_val.get("backing-filename").is_some() || info_val.get("full-backing-filename").is_some()
    {
        return Err(Error::User(
            "tarball disk.qcow2 has a backing file — refusing to import a non-self-contained image."
                .into(),
        ));
    }

    if reset_network {
        let _ = fs::remove_file(staging.join("network-config"));
    }

    // Rebuild cloud-init ISO from extracted seed files when available (and
    // rewrite hostname/instance-id when importing under a new name).
    prepare_seed(&staging, &old_name, &new_name)?;
    let staged_iso = staging.join("cloud-init.iso");
    if !staged_iso.exists() {
        return Err(Error::User(
            "tarball is missing both cloud-init.iso and its seed source files.".into(),
        ));
    }

    let staged_vmu = staging.join(".vmuser");
    let login_user = fs::read_to_string(&staged_vmu).ok().and_then(|s| {
        s.lines()
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    });

    let vm_json_path = staging.join("vm.json");
    if !vm_json_path.exists() {
        return Err(Error::User(
            "tarball is missing vm.json — cannot restore VM metadata".into(),
        ));
    }
    let raw = fs::read_to_string(&vm_json_path)?;
    let mut vmcfg: VmConfig = serde_json::from_str(&raw)
        .map_err(|e| Error::User(format!("tarball vm.json is invalid: {e}")))?;
    vmcfg.name = new_name.clone();
    vmcfg.arch = crate::arch::host().to_string();
    vmcfg.mac = fresh_mac();
    vmcfg.vnc_bind = cfg.vnc.bind.clone();
    if vmcfg.uuid.is_empty() || old_name != new_name {
        vmcfg.uuid = fresh_uuid();
    }
    let requested_mode = match (a.network, a.bridge.as_deref()) {
        (Some(NetworkMode::Bridge), _) => Some(NetworkMode::Bridge),
        (Some(other), Some(_)) => {
            return Err(Error::User(format!(
                "--bridge only applies to bridge networking (got --network {other})."
            )));
        }
        (Some(mode), None) => Some(mode),
        (None, Some(_)) => Some(NetworkMode::Bridge),
        (None, None) => None,
    };
    if let Some(mode) = requested_mode {
        vmcfg.network_mode = mode;
    }
    if vmcfg.network_mode == NetworkMode::Bridge {
        if let Some(b) = a.bridge.clone() {
            vmcfg.bridge = Some(b);
        }
        let bridge = vmcfg
            .bridge
            .as_deref()
            .filter(|b| !b.trim().is_empty())
            .unwrap_or(&cfg.network.bridge);
        validate_bridge_name(bridge)?;
    } else {
        vmcfg.bridge = None;
        vmcfg.static_ip = None;
    }
    if reset_network {
        vmcfg.static_ip = None;
    }
    vmcfg.ssh_port = None;
    vmcfg.autostart = cfg.defaults.autostart;
    if login_user.is_some() && vmcfg.login_user.is_none() {
        vmcfg.login_user = login_user;
    }

    let paths = vm.paths(&new_name);
    let placement = (|| -> Result<()> {
        util::ensure_private_dir(&paths.ci_dir)?;
        for name in ["user-data", "meta-data", "network-config", "nvram.fd"] {
            let src = staging.join(name);
            if src.exists() {
                let dst = paths.ci_dir.join(name);
                fs::copy(&src, &dst)?;
                let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o600));
            }
        }
        if staged_vmu.exists() {
            let dst = paths.ci_dir.join(".vmuser");
            fs::copy(&staged_vmu, &dst)?;
            let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o600));
        }
        move_or_copy(&staged_iso, &paths.seed_iso)?;
        let _ = fs::set_permissions(&paths.seed_iso, fs::Permissions::from_mode(0o600));
        move_or_copy(&staged_disk, &paths.disk)?;
        let _ = fs::set_permissions(&paths.disk, fs::Permissions::from_mode(0o600));
        vm.save_config(&vmcfg)?;
        Ok(())
    })();
    if let Err(e) = placement {
        let _ = fs::remove_file(&paths.meta);
        let _ = fs::remove_file(&paths.seed_iso);
        let _ = fs::remove_file(&paths.disk);
        let _ = fs::remove_dir_all(&paths.ci_dir);
        return Err(e);
    }

    println!("{} defining + starting '{}'", s::label("qemu:"), new_name);
    if let Err(e) = vm.start(&new_name) {
        return Err(Error::User(format!(
            "imported files for '{new_name}' are in place, but starting the VM failed: {e}\nFix the issue and run `vm start {new_name}`, or `vm rm {new_name}` to remove it."
        )));
    }
    if vmcfg.autostart {
        let _ = vm.enable_autostart(&new_name);
    }
    println!("{} imported as '{}'", s::ok("✓"), new_name);
    Ok(())
}

fn prepare_seed(staging: &Path, old_name: &str, new_name: &str) -> Result<()> {
    let user_data_path = staging.join("user-data");
    let meta_data_path = staging.join("meta-data");
    if !user_data_path.exists() || !meta_data_path.exists() {
        if old_name != new_name {
            return Err(Error::User(format!(
                "cannot rename imported VM from '{old_name}' to '{new_name}': tarball has no user-data/meta-data to rewrite the cloud-init seed. Import without --name or re-export the VM."
            )));
        }
        return Ok(());
    }
    let mut user_data = fs::read_to_string(&user_data_path)?;
    let mut meta_data = fs::read_to_string(&meta_data_path)?;
    if old_name != new_name {
        user_data = replace_line_value(&user_data, "hostname:", new_name);
        meta_data = replace_line_value(&meta_data, "instance-id:", new_name);
        meta_data = replace_line_value(&meta_data, "local-hostname:", new_name);
        util::write_private_file(&user_data_path, user_data.as_bytes())?;
        util::write_private_file(&meta_data_path, meta_data.as_bytes())?;
    }
    let mut files: Vec<(&str, &[u8])> = vec![
        ("user-data", user_data.as_bytes()),
        ("meta-data", meta_data.as_bytes()),
    ];
    let network = fs::read(staging.join("network-config")).ok();
    if let Some(net) = &network {
        files.push(("network-config", net.as_slice()));
    }
    let iso = crate::qemu::iso9660::build_iso(&files)?;
    util::write_private_file(&staging.join("cloud-init.iso"), &iso)?;
    Ok(())
}

fn replace_line_value(text: &str, prefix: &str, value: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut replaced = false;
    for line in text.lines() {
        if !replaced && line.trim_start().starts_with(prefix) {
            out.push_str(prefix);
            out.push_str(" '");
            out.push_str(value);
            out.push_str("'\n");
            replaced = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub fn extract_safe(tarball: &Path, staging: &Path) -> Result<()> {
    let file = fs::File::open(tarball)?;
    let mut archive = tar::Archive::new(file);
    let entries = archive
        .entries()
        .map_err(|e| Error::User(format!("cannot read tar entries: {e}")))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| Error::User(format!("read tar entry: {e}")))?;
        let etype = entry.header().entry_type();
        // The tar crate writes sparse files (mostly-hole qcow2 disks) as GNU
        // sparse regular files; the reader expands the holes transparently.
        if !(etype.is_file() || etype.is_gnu_sparse()) {
            return Err(Error::User(
                "tarball contains a non-regular entry; refusing to extract".into(),
            ));
        }
        let path = entry
            .path()
            .map_err(|e| Error::User(format!("invalid tar path: {e}")))?
            .into_owned();
        let Some(name) = single_safe_name(&path) else {
            return Err(Error::User(format!(
                "tarball path {:?} is not an allowed top-level file",
                path
            )));
        };
        if !ALLOWED_FILES.contains(&name) {
            return Err(Error::User(format!(
                "tarball contains unexpected file '{name}'"
            )));
        }
        let dst = staging.join(name);
        let mut out = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&dst)?;
        std::io::copy(&mut entry, &mut out)
            .map_err(|e| Error::User(format!("extract {name}: {e}")))?;
        out.sync_all()?;
        let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn single_safe_name(path: &Path) -> Option<&str> {
    let mut comps = path.components();
    let Component::Normal(first) = comps.next()? else {
        return None;
    };
    if comps.next().is_some() {
        return None;
    }
    first.to_str()
}

fn mkstaging(cfg: &Config) -> Result<PathBuf> {
    util::create_private_temp_dir(&cfg.paths.run, "import")
}

fn move_or_copy(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        util::ensure_private_dir(parent)?;
    }
    let _ = fs::remove_file(dst);
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst)?;
            let _ = fs::remove_file(src);
            Ok(())
        }
    }
}

fn sha256_file(p: &Path) -> Result<String> {
    let mut f = fs::File::open(p)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let bytes = hasher.finalize();
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    Ok(s)
}

struct StagingGuard<'a>(&'a Path);
impl Drop for StagingGuard<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.0);
    }
}
