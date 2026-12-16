//! Direct QEMU/KVM backend.
//!
//! vm owns each VM's small metadata file and launches `qemu-system-*`
//! directly. Control operations go through QMP over a Unix socket; guest
//! queries/graceful shutdown go through qemu-guest-agent over a virtio-serial
//! socket. No libvirt daemon or XML is involved.

pub mod iso9660;
pub mod qga;
pub mod qmp;

use crate::cmd;
use crate::config::{Config, NetworkMode};
use crate::error::{Error, Result};
use crate::util;
use qga::QgaClient;
use qmp::QmpClient;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

const DISK_ID: &str = "disk0";
const QMP_TIMEOUT: Duration = Duration::from_secs(5);
const QUICK_TIMEOUT: Duration = Duration::from_millis(1500);
const QGA_TIMEOUT: Duration = Duration::from_secs(5);
/// Short timeout for best-effort agent probes (IP discovery, live-mode check)
/// so a guest without qemu-guest-agent does not stall status/list/TUI refresh.
const QGA_QUERY_TIMEOUT: Duration = Duration::from_millis(1200);
/// Internal snapshots can serialize a whole guest RAM state; allow minutes.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(300);
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// Per-VM definition persisted at `<cloudinit>/<name>/vm.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmConfig {
    pub name: String,
    pub uuid: String,
    pub distro: String,
    pub cpus: u32,
    pub memory_gb: u32,
    pub disk_gb: u32,
    pub nested: bool,
    pub uefi: bool,
    pub autostart: bool,
    pub vnc_bind: String,
    pub arch: String,
    pub mac: String,
    pub login_user: Option<String>,
    pub static_ip: Option<String>,
    /// Per-VM bridge override used only in `NetworkMode::Bridge`.
    pub bridge: Option<String>,
    /// Network backend for this VM (user NAT, bridge, or none).
    pub network_mode: NetworkMode,
    /// Host loopback port forwarded to guest port 22 in `user` mode.
    /// Chosen at start time; None when not running in user mode.
    pub ssh_port: Option<u16>,
}

impl VmConfig {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: &Config,
        name: &str,
        distro: &str,
        cpus: u32,
        memory_gb: u32,
        disk_gb: u32,
        nested: bool,
        uefi: bool,
        login_user: Option<String>,
        static_ip: Option<String>,
    ) -> Self {
        Self {
            name: name.to_string(),
            uuid: random_uuid(),
            distro: distro.to_string(),
            cpus,
            memory_gb,
            disk_gb,
            nested,
            uefi,
            autostart: cfg.defaults.autostart,
            vnc_bind: cfg.vnc.bind.clone(),
            arch: crate::arch::host().to_string(),
            mac: random_mac(),
            login_user,
            static_ip,
            bridge: None,
            network_mode: cfg.network.mode,
            ssh_port: None,
        }
    }
}

/// A parsed VM listing row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Domain {
    pub name: String,
    pub state: String,
    pub id: Option<u32>,
}

/// VNC server display + TCP port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VncEndpoint {
    pub display: u16,
    pub port: u16,
}

/// Where a user/script should connect over SSH for a running VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshEndpoint {
    pub host: String,
    pub port: Option<u16>,
}

/// Runtime file locations for a VM.
#[derive(Debug, Clone)]
pub struct VmPaths {
    pub disk: PathBuf,
    pub seed_iso: PathBuf,
    pub ci_dir: PathBuf,
    pub meta: PathBuf,
    pub qmp: PathBuf,
    pub qga: PathBuf,
    pub serial: PathBuf,
    pub pid: PathBuf,
    pub lock: PathBuf,
    /// Hidden live snapshot overlay; starts with `.` so it can never collide
    /// with a valid VM disk (`<valid-name>.qcow2` must start with an alnum).
    pub overlay: PathBuf,
    pub nvram: PathBuf,
}

struct LockEntry {
    _file: File,
    count: usize,
    owner: ThreadId,
}

fn lock_registry() -> &'static Mutex<HashMap<PathBuf, LockEntry>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, LockEntry>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Reentrant per-VM operation lock backed by `flock(2)`.
///
/// The lock file is never unlinked, so two processes can never race by
/// deleting a freshly-created lock as "stale": the kernel drops the lock
/// automatically when the holder exits. Reentrant calls from the same thread
/// share one underlying lock and release it when the outermost guard drops.
pub struct VmLock {
    path: PathBuf,
    owner: ThreadId,
    armed: bool,
}

impl Drop for VmLock {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(mut reg) = lock_registry().lock() else {
            return;
        };
        let remove = if let Some(entry) = reg.get_mut(&self.path) {
            if entry.owner != self.owner {
                false
            } else {
                entry.count = entry.count.saturating_sub(1);
                entry.count == 0
            }
        } else {
            false
        };
        if remove {
            // Dropping the entry closes the file, releasing the flock.
            let _ = reg.remove(&self.path);
        }
    }
}

/// Direct-QEMU backend bound to a loaded config.
pub struct Vm<'a> {
    cfg: &'a Config,
}

impl<'a> Vm<'a> {
    pub fn new(cfg: &'a Config) -> Self {
        Self { cfg }
    }

    pub fn paths(&self, name: &str) -> VmPaths {
        let ci_dir = self.cfg.vm_ci_dir(name);
        let run = &self.cfg.paths.run;
        VmPaths {
            disk: self.cfg.vm_disk(name),
            seed_iso: self.cfg.vm_seed_iso(name),
            meta: ci_dir.join("vm.json"),
            nvram: ci_dir.join("nvram.fd"),
            ci_dir,
            qmp: run.join(format!("{name}.qmp")),
            qga: run.join(format!("{name}.qga")),
            serial: run.join(format!("{name}.serial")),
            pid: run.join(format!("{name}.pid")),
            lock: run.join(format!("{name}.lock")),
            overlay: self.cfg.paths.vms.join(format!(".vm-overlay-{name}.qcow2")),
        }
    }

    pub fn lock_operation(&self, name: &str, purpose: &str) -> Result<VmLock> {
        self.ensure_runtime_dir()?;
        let path = self.paths(name).lock;
        let me = std::thread::current().id();
        let mut reg = lock_registry()
            .lock()
            .map_err(|_| Error::User("VM lock registry is poisoned".into()))?;
        if let Some(entry) = reg.get_mut(&path) {
            if entry.owner == me {
                entry.count += 1;
                return Ok(VmLock {
                    path,
                    owner: me,
                    armed: true,
                });
            }
            let pid = read_lock_pid(&path);
            return Err(Error::User(busy_message(name, purpose, pid)));
        }

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)?;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        if !try_flock_exclusive(&file)? {
            let pid = read_lock_pid(&path);
            return Err(Error::User(busy_message(name, purpose, pid)));
        }
        let _ = file.set_len(0);
        let _ = file.seek(SeekFrom::Start(0));
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.sync_all();
        reg.insert(
            path.clone(),
            LockEntry {
                _file: file,
                count: 1,
                owner: me,
            },
        );
        Ok(VmLock {
            path,
            owner: me,
            armed: true,
        })
    }

    pub fn qmp_socket(&self, name: &str) -> PathBuf {
        self.paths(name).qmp
    }

    pub fn qga_socket(&self, name: &str) -> PathBuf {
        self.paths(name).qga
    }

    pub fn serial_socket(&self, name: &str) -> PathBuf {
        self.paths(name).serial
    }

    pub fn qemu_img_bin(&self) -> String {
        self.cfg
            .qemu
            .img_bin
            .as_ref()
            .and_then(|p| p.to_str())
            .unwrap_or("qemu-img")
            .to_string()
    }

    fn qemu_system_bin(&self) -> String {
        self.cfg
            .qemu
            .system_bin
            .as_ref()
            .and_then(|p| p.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| crate::arch::qemu_system_bin().to_string())
    }

    pub fn exists(&self, name: &str) -> bool {
        self.paths(name).meta.exists()
    }

    pub fn load_config(&self, name: &str) -> Result<VmConfig> {
        let path = self.paths(name).meta;
        let raw = fs::read_to_string(&path)
            .map_err(|e| Error::User(format!("cannot read VM metadata {}: {e}", path.display())))?;
        serde_json::from_str(&raw)
            .map_err(|e| Error::User(format!("cannot parse VM metadata {}: {e}", path.display())))
    }

    pub fn save_config(&self, vm: &VmConfig) -> Result<()> {
        let paths = self.paths(&vm.name);
        util::ensure_private_dir(&paths.ci_dir)?;
        let raw = serde_json::to_string_pretty(vm)
            .map_err(|e| Error::User(format!("encode VM metadata: {e}")))?;
        util::write_private_atomic(&paths.meta, raw.as_bytes())
    }

    pub fn list_configs(&self) -> Result<Vec<VmConfig>> {
        let root = &self.cfg.paths.cloudinit;
        let rd = match fs::read_dir(root) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        let mut vms = Vec::new();
        for entry in rd.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let path = entry.path().join("vm.json");
            if !path.exists() {
                continue;
            }
            let raw = fs::read_to_string(&path)?;
            let vmconfig: VmConfig = serde_json::from_str(&raw).map_err(|e| {
                Error::User(format!("cannot parse VM metadata {}: {e}", path.display()))
            })?;
            vms.push(vmconfig);
        }
        vms.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(vms)
    }

    pub fn require_name(name: &str) -> Result<()> {
        util::require_name(name)
    }

    pub fn require_defined(&self, name: &str) -> Result<()> {
        util::require_name(name)?;
        if !self.exists(name) {
            return Err(Error::User(format!("VM '{name}' not found.")));
        }
        Ok(())
    }

    /// Require that no VM (or leftover file set) is using `name`.
    pub fn require_absent(&self, name: &str) -> Result<()> {
        util::require_name(name)?;
        let p = self.paths(name);
        if p.meta.exists()
            || p.disk.exists()
            || p.seed_iso.exists()
            || p.ci_dir.exists()
            || p.qmp.exists()
            || p.pid.exists()
        {
            return Err(Error::User(format!(
                "VM '{name}' already exists or has leftover files; remove it or run `vm cleanup`."
            )));
        }
        Ok(())
    }

    pub fn require_running(&self, name: &str) -> Result<()> {
        self.require_defined(name)?;
        if !self.is_running(name) {
            return Err(Error::User(format!("'{name}' is not running.")));
        }
        Ok(())
    }

    /// Current QMP-derived state, or `shut off` when the process is gone.
    pub fn state(&self, name: &str) -> String {
        match self.qmp(name, "query-status", None, QUICK_TIMEOUT) {
            Ok(v) => match v.get("status").and_then(Value::as_str).unwrap_or("running") {
                "running" => "running".into(),
                "paused" | "prelaunch" | "suspended" => "paused".into(),
                "guest-panicked" | "watchdog" | "io-error" | "internal-error" => "crashed".into(),
                other => other.to_string(),
            },
            Err(_) => {
                if self.pid_is_ours(name).is_some() {
                    "running".into()
                } else {
                    "shut off".into()
                }
            }
        }
    }

    pub fn is_running(&self, name: &str) -> bool {
        self.state(name) != "shut off"
    }

    pub fn domains(&self) -> Result<Vec<Domain>> {
        let cfgs = self.list_configs()?;
        let mut out = Vec::with_capacity(cfgs.len());
        for vm in cfgs {
            let state = self.state(&vm.name);
            let id = if state == "shut off" {
                None
            } else {
                self.pid_is_ours(&vm.name)
            };
            out.push(Domain {
                name: vm.name,
                state,
                id,
            });
        }
        Ok(out)
    }

    fn read_pid(&self, name: &str) -> Option<u32> {
        let raw = fs::read_to_string(self.paths(name).pid).ok()?;
        raw.trim().parse::<u32>().ok()
    }

    fn pid_is_ours(&self, name: &str) -> Option<u32> {
        let pid = self.read_pid(name)?;
        let cmdline = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let args: Vec<&[u8]> = cmdline.split(|b| *b == 0).collect();
        let qemu = self.qemu_system_bin();
        let qemu_name = Path::new(&qemu).file_name().map(|s| s.to_os_string());
        let first_ok = args.first().is_some_and(|a| {
            let s = String::from_utf8_lossy(a);
            let p = Path::new(s.as_ref());
            s == qemu || p.file_name() == qemu_name.as_deref()
        });
        let marker = format!("guest={name}");
        let qmp_prefix = format!("unix:{}", self.qmp_socket(name).display());
        let qmp_ok = args
            .iter()
            .any(|a| String::from_utf8_lossy(a).starts_with(&qmp_prefix));
        if first_ok && args.contains(&marker.as_bytes()) && qmp_ok {
            Some(pid)
        } else {
            None
        }
    }

    fn ensure_runtime_dir(&self) -> Result<()> {
        util::ensure_private_dir(&self.cfg.paths.run)
    }

    /// Base name of the VM's operation lock file, used by cleanup to avoid
    /// treating an in-progress create/clone as an orphan.
    pub fn lock_path_for(&self, name: &str) -> PathBuf {
        self.paths(name).lock
    }

    fn bridge_for(&self, vm: &VmConfig) -> Result<String> {
        if vm.network_mode != NetworkMode::Bridge {
            return Ok(String::new());
        }
        let bridge = vm
            .bridge
            .as_deref()
            .filter(|b| !b.trim().is_empty())
            .unwrap_or(&self.cfg.network.bridge)
            .trim()
            .to_string();
        if bridge.is_empty() {
            return Err(Error::User(format!(
                "VM '{}' uses bridge networking but no bridge is configured. Set `network.bridge` in config.yml or pass `--bridge <name>` at create time.",
                vm.name
            )));
        }
        validate_bridge_name(&bridge)?;
        Ok(bridge)
    }

    fn clean_runtime_files(&self, name: &str) {
        let p = self.paths(name);
        for f in [&p.qmp, &p.qga, &p.serial, &p.pid] {
            let _ = fs::remove_file(f);
        }
    }

    fn tighten_runtime_file_perms(&self, name: &str) {
        let p = self.paths(name);
        for f in [&p.qmp, &p.qga, &p.serial, &p.pid] {
            if f.exists() {
                let _ = fs::set_permissions(f, fs::Permissions::from_mode(0o600));
            }
        }
    }

    /// Recover an unmerged live-snapshot overlay left by an interrupted
    /// clone/export. Running VMs are pivoted back with QMP block-commit;
    /// stopped VMs have the overlay committed into the base disk via qemu-img.
    pub fn recover_overlay(&self, name: &str) -> Result<()> {
        util::require_name(name)?;
        let _lock = self.lock_operation(name, "overlay recovery")?;
        let paths = self.paths(name);
        if !paths.overlay.exists() {
            return Ok(());
        }
        if self.is_running(name) {
            let active = self.active_disk_path(name)?;
            let on_overlay = active
                .as_deref()
                .is_some_and(|p| same_path(p, &paths.overlay));
            if on_overlay {
                println!("Recovering unmerged snapshot overlay for '{name}'...");
                self.commit_overlay(name, &paths.disk, &paths.overlay)?;
                return Ok(());
            }
            return Err(Error::User(format!(
                "unmerged overlay {} exists, but VM '{name}' is not running on it. Stop the VM and run `vm start {name}` to recover it, or inspect it manually.",
                paths.overlay.display()
            )));
        }
        // Stopped VM: verify the overlay really backs onto this VM's disk,
        // then merge it with qemu-img so no writes are lost.
        let info = cmd::run(
            &self.qemu_img_bin(),
            [
                "info",
                "--output=json",
                paths.overlay.to_string_lossy().as_ref(),
            ],
        )?;
        let val: Value = serde_json::from_str(&info)
            .map_err(|e| Error::User(format!("parse overlay qemu-img info: {e}")))?;
        let backing = val
            .get("full-backing-filename")
            .or_else(|| val.get("backing-filename"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                Error::User(format!(
                    "overlay {} has no backing file; refusing to merge",
                    paths.overlay.display()
                ))
            })?;
        let backing_path = PathBuf::from(backing);
        let backing_path = if backing_path.is_absolute() {
            backing_path
        } else {
            paths
                .overlay
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(backing_path)
        };
        if !same_path(&backing_path, &paths.disk) {
            return Err(Error::User(format!(
                "overlay {} backs onto {}, not {}; refusing to merge",
                paths.overlay.display(),
                backing_path.display(),
                paths.disk.display()
            )));
        }
        println!("Recovering unmerged snapshot overlay for '{name}'...");
        cmd::run_inherit(
            &self.qemu_img_bin(),
            ["commit", paths.overlay.to_string_lossy().as_ref()],
        )?;
        fs::remove_file(&paths.overlay)?;
        let _ = fs::set_permissions(&paths.disk, fs::Permissions::from_mode(0o600));
        println!("Recovered '{name}' snapshot overlay into base disk.");
        Ok(())
    }

    /// Size of a qcow2 disk in GiB (rounded up), parsed from qemu-img JSON.
    /// If the normal open fails because a running QEMU holds the image write
    /// lock, retry with `-U/--force-share` (header-only read).
    pub fn disk_virtual_size_gb(&self, disk: &Path) -> Option<u32> {
        let img = self.qemu_img_bin();
        let path = disk.to_string_lossy();
        let out = cmd::run(&img, ["info", "--output=json", path.as_ref()])
            .or_else(|_| cmd::run(&img, ["info", "-U", "--output=json", path.as_ref()]))
            .ok()?;
        let v: Value = serde_json::from_str(&out).ok()?;
        let bytes = v.get("virtual-size")?.as_u64()?;
        Some(bytes.div_ceil(1024u64.pow(3)) as u32)
    }

    pub fn qmp(
        &self,
        name: &str,
        command: &str,
        args: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        let path = self.qmp_socket(name);
        let mut client = QmpClient::connect(&path, timeout)
            .map_err(|e| Error::User(format!("VM '{name}' QMP unavailable: {e}")))?;
        client.command(command, args)
    }

    pub fn qga(&self, name: &str) -> Result<QgaClient> {
        self.qga_with_timeout(name, QGA_TIMEOUT)
    }

    pub fn qga_with_timeout(&self, name: &str, timeout: Duration) -> Result<QgaClient> {
        QgaClient::connect(&self.qga_socket(name), timeout)
    }

    pub fn guest_agent_alive(&self, name: &str) -> bool {
        match self.qga_with_timeout(name, QGA_QUERY_TIMEOUT) {
            Ok(mut client) => client.ping(),
            Err(_) => false,
        }
    }

    pub fn require_guest_agent(&self, name: &str) -> Result<QgaClient> {
        let mut client = self.qga(name)?;
        if !client.ping() {
            return Err(Error::User(format!(
                "qemu-guest-agent is not responsive in '{name}'.\n  - boot the VM with qemu-guest-agent installed (cloud-init does this), or\n  - use the offline path (--stop for clone/export)."
            )));
        }
        Ok(client)
    }

    pub fn human_monitor(&self, name: &str, command_line: &str) -> Result<String> {
        self.human_monitor_with_timeout(name, command_line, QMP_TIMEOUT)
    }

    fn human_monitor_with_timeout(
        &self,
        name: &str,
        command_line: &str,
        timeout: Duration,
    ) -> Result<String> {
        let ret = self.qmp(
            name,
            "human-monitor-command",
            Some(json!({ "command-line": command_line })),
            timeout,
        )?;
        Ok(ret.as_str().unwrap_or_default().to_string())
    }

    fn human_monitor_checked(&self, name: &str, command_line: &str) -> Result<String> {
        let out = self.human_monitor_with_timeout(name, command_line, SNAPSHOT_TIMEOUT)?;
        let lower = out.to_ascii_lowercase();
        if lower.contains("error:") || lower.contains("no such") || lower.contains("no snapshot") {
            return Err(Error::User(format!(
                "QEMU command '{command_line}' failed: {}",
                out.trim()
            )));
        }
        Ok(out)
    }

    /// Start a stopped VM by launching QEMU directly.
    pub fn start(&self, name: &str) -> Result<()> {
        util::require_name(name)?;
        let _lock = self.lock_operation(name, "start")?;
        let mut vm = self.load_config(name)?;
        if self.is_running(name) {
            return Err(Error::User(format!("'{name}' is already running.")));
        }
        let paths = self.paths(name);
        if !paths.disk.exists() {
            return Err(Error::User(format!(
                "disk not found for '{name}': {}",
                paths.disk.display()
            )));
        }
        self.recover_overlay(name)?;
        if !paths.seed_iso.exists() {
            return Err(Error::User(format!(
                "cloud-init seed missing for '{name}': {}",
                paths.seed_iso.display()
            )));
        }
        self.ensure_runtime_dir()?;
        // Serialize port allocation + QEMU launch across VMs in this runtime
        // directory: two starts must not pick the same VNC/SSH host port.
        let _start_lock = util::FileLock::acquire(&self.cfg.paths.run.join(".start.lock"))?;

        match vm.network_mode {
            NetworkMode::Bridge => {
                let bridge = self.bridge_for(&vm)?;
                if !Path::new(&format!("/sys/class/net/{bridge}/bridge")).is_dir() {
                    return Err(Error::User(format!(
                        "network bridge '{bridge}' not found on this host. Create it, set network.bridge in config.yml, or switch the VM to user networking (`--network user`) which needs no bridge."
                    )));
                }
                ensure_bridge_acl(&bridge)?;
            }
            NetworkMode::User => {
                let port = match vm.ssh_port {
                    Some(p) if port_is_free("127.0.0.1", p) => p,
                    _ => pick_loopback_port()?,
                };
                if vm.ssh_port != Some(port) {
                    vm.ssh_port = Some(port);
                    self.save_config(&vm)?;
                }
            }
            NetworkMode::None => {
                if vm.ssh_port.take().is_some() {
                    self.save_config(&vm)?;
                }
            }
        }

        self.clean_runtime_files(name);

        let firmware = if vm.uefi || crate::arch::is_arm() {
            Some(self.prepare_firmware(&vm, &paths)?)
        } else {
            None
        };
        let vnc_port = pick_vnc_port(&vm.vnc_bind)?;
        if vm.uefi || crate::arch::is_arm() {
            let _ = util::ensure_private_dir(&paths.ci_dir);
        }
        let args = self.build_qemu_args(&vm, &paths, vnc_port, firmware.as_ref())?;
        let qemu = self.qemu_system_bin();
        let output = Command::new(&qemu).args(&args).output().map_err(|e| {
            self.clean_runtime_files(name);
            Error::User(format!(
                "cannot run `{qemu}`: {e}. Install QEMU for this architecture."
            ))
        })?;
        if !output.status.success() {
            self.clean_runtime_files(name);
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(Error::User(format!(
                "`{qemu}` failed to start '{name}'{}",
                if stderr.is_empty() {
                    String::new()
                } else {
                    format!(":\n{stderr}")
                }
            )));
        }

        // Wait for QMP to answer so `start` returning means the VM is truly
        // under our control, not a dying process.
        let started = Instant::now();
        let deadline = started + START_TIMEOUT;
        let mut last_err = None;
        while Instant::now() < deadline {
            match QmpClient::connect(&paths.qmp, Duration::from_millis(500)) {
                Ok(_) => {
                    self.tighten_runtime_file_perms(name);
                    return Ok(());
                }
                Err(e) => {
                    last_err = Some(e);
                    if started.elapsed() > Duration::from_secs(2)
                        && !paths.pid.exists()
                        && !paths.qmp.exists()
                    {
                        break;
                    }
                    let grace = if self.pid_is_ours(name).is_none() && !paths.pid.exists() {
                        Duration::from_millis(50)
                    } else {
                        Duration::from_millis(100)
                    };
                    std::thread::sleep(grace);
                }
            }
        }
        if let Some(pid) = self.pid_is_ours(name) {
            if let Some(fd) = PidFd::open(pid).filter(|_| self.pid_is_ours(name) == Some(pid)) {
                let _ = fd.send_signal(libc::SIGKILL);
                let _ = fd.wait_exit(Duration::from_secs(2));
            } else if self.pid_is_ours(name) == Some(pid) {
                let _ = kill_pid(pid);
            }
        }
        self.clean_runtime_files(name);
        Err(Error::User(format!(
            "QEMU started '{name}' but its QMP socket did not respond within {}s: {}",
            START_TIMEOUT.as_secs(),
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "no socket".into())
        )))
    }

    pub fn shutdown(&self, name: &str) -> Result<()> {
        self.require_defined(name)?;
        let _lock = self.lock_operation(name, "stop")?;
        self.require_running(name)?;
        if let Ok(mut agent) = self.qga_with_timeout(name, QGA_QUERY_TIMEOUT) {
            if agent.ping() && agent.shutdown("poweroff").is_ok() {
                return Ok(());
            }
        }
        self.qmp(name, "system_powerdown", None, QMP_TIMEOUT)
            .map(|_| ())
    }

    pub fn reboot(&self, name: &str) -> Result<()> {
        self.require_defined(name)?;
        let _lock = self.lock_operation(name, "reboot")?;
        self.require_running(name)?;
        if let Ok(mut agent) = self.qga(name) {
            if agent.ping() && agent.shutdown("reboot").is_ok() {
                return Ok(());
            }
        }
        self.qmp(name, "system_reset", None, QMP_TIMEOUT)
            .map(|_| ())
    }

    pub fn destroy(&self, name: &str) -> Result<()> {
        util::require_name(name)?;
        let _lock = self.lock_operation(name, "kill")?;
        self.require_running(name)?;
        let pid = self.pid_is_ours(name);
        // Open a pidfd before asking QEMU to quit so a later SIGKILL can
        // never target an unrelated process if the PID is reused. Re-verify
        // the cmdline after opening so a PID reuse in the tiny window before
        // pidfd_open cannot pin an unrelated process.
        let pidfd = pid.and_then(|p| PidFd::open(p).filter(|_| self.pid_is_ours(name) == Some(p)));
        let verified_pid = pid.filter(|p| self.pid_is_ours(name) == Some(*p));
        let _ = self.qmp(name, "quit", None, QMP_TIMEOUT);
        if let Some(pid) = verified_pid {
            let exited = match &pidfd {
                Some(fd) => fd.wait_exit(Duration::from_secs(5)),
                None => wait_for_exit_verified(self, name, pid, Duration::from_secs(5)),
            };
            if !exited {
                match &pidfd {
                    Some(fd) => fd.send_signal(libc::SIGKILL)?,
                    None => {
                        if self.pid_is_ours(name) == Some(pid) {
                            kill_pid(pid)?;
                        }
                    }
                }
                let exited = match &pidfd {
                    Some(fd) => fd.wait_exit(Duration::from_secs(5)),
                    None => wait_for_exit_verified(self, name, pid, Duration::from_secs(5)),
                };
                if !exited {
                    return Err(Error::User(format!(
                        "failed to stop VM '{name}' (pid {pid} still alive)"
                    )));
                }
            }
        } else {
            // QMP-only process (unusual): wait until QMP reports shut off.
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline && self.is_running(name) {
                std::thread::sleep(Duration::from_millis(100));
            }
            if self.is_running(name) {
                return Err(Error::User(format!(
                    "failed to confirm VM '{name}' stopped"
                )));
            }
        }
        self.clean_runtime_files(name);
        Ok(())
    }

    pub fn stop_and_wait(&self, name: &str, timeout: Duration) -> Result<()> {
        let _lock = self.lock_operation(name, "stop")?;
        if !self.is_running(name) {
            self.clean_runtime_files(name);
            return Ok(());
        }
        self.shutdown(name)?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !self.is_running(name) {
                self.clean_runtime_files(name);
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        if self.is_running(name) {
            println!("Graceful shutdown timed out; forcing power-off.");
            self.destroy(name)?;
        }
        if self.is_running(name) {
            return Err(Error::User(format!(
                "VM '{name}' is still running after force power-off"
            )));
        }
        self.clean_runtime_files(name);
        Ok(())
    }

    pub fn ipv4(&self, name: &str) -> Option<String> {
        let vm = self.load_config(name).ok()?;
        if !self.is_running(name) {
            return None;
        }
        if vm.network_mode == NetworkMode::None {
            return None;
        }
        if vm.network_mode == NetworkMode::Bridge
            && vm.static_ip.as_deref().is_some_and(|ip| !ip.is_empty())
        {
            return vm.static_ip;
        }
        if let Ok(mut agent) = self.qga_with_timeout(name, QGA_QUERY_TIMEOUT) {
            if agent.ping() {
                if let Ok(interfaces) = agent.interfaces() {
                    if let Some(ip) = qga::ipv4_addresses(&interfaces).into_iter().next() {
                        return Some(ip);
                    }
                }
            }
        }
        if vm.network_mode == NetworkMode::User {
            // QEMU user-mode networking uses a fixed guest address. Even
            // before the guest agent answers, SSH uses the loopback forward;
            // the guest IP is only informational.
            return Some("10.0.2.15".into());
        }
        arp_ip_for_mac(&vm.mac)
    }

    /// Where SSH should connect for this VM. In user mode this is the host
    /// loopback port forwarded to guest port 22; in bridge mode it is the
    /// guest IP; in none mode there is no SSH target.
    pub fn ssh_endpoint(&self, name: &str) -> Option<SshEndpoint> {
        let vm = self.load_config(name).ok()?;
        if !self.is_running(name) {
            return None;
        }
        match vm.network_mode {
            NetworkMode::User => {
                let port = vm.ssh_port?;
                Some(SshEndpoint {
                    host: "127.0.0.1".into(),
                    port: Some(port),
                })
            }
            NetworkMode::Bridge => self.ipv4(name).map(|host| SshEndpoint { host, port: None }),
            NetworkMode::None => None,
        }
    }

    pub fn vnc_endpoint(&self, name: &str) -> Option<VncEndpoint> {
        let ret = self.qmp(name, "query-vnc", None, QUICK_TIMEOUT).ok()?;
        if !ret.get("enabled").and_then(Value::as_bool).unwrap_or(false) {
            return None;
        }
        let service = ret.get("service").and_then(Value::as_str)?;
        let port: u16 = service.parse().ok()?;
        let display = port.checked_sub(5900)?;
        Some(VncEndpoint { display, port })
    }

    pub fn dominfo(&self, name: &str) -> Result<String> {
        self.require_defined(name)?;
        let vm = self.load_config(name)?;
        let state = self.state(name);
        let pid = if state == "shut off" {
            None
        } else {
            self.pid_is_ours(name)
        };
        let mut out = String::new();
        if let Some(id) = pid {
            out.push_str(&format!("Id:             {id}\n"));
        }
        out.push_str(&format!("Name:           {}\n", vm.name));
        out.push_str(&format!("UUID:           {}\n", vm.uuid));
        out.push_str("OS Type:        hvm\n");
        out.push_str(&format!("State:          {state}\n"));
        out.push_str(&format!("CPU(s):         {}\n", vm.cpus));
        out.push_str(&format!(
            "Max memory:     {} KiB\n",
            vm.memory_gb as u64 * 1024 * 1024
        ));
        out.push_str("Persistent:     yes\n");
        out.push_str(&format!(
            "Autostart:      {}\n",
            if vm.autostart { "enable" } else { "disable" }
        ));
        out.push_str(&format!("Distro:         {}\n", vm.distro));
        out.push_str(&format!(
            "Disk:           {}\n",
            self.paths(name).disk.display()
        ));
        out.push_str(&format!("MAC:            {}\n", vm.mac));
        match vm.network_mode {
            NetworkMode::User => {
                out.push_str("Network:        user (NAT, no bridge)\n");
                if let Some(port) = vm.ssh_port {
                    out.push_str(&format!("SSH target:     127.0.0.1:{port}\n"));
                }
            }
            NetworkMode::Bridge => {
                let bridge = vm
                    .bridge
                    .as_deref()
                    .filter(|b| !b.is_empty())
                    .unwrap_or(&self.cfg.network.bridge);
                out.push_str(&format!("Network:        bridge ({bridge})\n"));
            }
            NetworkMode::None => out.push_str("Network:        none\n"),
        }
        Ok(out)
    }

    pub fn update_config(&self, name: &str, f: impl FnOnce(&mut VmConfig)) -> Result<VmConfig> {
        self.require_defined(name)?;
        let _lock = self.lock_operation(name, "update config")?;
        let mut vm = self.load_config(name)?;
        f(&mut vm);
        self.save_config(&vm)?;
        Ok(vm)
    }

    /// Configure a systemd unit for autostart (best effort; no daemon).
    pub fn enable_autostart(&self, name: &str) -> Result<()> {
        util::require_name(name)?;
        let _lock = self.lock_operation(name, "autostart")?;
        if !Path::new("/run/systemd/system").exists() {
            return Ok(());
        }
        let unit_path = PathBuf::from(format!("/etc/systemd/system/vm-{name}.service"));
        let exe =
            std::env::current_exe().map_err(|e| Error::User(format!("resolve vm binary: {e}")))?;
        let mut cmdline = systemd_quote(&exe);
        if let Some(cfg_path) = &self.cfg.source_path {
            cmdline.push_str(" --config ");
            cmdline.push_str(&systemd_quote(cfg_path));
        }
        let unit = format!(
            "[Unit]\nDescription=vm VM {name}\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart={cmdline} start {name}\nExecStop={cmdline} stop --wait {name}\nTimeoutStopSec=90\nKillMode=control-group\n\n[Install]\nWantedBy=multi-user.target\n"
        );
        util::write_system_file(&unit_path, unit.as_bytes())?;
        let wants = PathBuf::from("/etc/systemd/system/multi-user.target.wants");
        fs::create_dir_all(&wants)?;
        let link = wants.join(format!("vm-{name}.service"));
        // Atomic symlink replacement: create a unique temp link in the same
        // directory, then rename over the old link.
        let tmp_link = wants.join(format!(
            ".vm-{name}.service.tmp-{}-{:08x}",
            std::process::id(),
            rand::random::<u32>()
        ));
        let _ = fs::remove_file(&tmp_link);
        std::os::unix::fs::symlink(&unit_path, &tmp_link)?;
        if let Err(e) = fs::rename(&tmp_link, &link) {
            let _ = fs::remove_file(&tmp_link);
            return Err(e.into());
        }
        systemd_daemon_reload();
        Ok(())
    }

    pub fn disable_autostart(&self, name: &str) -> Result<()> {
        util::require_name(name)?;
        let _lock = self.lock_operation(name, "autostart")?;
        let link = PathBuf::from(format!(
            "/etc/systemd/system/multi-user.target.wants/vm-{name}.service"
        ));
        let _ = fs::remove_file(link);
        let unit = PathBuf::from(format!("/etc/systemd/system/vm-{name}.service"));
        let _ = fs::remove_file(unit);
        systemd_daemon_reload();
        Ok(())
    }

    /// Return a connected guest agent or an error if the VM or agent is down.
    pub fn live_agent(&self, name: &str) -> Result<QgaClient> {
        self.require_running(name)?;
        let mut agent = self.qga(name)?;
        if agent.command("guest-ping", None).is_err() {
            return Err(Error::User(format!(
                "qemu-guest-agent is not responsive in '{name}'."
            )));
        }
        Ok(agent)
    }

    /// Create an external disk-only snapshot (overlay) of the running VM's disk.
    /// Requires a responsive guest agent and quiesces guest filesystems around
    /// the switch. The overlay becomes the active write layer; the original
    /// disk is frozen as its read-only backing file until committed.
    pub fn create_external_snapshot(&self, name: &str, overlay: &Path) -> Result<()> {
        util::require_name(name)?;
        let _lock = self.lock_operation(name, "live snapshot")?;
        self.recover_overlay(name)?;
        self.require_running(name)?;
        if overlay.exists() {
            return Err(Error::User(format!(
                "overlay {} already exists; refusing to remove a possibly active overlay. Stop the VM and run `vm start {name}` to recover it first.",
                overlay.display()
            )));
        }
        let mut agent = self.live_agent(name)?;
        agent.fsfreeze_freeze().map_err(|e| {
            Error::User(format!("guest filesystem freeze failed for '{name}': {e}"))
        })?;
        let res = self.qmp(
            name,
            "blockdev-snapshot-sync",
            Some(json!({
                "device": DISK_ID,
                "snapshot-file": overlay.to_string_lossy(),
                "format": "qcow2"
            })),
            Duration::from_secs(30),
        );
        let thaw = agent.fsfreeze_thaw();
        match res {
            Ok(_) => {
                thaw.map_err(|e| {
                    Error::User(format!(
                        "overlay created but guest filesystem thaw failed for '{name}': {e}\nGuest filesystems may still be frozen; run `vm ssh {name}` and `fsfreeze -u /` or reboot the guest."
                    ))
                })?;
                if let Err(e) = fs::set_permissions(overlay, fs::Permissions::from_mode(0o600)) {
                    eprintln!(
                        "warning: could not set mode 0600 on overlay {}: {e}",
                        overlay.display()
                    );
                }
                Ok(())
            }
            Err(e) => {
                // The QMP command may have timed out after QEMU applied the
                // snapshot. Only delete the overlay when QMP still answers
                // and confirms the VM is on its base disk; otherwise keep it
                // for recovery rather than tearing down a live backing file.
                let base_disk = self.paths(name).disk;
                let active = self.active_disk_path(name);
                let safe_to_remove = matches!(
                    &active,
                    Ok(Some(active_path))
                        if same_path(active_path, &base_disk)
                            && !same_path(active_path, overlay)
                );
                let kept = if safe_to_remove {
                    let _ = fs::remove_file(overlay);
                    false
                } else {
                    overlay.exists()
                };
                let suffix = if kept {
                    format!(
                        "\nOverlay {} was kept because its state is uncertain; stop the VM and run `vm start {name}` to recover before retrying.",
                        overlay.display()
                    )
                } else {
                    String::new()
                };
                match thaw {
                    Ok(()) => Err(Error::User(format!(
                        "live snapshot failed for '{name}': {e}{suffix}\n  - use --stop for the offline path."
                    ))),
                    Err(thaw_err) => Err(Error::User(format!(
                        "live snapshot failed for '{name}': {e}; guest filesystem thaw also failed: {thaw_err}{suffix}\nGuest filesystems may still be frozen; run `vm ssh {name}` and `fsfreeze -u /` or reboot the guest."
                    ))),
                }
            }
        }
    }

    /// Copy a file (e.g. UEFI NVRAM) while briefly pausing a running VM so the
    /// copy is consistent. Resumes the VM on every path where it was paused.
    pub fn copy_file_while_paused(&self, name: &str, src: &Path, dst: &Path) -> Result<()> {
        let _lock = self.lock_operation(name, "copy paused")?;
        self.require_running(name)?;
        let status = self
            .qmp(name, "query-status", None, QMP_TIMEOUT)?
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let paused_by_us = if status == "running" {
            self.qmp(name, "stop", None, QMP_TIMEOUT)?;
            true
        } else {
            false
        };
        let copy_res = fs::copy(src, dst).map_err(Error::from);
        if copy_res.is_ok() {
            let _ = fs::set_permissions(dst, fs::Permissions::from_mode(0o600));
        }
        let resume_res = if paused_by_us {
            self.qmp(name, "cont", None, QMP_TIMEOUT)
        } else {
            Ok(Value::Null)
        };
        match (copy_res, resume_res) {
            (Ok(_), Ok(_)) => Ok(()),
            (Err(e), Ok(_)) => Err(e),
            (Ok(_), Err(e)) => Err(Error::User(format!(
                "copied {} but failed to resume VM '{name}': {e}",
                src.display()
            ))),
            (Err(copy_err), Err(cont_err)) => Err(Error::User(format!(
                "failed to copy {} ({copy_err}) and failed to resume VM '{name}' ({cont_err})",
                src.display()
            ))),
        }
    }

    /// Merge the active overlay back into `base` and pivot the VM to it.
    /// On failure the overlay is left in place and a loud error is returned.
    pub fn commit_overlay(&self, name: &str, base: &Path, top: &Path) -> Result<()> {
        let _lock = self.lock_operation(name, "commit overlay")?;
        let job_id = format!(
            "vmcommit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        self.qmp(
            name,
            "block-commit",
            Some(json!({
                "device": DISK_ID,
                "base": base.to_string_lossy(),
                "top": top.to_string_lossy(),
                "job-id": job_id
            })),
            Duration::from_secs(30),
        )?;

        let deadline = Instant::now() + Duration::from_secs(600);
        let mut complete_sent = false;
        loop {
            let jobs = self.qmp(name, "query-block-jobs", None, Duration::from_secs(10))?;
            let job = jobs.as_array().and_then(|arr| {
                arr.iter()
                    .find(|j| j.get("device").and_then(Value::as_str) == Some(job_id.as_str()))
            });
            let Some(job) = job else {
                break;
            };
            if job.get("ready").and_then(Value::as_bool) == Some(true) && !complete_sent {
                self.qmp(
                    name,
                    "block-job-complete",
                    Some(json!({ "device": job_id })),
                    SNAPSHOT_TIMEOUT,
                )?;
                complete_sent = true;
            }
            if Instant::now() >= deadline {
                return Err(Error::User(format!(
                    "live commit timed out for '{name}'. The VM is still running on overlay {}; recover manually before deleting it.",
                    top.display()
                )));
            }
            std::thread::sleep(Duration::from_millis(150));
        }

        // Verify the active disk really pivoted back to the base file.
        let active = self.active_disk_path(name)?;
        let base_canon = fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
        let active_canon = active
            .as_deref()
            .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
        if active_canon.as_deref() != Some(base_canon.as_path()) {
            return Err(Error::User(format!(
                "live commit finished but VM '{name}' is not on base disk {} (active: {}). Overlay {} left in place; do not delete it.",
                base.display(),
                active
                    .as_deref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "unknown".into()),
                top.display()
            )));
        }
        let _ = fs::remove_file(top);
        Ok(())
    }

    fn active_disk_path(&self, name: &str) -> Result<Option<PathBuf>> {
        let ret = self.qmp(name, "query-block", None, QMP_TIMEOUT)?;
        let Some(arr) = ret.as_array() else {
            return Ok(None);
        };
        for entry in arr {
            if entry.get("device").and_then(Value::as_str) != Some(DISK_ID) {
                continue;
            }
            if let Some(filename) = entry
                .get("inserted")
                .and_then(|i| i.get("image"))
                .and_then(|i| i.get("filename"))
                .and_then(Value::as_str)
            {
                return Ok(Some(PathBuf::from(filename)));
            }
        }
        Ok(None)
    }

    // ── snapshots ───────────────────────────────────────────────────────────

    pub fn snapshot_list(&self, name: &str) -> Result<Vec<String>> {
        self.require_defined(name)?;
        let _lock = self.lock_operation(name, "snapshots")?;
        self.recover_overlay(name)?;
        if self.is_running(name) {
            let out = self.human_monitor(name, "info snapshots")?;
            Ok(parse_hmp_snapshots(&out))
        } else {
            let disk = self.paths(name).disk;
            let img = self.qemu_img_bin();
            let out = cmd::run(&img, ["snapshot", "-l", disk.to_string_lossy().as_ref()])?;
            Ok(parse_qemu_img_snapshots(&out))
        }
    }

    pub fn snapshot_create(&self, name: &str, snap: &str, quiesce: bool) -> Result<()> {
        self.require_defined(name)?;
        let _lock = self.lock_operation(name, "snapshot create")?;
        validate_snapshot_name(snap)?;
        let existing = self.snapshot_list(name)?;
        if existing.iter().any(|s| s == snap) {
            return Err(Error::User(format!(
                "snapshot '{snap}' already exists on '{name}'."
            )));
        }
        if self.is_running(name) {
            let vm = self.load_config(name)?;
            if vm.uefi || crate::arch::is_arm() {
                return Err(Error::User(format!(
                    "running snapshots are not supported for UEFI VM '{name}' because QEMU cannot snapshot writable pflash NVRAM. Stop the VM and run `vm snap create {name} {snap}` for a disk-only snapshot, or use clone/export."
                )));
            }
            let mut agent = if quiesce {
                Some(self.live_agent(name)?)
            } else {
                None
            };
            if let Some(a) = agent.as_mut() {
                a.fsfreeze_freeze()?;
            }
            let res = self.human_monitor_checked(name, &format!("savevm {snap}"));
            let thaw = agent.as_mut().map(|a| a.fsfreeze_thaw());
            match (res, thaw) {
                (Ok(_), Some(Err(e))) => Err(Error::User(format!(
                    "snapshot '{snap}' created, but guest filesystem thaw failed: {e}\nGuest filesystems may still be frozen; run `vm ssh {name}` and `fsfreeze -u /` or reboot the guest."
                ))),
                (Ok(_), _) => Ok(()),
                (Err(e), Some(Err(thaw_err))) => Err(Error::User(format!(
                    "{e}; guest filesystem thaw also failed: {thaw_err}\nGuest filesystems may still be frozen."
                ))),
                (Err(e), _) => Err(e),
            }
        } else {
            if quiesce {
                return Err(Error::User(
                    "--quiesce requires a running VM with qemu-guest-agent.".into(),
                ));
            }
            let disk = self.paths(name).disk;
            let img = self.qemu_img_bin();
            cmd::run_inherit(
                &img,
                ["snapshot", "-c", snap, disk.to_string_lossy().as_ref()],
            )
        }
    }

    pub fn snapshot_revert(&self, name: &str, snap: &str, running: bool) -> Result<()> {
        self.require_defined(name)?;
        let _lock = self.lock_operation(name, "snapshot revert")?;
        validate_snapshot_name(snap)?;
        self.recover_overlay(name)?;
        if self.is_running(name) {
            let vm = self.load_config(name)?;
            if vm.uefi || crate::arch::is_arm() {
                return Err(Error::User(format!(
                    "running snapshot revert is not supported for UEFI VM '{name}' because QEMU cannot restore writable pflash NVRAM. Stop the VM and retry."
                )));
            }
            let out = self.human_monitor(name, "info snapshots")?;
            if !parse_hmp_snapshots(&out).iter().any(|s| s == snap) {
                return Err(Error::User(format!(
                    "snapshot '{snap}' not found on '{name}'."
                )));
            }
            self.human_monitor_checked(name, &format!("loadvm {snap}"))?;
            if running {
                self.qmp(name, "cont", None, QMP_TIMEOUT)?;
            }
            Ok(())
        } else {
            let disk = self.paths(name).disk;
            let img = self.qemu_img_bin();
            cmd::run_inherit(
                &img,
                ["snapshot", "-a", snap, disk.to_string_lossy().as_ref()],
            )?;
            if running {
                self.start(name)?;
            }
            Ok(())
        }
    }

    pub fn snapshot_delete(&self, name: &str, snap: &str) -> Result<()> {
        self.require_defined(name)?;
        let _lock = self.lock_operation(name, "snapshot delete")?;
        validate_snapshot_name(snap)?;
        self.recover_overlay(name)?;
        if self.is_running(name) {
            let out = self.human_monitor(name, "info snapshots")?;
            if !parse_hmp_snapshots(&out).iter().any(|s| s == snap) {
                return Err(Error::User(format!(
                    "snapshot '{snap}' not found on '{name}'."
                )));
            }
            self.human_monitor_checked(name, &format!("delvm {snap}"))
                .map(|_| ())
        } else {
            let disk = self.paths(name).disk;
            let img = self.qemu_img_bin();
            cmd::run(
                &img,
                ["snapshot", "-d", snap, disk.to_string_lossy().as_ref()],
            )
            .map(|_| ())
        }
    }

    // ── QEMU argv + firmware ────────────────────────────────────────────────

    fn prepare_firmware(&self, vm: &VmConfig, paths: &VmPaths) -> Result<(PathBuf, PathBuf)> {
        let (code, vars_template) = resolve_firmware(self.cfg)?;
        if !paths.nvram.exists() {
            util::ensure_private_dir(&paths.ci_dir)?;
            fs::copy(&vars_template, &paths.nvram).map_err(|e| {
                Error::User(format!(
                    "cannot copy UEFI vars {} -> {}: {e}",
                    vars_template.display(),
                    paths.nvram.display()
                ))
            })?;
            fs::set_permissions(&paths.nvram, fs::Permissions::from_mode(0o600))?;
        }
        let _ = vm;
        Ok((code, paths.nvram.clone()))
    }

    fn build_qemu_args(
        &self,
        vm: &VmConfig,
        paths: &VmPaths,
        vnc_port: u16,
        firmware: Option<&(PathBuf, PathBuf)>,
    ) -> Result<Vec<String>> {
        let accel = self.cfg.qemu.accel.trim();
        let accel = if accel.is_empty() { "kvm" } else { accel };
        let is_arm = crate::arch::is_arm();
        let mut args: Vec<String> = Vec::new();

        let mut push = |a: &str| args.push(a.to_string());
        push("-name");
        push(&format!("guest={}", vm.name));
        if is_arm {
            push("-machine");
            push("virt");
        } else if vm.uefi {
            push("-machine");
            push("q35");
        }
        push("-accel");
        push(accel);
        push("-cpu");
        if accel != "kvm" {
            push("max");
        } else if is_arm || vm.nested {
            push("host");
        } else {
            push("host,-vmx,-svm");
        }
        push("-smp");
        push(&vm.cpus.to_string());
        push("-m");
        push(&format!("{}M", vm.memory_gb as u64 * 1024));
        push("-boot");
        push("order=c");

        args.push("-drive".into());
        args.push(format!(
            "file={},if=virtio,format=qcow2,id={DISK_ID}",
            paths.disk.display()
        ));
        if is_arm {
            // arm `virt` has no IDE bus: attach the seed ISO through virtio-scsi
            // and provide a virtio-gpu device for the VNC console.
            args.push("-device".into());
            args.push("virtio-scsi-pci,id=scsi0".into());
            args.push("-drive".into());
            args.push(format!(
                "if=none,id=cd0,media=cdrom,readonly=on,format=raw,file={}",
                paths.seed_iso.display()
            ));
            args.push("-device".into());
            args.push("scsi-cd,drive=cd0,bus=scsi0.0".into());
            args.push("-device".into());
            args.push("virtio-gpu-pci".into());
        } else {
            args.push("-drive".into());
            args.push(format!(
                "file={},media=cdrom,readonly=on,format=raw",
                paths.seed_iso.display()
            ));
        }

        let net = match vm.network_mode {
            NetworkMode::Bridge => {
                let bridge = self.bridge_for(vm)?;
                network_args(vm.network_mode, Some(&bridge), None, &vm.mac)?
            }
            NetworkMode::User => network_args(vm.network_mode, None, vm.ssh_port, &vm.mac)?,
            NetworkMode::None => network_args(vm.network_mode, None, None, &vm.mac)?,
        };
        args.extend(net);

        if let Some((code, vars)) = firmware {
            args.push("-drive".into());
            args.push(format!(
                "if=pflash,format=raw,readonly=on,file={}",
                code.display()
            ));
            args.push("-drive".into());
            args.push(format!("if=pflash,format=raw,file={}", vars.display()));
        }

        args.push("-chardev".into());
        args.push(format!(
            "socket,id=qga0,path={},server=on,wait=off",
            paths.qga.display()
        ));
        args.push("-device".into());
        args.push("virtio-serial-pci,id=virtio-serial0".into());
        args.push("-device".into());
        args.push(
            "virtserialport,chardev=qga0,name=org.qemu.guest_agent.0,bus=virtio-serial0.0".into(),
        );

        args.push("-chardev".into());
        args.push(format!(
            "socket,id=ser0,path={},server=on,wait=off",
            paths.serial.display()
        ));
        args.push("-serial".into());
        args.push("chardev:ser0".into());

        let vnc_bind = if vm.vnc_bind.is_empty() {
            "127.0.0.1"
        } else {
            vm.vnc_bind.as_str()
        };
        // VNC bind is validated by pick_vnc_port before we get here.
        args.push("-vnc".into());
        args.push(format!("{vnc_bind}:{}", vnc_port.saturating_sub(5900)));

        args.push("-qmp".into());
        args.push(format!("unix:{},server=on,wait=off", paths.qmp.display()));
        args.push("-monitor".into());
        args.push("none".into());
        args.push("-pidfile".into());
        args.push(paths.pid.display().to_string());
        args.push("-daemonize".into());
        Ok(args)
    }
}

/// Build the QEMU `-netdev`/`-device` arguments for a network mode.
pub fn network_args(
    mode: NetworkMode,
    bridge: Option<&str>,
    ssh_port: Option<u16>,
    mac: &str,
) -> Result<Vec<String>> {
    match mode {
        NetworkMode::User => {
            let port = ssh_port.ok_or_else(|| {
                Error::User("user networking requires an SSH forward port".into())
            })?;
            if port == 0 {
                return Err(Error::User("user networking SSH port must be > 0".into()));
            }
            Ok(vec![
                "-netdev".into(),
                format!("user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:22"),
                "-device".into(),
                format!("virtio-net-pci,netdev=net0,mac={mac}"),
            ])
        }
        NetworkMode::Bridge => {
            let bridge = bridge.unwrap_or_default().trim();
            validate_bridge_name(bridge)?;
            Ok(vec![
                "-netdev".into(),
                format!("bridge,id=net0,br={bridge}"),
                "-device".into(),
                format!("virtio-net-pci,netdev=net0,mac={mac}"),
            ])
        }
        NetworkMode::None => Ok(vec!["-nic".into(), "none".into()]),
    }
}

pub fn validate_bridge_name(bridge: &str) -> Result<()> {
    if bridge.is_empty()
        || bridge.len() > 15
        || !bridge
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(Error::User(format!(
            "invalid network bridge name '{bridge}'"
        )));
    }
    Ok(())
}

/// QEMU's bridge helper reads `/etc/qemu/bridge.conf` even when qemu runs as
/// root. Ensure our configured bridge is allowed so a fresh host works without
/// manual setup. Serialized with a lock file and written atomically so
/// concurrent starts cannot lose each other's `allow` lines.
fn ensure_bridge_acl(bridge: &str) -> Result<()> {
    validate_bridge_name(bridge)?;
    let _lock = util::FileLock::acquire(Path::new("/etc/qemu/.bridge.conf.lock"))?;
    let path = Path::new("/etc/qemu/bridge.conf");
    let existing = fs::read_to_string(path).unwrap_or_default();
    let allowed = existing.lines().any(|line| {
        let t = line.trim();
        t == "allow all" || t == format!("allow {bridge}")
    });
    if allowed {
        return Ok(());
    }
    let mut content = existing;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(&format!("allow {bridge}\n"));
    util::write_file_atomic(path, content.as_bytes(), 0o644)?;
    Ok(())
}

fn systemd_daemon_reload() {
    if Path::new("/run/systemd/system").exists() {
        let _ = cmd::run("systemctl", ["daemon-reload"]);
    }
}

fn systemd_quote(path: &Path) -> String {
    let s = path.to_string_lossy();
    if s.chars()
        .all(|c| !c.is_whitespace() && c != '"' && c != '\\')
    {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn random_bytes(n: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut out = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut out);
    out
}

fn random_uuid() -> String {
    let b = random_bytes(16);
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Generate a fresh UUID (used by import/rename).
pub fn fresh_uuid() -> String {
    random_uuid()
}

/// Generate a fresh locally-administered QEMU MAC address.
pub fn fresh_mac() -> String {
    let b = random_bytes(3);
    format!("52:54:00:{:02x}:{:02x}:{:02x}", b[0], b[1], b[2])
}

fn random_mac() -> String {
    fresh_mac()
}

/// True when UEFI firmware files (configured or default) exist for this host.
pub fn firmware_paths_available(cfg: &Config) -> bool {
    resolve_firmware(cfg).is_ok()
}

fn pick_vnc_port(bind: &str) -> Result<u16> {
    let host = match bind {
        "" | "0.0.0.0" | "::" => "0.0.0.0",
        other => other,
    };
    for port in 5900..=5999u16 {
        let addr = format!("{host}:{port}");
        if TcpListener::bind(&addr).is_ok() {
            return Ok(port);
        }
    }
    Err(Error::User(format!(
        "no free VNC port in 5900-5999 on {host}"
    )))
}

/// A pidfd pins the identity of a specific QEMU process so kill/wait can never
/// hit an unrelated process if the numeric PID is reused.
struct PidFd(i32);

impl PidFd {
    fn open(pid: u32) -> Option<Self> {
        // SAFETY: pidfd_open(2) only creates a file descriptor; no pointers.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
        if fd < 0 {
            None
        } else {
            Some(Self(fd as i32))
        }
    }

    fn send_signal(&self, sig: i32) -> Result<()> {
        // SAFETY: pidfd_send_signal(2) takes an optional siginfo pointer; null
        // is allowed and we pass no shared mutable state.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.0,
                sig,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            Ok(())
        } else {
            Err(Error::User(format!("pidfd_send_signal failed: {err}")))
        }
    }

    fn exited(&self) -> bool {
        let mut pfd = libc::pollfd {
            fd: self.0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll(2) reads/writes the single pollfd we own.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        rc > 0 && (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0
    }

    fn wait_exit(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.exited() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for PidFd {
    fn drop(&mut self) {
        // SAFETY: closing a file descriptor we own.
        unsafe {
            libc::close(self.0);
        }
    }
}

fn kill_pid(pid: u32) -> Result<()> {
    // SAFETY: kill(2) is safe to call with any pid; callers verify identity.
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(Error::User(format!("could not kill pid {pid}: {err}")))
    }
}

/// Wait until `pid` is no longer the verified QEMU process for `name`.
/// Returns true when it exited (or the PID no longer matches our QEMU).
fn wait_for_exit_verified(vm: &Vm<'_>, name: &str, pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if vm.pid_is_ours(name) != Some(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn read_lock_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
}

fn busy_message(name: &str, purpose: &str, pid: Option<u32>) -> String {
    match pid {
        Some(pid) => format!(
            "VM '{name}' is busy: another {purpose} operation is already running (pid {pid})."
        ),
        None => format!("VM '{name}' is busy: another {purpose} operation is already running."),
    }
}

fn try_flock_exclusive(file: &File) -> Result<bool> {
    // SAFETY: flock(2) operates on a valid open file descriptor.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::WouldBlock || err.raw_os_error() == Some(libc::EAGAIN) {
        Ok(false)
    } else {
        Err(err.into())
    }
}

fn port_is_free(host: &str, port: u16) -> bool {
    if port == 0 {
        return false;
    }
    TcpListener::bind(format!("{host}:{port}")).is_ok()
}

fn pick_loopback_port() -> Result<u16> {
    for port in 2222..=2999u16 {
        if port_is_free("127.0.0.1", port) {
            return Ok(port);
        }
    }
    Err(Error::User(
        "no free local SSH forward port in 2222-2999. Stop another VM or free a port.".into(),
    ))
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

fn resolve_firmware(cfg: &Config) -> Result<(PathBuf, PathBuf)> {
    if let (Some(code), Some(vars)) = (&cfg.qemu.firmware_code, &cfg.qemu.firmware_vars) {
        if code.exists() && vars.exists() {
            return Ok((code.clone(), vars.clone()));
        }
        return Err(Error::User(format!(
            "configured UEFI firmware files not found: code={}, vars={}",
            code.display(),
            vars.display()
        )));
    }
    let candidates: &[(&str, &str)] = if crate::arch::is_arm() {
        &[
            (
                "/usr/share/AAVMF/AAVMF_CODE.fd",
                "/usr/share/AAVMF/AAVMF_VARS.fd",
            ),
            (
                "/usr/share/AAVMF/AAVMF_CODE.ms.fd",
                "/usr/share/AAVMF/AAVMF_VARS.ms.fd",
            ),
            (
                "/usr/share/edk2/aarch64/QEMU_EFI-pflash.raw",
                "/usr/share/edk2/aarch64/QEMU_VARS-pflash.raw",
            ),
            (
                "/usr/share/qemu/edk2-aarch64-code.fd",
                "/usr/share/qemu/edk2-arm-vars.fd",
            ),
        ]
    } else {
        &[
            (
                "/usr/share/OVMF/OVMF_CODE_4M.fd",
                "/usr/share/OVMF/OVMF_VARS_4M.fd",
            ),
            (
                "/usr/share/OVMF/OVMF_CODE.fd",
                "/usr/share/OVMF/OVMF_VARS.fd",
            ),
            (
                "/usr/share/ovmf/OVMF_CODE.fd",
                "/usr/share/ovmf/OVMF_VARS.fd",
            ),
            (
                "/usr/share/edk2/ovmf/OVMF_CODE.fd",
                "/usr/share/edk2/ovmf/OVMF_VARS.fd",
            ),
            (
                "/usr/share/edk2/x64/OVMF_CODE.4m.fd",
                "/usr/share/edk2/x64/OVMF_VARS.4m.fd",
            ),
        ]
    };
    for (code, vars) in candidates {
        if Path::new(code).exists() && Path::new(vars).exists() {
            return Ok((PathBuf::from(code), PathBuf::from(vars)));
        }
    }
    Err(Error::User(
        "UEFI firmware not found. Install OVMF/edk2 firmware (e.g. `ovmf` on Debian/Ubuntu, `edk2-ovmf` on Fedora, `qemu-efi-aarch64` on arm64) or set qemu.firmware_code/firmware_vars in config.yml."
            .into(),
    ))
}

fn arp_ip_for_mac(mac: &str) -> Option<String> {
    let raw = fs::read_to_string("/proc/net/arp").ok()?;
    let needle = mac.to_ascii_lowercase();
    for line in raw.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        if cols[3].eq_ignore_ascii_case(&needle) {
            let ip = cols[0];
            if ip != "0.0.0.0" && !ip.starts_with("127.") && !ip.starts_with("169.254.") {
                return Some(ip.to_string());
            }
        }
    }
    None
}

/// Snapshot names are passed to the human monitor; restrict to safe chars.
pub fn validate_snapshot_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 128 {
        return Err(Error::User("invalid snapshot name".into()));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(Error::User(format!(
            "invalid snapshot name '{name}': use letters, digits, . - _"
        )));
    }
    Ok(())
}

/// Parse `info snapshots` from the QEMU human monitor.
pub fn parse_hmp_snapshots(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty()
            || t.starts_with("List of")
            || t.starts_with("There is no snapshot")
            || t.starts_with("No snapshots")
        {
            continue;
        }
        let mut cols = t.split_whitespace();
        let Some(id) = cols.next() else { continue };
        if id == "ID" {
            continue;
        }
        if id != "--" && !id.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Some(tag) = cols.next() else { continue };
        out.push(tag.to_string());
    }
    out
}

/// Parse `qemu-img snapshot -l` output.
pub fn parse_qemu_img_snapshots(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty()
            || t.starts_with("Snapshot list")
            || t.starts_with("ID")
            || t.starts_with("No snapshots")
        {
            continue;
        }
        let mut cols = t.split_whitespace();
        let Some(id) = cols.next() else { continue };
        if !id.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Some(tag) = cols.next() else { continue };
        out.push(tag.to_string());
    }
    out
}
