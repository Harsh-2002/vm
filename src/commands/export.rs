//! `vm export <vm> <out.vm.tar>` — package a VM into a portable tarball.
//!
//! Live mode uses a QMP external snapshot + block-commit; offline mode stops
//! the VM, converts the disk, then restarts it before hashing/tarring.
//! Staging lives in the private vm runtime directory; the output tarball is
//! written through a sibling temp file and atomically renamed.

use crate::cmd;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::qemu::Vm;
use crate::util;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Live,
    Stop,
}

#[derive(Debug)]
pub struct Args {
    pub name: String,
    pub out: PathBuf,
    pub mode: Mode,
    pub rotate_dir: Option<PathBuf>,
    pub keep: Option<u32>,
}

enum ResolvedMode {
    Live,
    Offline,
}

pub fn run(cfg: &Config, a: Args) -> Result<()> {
    use crate::style as s;
    let vm = Vm::new(cfg);
    vm.require_defined(&a.name)?;
    cfg.ensure_dirs()?;
    let _lock = vm.lock_operation(&a.name, "export")?;
    vm.recover_overlay(&a.name)?;

    let vmcfg = vm.load_config(&a.name)?;
    let was_running = vm.is_running(&a.name);
    let resolved_mode = match a.mode {
        Mode::Stop => ResolvedMode::Offline,
        Mode::Live => {
            if !was_running {
                return Err(Error::User(format!(
                    "--live requires '{}' to be running. Start it first or drop --live.",
                    a.name
                )));
            }
            vm.require_guest_agent(&a.name)?;
            ResolvedMode::Live
        }
        Mode::Auto => {
            if was_running && vm.guest_agent_alive(&a.name) {
                ResolvedMode::Live
            } else {
                ResolvedMode::Offline
            }
        }
    };

    let paths = vm.paths(&a.name);
    let disk_src = paths.disk;
    let staging = mkstaging(cfg, &a.name)?;
    let _guard = StagingGuard(&staging);

    let staged_disk = staging.join("disk.qcow2");
    let staged_iso = staging.join("cloud-init.iso");
    let staged_vmu = staging.join(".vmuser");
    let staged_nvram = staging.join("nvram.fd");
    let staged_meta = staging.join("vm-meta.toml");
    let img_bin = vm.qemu_img_bin();
    let mut restart_guard = RestartGuard {
        vm: &vm,
        name: a.name.clone(),
        armed: false,
    };

    match resolved_mode {
        ResolvedMode::Live => {
            println!(
                "{} exporting '{}' (live, quiesced external snapshot)",
                s::label("export:"),
                a.name
            );
            let overlay = paths.overlay.clone();
            vm.create_external_snapshot(&a.name, &overlay)?;
            let convert_res = cmd::run_inherit(
                &img_bin,
                [
                    "convert",
                    "-p",
                    "-O",
                    "qcow2",
                    disk_src.to_string_lossy().as_ref(),
                    staged_disk.to_string_lossy().as_ref(),
                ],
            );
            let commit_res = vm.commit_overlay(&a.name, &disk_src, &overlay);
            match (convert_res, commit_res) {
                (Ok(()), Ok(())) => {
                    if paths.nvram.exists() {
                        vm.copy_file_while_paused(&a.name, &paths.nvram, &staged_nvram)?;
                    }
                }
                (Err(e), Ok(())) => {
                    let _ = fs::remove_file(&staged_disk);
                    return Err(Error::User(format!(
                        "live export: disk convert failed mid-snapshot ({e}); source was restored with block-commit. Rerun with --stop."
                    )));
                }
                (Ok(()), Err(e)) => {
                    return Err(Error::User(format!(
                        "live export: disk was converted to staging, but committing overlay {} failed ({e}). VM '{}' may still be running on the overlay — do not delete it; recover first.",
                        overlay.display(),
                        a.name
                    )));
                }
                (Err(e), Err(commit_err)) => {
                    return Err(Error::User(format!(
                        "live export: disk convert failed ({e}) AND overlay commit failed ({commit_err}). VM '{}' may still be running on overlay {} — do not delete it.",
                        a.name,
                        overlay.display()
                    )));
                }
            }
        }
        ResolvedMode::Offline => {
            println!("{} exporting '{}' (offline)", s::label("export:"), a.name);
            if was_running {
                vm.stop_and_wait(&a.name, Duration::from_secs(60))?;
                restart_guard.armed = true;
            }
            vm.recover_overlay(&a.name)?;
            let convert_res = cmd::run_inherit(
                &img_bin,
                [
                    "convert",
                    "-p",
                    "-O",
                    "qcow2",
                    disk_src.to_string_lossy().as_ref(),
                    staged_disk.to_string_lossy().as_ref(),
                ],
            );
            if let Err(e) = convert_res {
                let _ = fs::remove_file(&staged_disk);
                return Err(e);
            }
            if paths.nvram.exists() {
                fs::copy(&paths.nvram, &staged_nvram)?;
                let _ = fs::set_permissions(&staged_nvram, fs::Permissions::from_mode(0o600));
            }
            // Restart the source as soon as the disk copy is complete so the
            // VM is not down while we hash and archive the staging copy.
            restart_guard.restart_now()?;
        }
    }
    let _ = fs::set_permissions(&staged_disk, fs::Permissions::from_mode(0o600));

    // Stage seed/state files.
    if paths.seed_iso.exists() {
        fs::copy(&paths.seed_iso, &staged_iso)?;
        let _ = fs::set_permissions(&staged_iso, fs::Permissions::from_mode(0o600));
    }
    let vmuser_path = paths.ci_dir.join(".vmuser");
    if vmuser_path.exists() {
        fs::copy(&vmuser_path, &staged_vmu)?;
        let _ = fs::set_permissions(&staged_vmu, fs::Permissions::from_mode(0o600));
    }
    for name in ["user-data", "meta-data", "network-config"] {
        let src = paths.ci_dir.join(name);
        if src.exists() {
            let dst = staging.join(name);
            fs::copy(&src, &dst)?;
            let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o600));
        }
    }
    let vm_json = serde_json::to_string_pretty(&vmcfg)
        .map_err(|e| Error::User(format!("encode VM metadata: {e}")))?;
    util::write_private_file(&staging.join("vm.json"), vm_json.as_bytes())?;

    let digest = sha256_file(&staged_disk)?;
    let meta = render_meta(MetaArgs {
        name: &a.name,
        arch: &vmcfg.arch,
        vm_version: env!("CARGO_PKG_VERSION"),
        export_mode: match resolved_mode {
            ResolvedMode::Live => "live",
            ResolvedMode::Offline => "offline",
        },
        source_host: &hostname_or_unknown(),
        distro_hint: &vmcfg.distro,
        cpus: vmcfg.cpus,
        memory_gb: vmcfg.memory_gb,
        disk_gb: vmcfg.disk_gb,
        disk_sha256: &digest,
        uefi: vmcfg.uefi,
    });
    util::write_private_file(&staged_meta, meta.as_bytes())?;

    // Write through a sibling temp file, then atomically rename.
    let out = &a.out;
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp_out = out.with_file_name(format!(
        ".{}.tmp-{}",
        out.file_name().and_then(|s| s.to_str()).unwrap_or("export"),
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp_out);
    println!("{} writing {}", s::label("tar:"), out.display());
    if let Err(e) = write_tar(&staging, &tmp_out) {
        let _ = fs::remove_file(&tmp_out);
        return Err(e);
    }

    fs::rename(&tmp_out, out)?;

    // Retention (after the new tarball is in place so it is counted).
    if let (Some(dir), Some(n)) = (a.rotate_dir.as_ref(), a.keep) {
        rotate_dir(&a.name, dir, n)?;
    }

    let bytes = fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    println!("{} {} ({})", s::ok("✓"), out.display(), human_bytes(bytes));
    Ok(())
}

fn write_tar(staging: &Path, out: &Path) -> Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(out)?;
    let mut builder = tar::Builder::new(file);
    let mut entries: Vec<PathBuf> = fs::read_dir(staging)?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        let Some(name) = path.file_name() else {
            continue;
        };
        builder
            .append_path_with_name(&path, name)
            .map_err(|e| Error::User(format!("tar append {}: {e}", path.display())))?;
    }
    let file = builder
        .into_inner()
        .map_err(|e| Error::User(format!("tar finish: {e}")))?;
    file.sync_all()?;
    let _ = fs::set_permissions(out, fs::Permissions::from_mode(0o600));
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

struct MetaArgs<'a> {
    name: &'a str,
    arch: &'a str,
    vm_version: &'a str,
    export_mode: &'a str,
    source_host: &'a str,
    distro_hint: &'a str,
    cpus: u32,
    memory_gb: u32,
    disk_gb: u32,
    disk_sha256: &'a str,
    uefi: bool,
}

fn render_meta(m: MetaArgs<'_>) -> String {
    format!(
        "name         = \"{name}\"\narch         = \"{arch}\"\nvm_version  = \"{ver}\"\nexported_at  = \"{stamp}\"\nexport_mode  = \"{mode}\"\nsource_host  = \"{host}\"\ndistro_hint  = \"{distro}\"\ncpus         = {cpus}\nmemory_gb    = {mem}\ndisk_gb      = {disk}\nuefi         = {uefi}\ndisk_sha256  = \"{digest}\"\n",
        name = escape_toml(m.name),
        arch = escape_toml(m.arch),
        ver = escape_toml(m.vm_version),
        stamp = now_rfc3339(),
        mode = escape_toml(m.export_mode),
        host = escape_toml(m.source_host),
        distro = escape_toml(m.distro_hint),
        cpus = m.cpus,
        mem = m.memory_gb,
        disk = m.disk_gb,
        uefi = m.uefi,
        digest = m.disk_sha256,
    )
}

fn escape_toml(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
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
    Ok(hex_encode(&hasher.finalize()))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn hostname_or_unknown() -> String {
    cmd::run("hostname", Vec::<&str>::new())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}

fn now_rfc3339() -> String {
    cmd::run("date", ["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}

fn human_bytes(n: u64) -> String {
    let n = n as f64;
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    if n >= GB {
        format!("{:.2} GB", n / GB)
    } else if n >= MB {
        format!("{:.1} MB", n / MB)
    } else if n >= KB {
        format!("{:.1} KB", n / KB)
    } else {
        format!("{n} B")
    }
}

fn mkstaging(cfg: &Config, name: &str) -> Result<PathBuf> {
    util::create_private_temp_dir(&cfg.paths.run, &format!("export-{name}"))
}

struct StagingGuard<'a>(&'a Path);
impl Drop for StagingGuard<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.0);
    }
}

fn rotate_dir(name: &str, dir: &Path, keep: u32) -> Result<()> {
    if keep == 0 {
        return Err(Error::User("--keep must be >= 1".into()));
    }
    let prefix = format!("{name}.vm.tar");
    let mut entries: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            let fname = match p.file_name().and_then(|s| s.to_str()) {
                Some(s) => s.to_string(),
                None => continue,
            };
            if !fname.starts_with(&prefix) {
                continue;
            }
            let mtime = ent.metadata().and_then(|m| m.modified()).ok();
            if let Some(t) = mtime {
                entries.push((p, t));
            }
        }
    }
    if entries.len() <= keep as usize {
        return Ok(());
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.1));
    let drop_list = &entries[keep as usize..];
    println!(
        "Retention: keeping newest {}, removing {}:",
        keep,
        drop_list.len()
    );
    for (p, _) in drop_list {
        println!("  - {}", p.display());
        let _ = fs::remove_file(p);
    }
    Ok(())
}

/// Metadata sidecar from `vm-meta.toml`.
#[derive(Debug, Default, Clone)]
pub struct Meta {
    pub name: String,
    pub arch: String,
    pub vm_version: String,
    pub exported_at: String,
    pub export_mode: String,
    pub source_host: String,
    pub distro_hint: String,
    pub cpus: Option<u32>,
    pub memory_gb: Option<u32>,
    pub disk_gb: Option<u32>,
    pub uefi: Option<bool>,
    pub disk_sha256: Option<String>,
}

impl Meta {
    pub fn parse(s: &str) -> Self {
        let mut m = Meta::default();
        for line in s.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (k, v) = match line.split_once('=') {
                Some(kv) => kv,
                None => continue,
            };
            let key = k.trim();
            let val = v.trim();
            let str_val = || {
                val.trim_matches('"')
                    .replace("\\\"", "\"")
                    .replace("\\\\", "\\")
            };
            let num_val = || val.parse::<u32>().ok();
            match key {
                "name" => m.name = str_val(),
                "arch" => m.arch = str_val(),
                "vm_version" => m.vm_version = str_val(),
                "exported_at" => m.exported_at = str_val(),
                "export_mode" => m.export_mode = str_val(),
                "source_host" => m.source_host = str_val(),
                "distro_hint" => m.distro_hint = str_val(),
                "cpus" => m.cpus = num_val(),
                "memory_gb" => m.memory_gb = num_val(),
                "disk_gb" => m.disk_gb = num_val(),
                "uefi" => m.uefi = val.parse::<bool>().ok(),
                "disk_sha256" => m.disk_sha256 = Some(str_val()),
                _ => {}
            }
        }
        m
    }
}
