use crate::error::{Error, Result};
use rand::Rng;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::Path;

// ── name & username validation ────────────────────────────────────────────────

/// VM name rules (kept permissive but safe for files, YAML, and QEMU).
pub fn valid_vm_name(s: &str) -> bool {
    let mut cs = s.chars();
    match cs.next() {
        Some(c) if c.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    cs.all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
}

/// Linux username: lowercase, start [a-z_], <=32 chars.
pub fn valid_username(s: &str) -> bool {
    if s.is_empty() || s.len() > 32 {
        return false;
    }
    let mut cs = s.chars();
    match cs.next() {
        Some(c) if c.is_ascii_lowercase() || c == '_' => {}
        _ => return false,
    }
    cs.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Generate "vm" + 6 lowercase alphanumerics. Always valid as a Linux username.
pub fn random_username() -> String {
    const CHARSET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::thread_rng();
    let s: String = (0..6)
        .map(|_| CHARSET[rng.gen_range(0..CHARSET.len())] as char)
        .collect();
    format!("vm{s}")
}

pub fn require_name(name: &str) -> Result<()> {
    if !valid_vm_name(name) {
        return Err(Error::User(format!(
            "invalid VM name '{name}'. Use letters, digits, . - _ and start alnum."
        )));
    }
    Ok(())
}

pub fn require_username(u: &str) -> Result<()> {
    if !valid_username(u) {
        return Err(Error::User(format!(
            "invalid username '{u}'. Lowercase, start [a-z_], max 32 chars."
        )));
    }
    Ok(())
}

// ── password ──────────────────────────────────────────────────────────────────

/// SHA-512 crypt of a plaintext password (compatible with /etc/shadow and cloud-init).
pub fn hash_password(plain: &str) -> Result<String> {
    use sha_crypt::{sha512_simple, Sha512Params};
    let params = Sha512Params::new(5000)
        .map_err(|e| Error::User(format!("password hash setup failed: {e:?}")))?;
    sha512_simple(plain, &params).map_err(|e| Error::User(format!("password hash failed: {e:?}")))
}

// ── root check ────────────────────────────────────────────────────────────────

extern "C" {
    fn geteuid() -> u32;
}

/// True when the current process is running with effective UID 0.
pub fn is_root() -> bool {
    // SAFETY: geteuid() is always safe; no preconditions, no side effects.
    unsafe { geteuid() == 0 }
}

// ── interactive prompts ───────────────────────────────────────────────────────

/// Ask the user a free-text question and return their answer (or `default` if blank).
pub fn prompt(question: &str, default: &str) -> String {
    print!("  {question} [{default}]: ");
    io::stdout().flush().ok();
    let mut line = String::new();
    io::stdin().read_line(&mut line).ok();
    let t = line.trim();
    if t.is_empty() {
        default.to_string()
    } else {
        t.to_string()
    }
}

/// Ask a yes/no question. Empty input returns `default`.
pub fn prompt_bool(question: &str, default: bool) -> bool {
    let hint = if default { "Y/n" } else { "y/N" };
    print!("  {question} [{hint}]: ");
    io::stdout().flush().ok();
    let mut line = String::new();
    io::stdin().read_line(&mut line).ok();
    match line.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => true,
        "n" | "no" => false,
        _ => default,
    }
}

/// Ask for a u32. Re-prompts on parse error. Empty input returns `default`.
pub fn prompt_u32(question: &str, default: u32) -> u32 {
    loop {
        print!("  {question} [{default}]: ");
        io::stdout().flush().ok();
        let mut line = String::new();
        io::stdin().read_line(&mut line).ok();
        let t = line.trim();
        if t.is_empty() {
            return default;
        }
        match t.parse::<u32>() {
            Ok(n) => return n,
            Err(_) => println!("  Please enter a number."),
        }
    }
}

// ── size parsing ──────────────────────────────────────────────────────────────

/// Parse a human-friendly size string into MB. Accepts `M`, `MB`, `G`, `GB`
/// suffixes (case-insensitive). Plain integers (no suffix) are rejected —
/// callers should always be explicit about the unit so a misplaced `2`
/// can't quietly become 2 MB.
///
/// Examples: `"512M"` → 512, `"1G"` → 1024, `"2GB"` → 2048, `"100mb"` → 100.
pub fn parse_size_mb(s: &str) -> Result<u64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(Error::User("size is empty".into()));
    }
    let lower = trimmed.to_ascii_lowercase();
    let (digits, multiplier) = if let Some(num) = lower.strip_suffix("gb") {
        (num, 1024u64)
    } else if let Some(num) = lower.strip_suffix("mb") {
        (num, 1u64)
    } else if let Some(num) = lower.strip_suffix('g') {
        (num, 1024u64)
    } else if let Some(num) = lower.strip_suffix('m') {
        (num, 1u64)
    } else {
        return Err(Error::User(format!(
            "size '{s}' has no unit. Use M, MB, G, or GB (e.g. 512M, 1G, 2GB)."
        )));
    };
    let digits = digits.trim();
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(Error::User(format!(
            "size '{s}' is not a positive whole number with a unit."
        )));
    }
    let n: u64 = digits
        .parse()
        .map_err(|_| Error::User(format!("size '{s}' is out of range.")))?;
    if n == 0 {
        return Err(Error::User(format!(
            "size '{s}' must be greater than zero."
        )));
    }
    n.checked_mul(multiplier)
        .ok_or_else(|| Error::User(format!("size '{s}' overflowed.")))
}

/// Create a directory tree without changing permissions of existing parents.
pub fn ensure_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new().recursive(true).create(path)?;
    Ok(())
}

/// Create a directory tree and keep the final directory private (`0700`).
/// Use only for vm-owned data/runtime directories, never for arbitrary
/// parents such as `/tmp`, `/etc`, or `/etc/systemd/system`.
pub fn ensure_private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Create a fresh private (0700) temp directory under `parent` without ever
/// deleting a pre-existing directory. Random names + `create_dir` avoid
/// clobbering another process's staging directory.
pub fn create_private_temp_dir(parent: &Path, prefix: &str) -> Result<std::path::PathBuf> {
    ensure_private_dir(parent)?;
    let mut last_err = None;
    for _ in 0..16 {
        let dir = parent.join(format!(
            ".{prefix}-{}-{:08x}",
            std::process::id(),
            rand::random::<u32>()
        ));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {
                let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
                return Ok(dir);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                last_err = Some(e);
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(last_err
        .map(Error::from)
        .unwrap_or_else(|| Error::User("could not allocate a temporary directory".into())))
}

/// Write a file with an explicit Unix mode, creating missing parents with
/// default permissions (parents are never chmodded).
pub fn write_file_with_mode(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

/// Write a file with mode `0600` (overwriting any existing file).
pub fn write_private_file(path: &Path, data: &[u8]) -> Result<()> {
    write_file_with_mode(path, data, 0o600)
}

/// An exclusive advisory file lock held for as long as this guard lives.
/// Uses `flock(2)`, so the kernel releases it automatically if the process
/// dies — there is no stale-lock deletion race.
#[derive(Debug)]
pub struct FileLock {
    _file: File,
}

impl FileLock {
    /// Acquire an exclusive lock, blocking until available. Creates the lock
    /// file (mode 0600) if needed. Never deletes the lock file.
    pub fn acquire(path: &Path) -> Result<Self> {
        let file = open_lock_file(path)?;
        loop {
            // SAFETY: flock(2) operates on a valid open file descriptor; no
            // memory is shared or mutated.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if rc == 0 {
                return Ok(Self { _file: file });
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.into());
        }
    }

    /// Try to acquire an exclusive lock without blocking. Returns `Ok(None)`
    /// when another process/thread already holds it.
    pub fn try_acquire(path: &Path) -> Result<Option<Self>> {
        let file = open_lock_file(path)?;
        match try_flock(&file)? {
            true => Ok(Some(Self { _file: file })),
            false => Ok(None),
        }
    }
}

/// True when an existing lock file is currently held by some process.
/// Does not create the file.
pub fn is_file_locked(path: &Path) -> bool {
    let Ok(file) = OpenOptions::new().read(true).write(true).open(path) else {
        return false;
    };
    match try_flock(&file) {
        Ok(true) => false, // we acquired it, so nobody else held it; dropped now
        Ok(false) => true,
        Err(_) => false,
    }
}

fn open_lock_file(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            ensure_dir(parent)?;
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    Ok(file)
}

fn try_flock(file: &File) -> Result<bool> {
    // SAFETY: flock(2) operates on a valid open file descriptor.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    if err.kind() == io::ErrorKind::WouldBlock || err.raw_os_error() == Some(libc::EAGAIN) {
        return Ok(false);
    }
    Err(err.into())
}

/// Atomically write a file via a unique sibling temporary + rename.
/// Unique names avoid concurrent writers clobbering each other's temp file;
/// `create_new` avoids following a pre-existing symlink.
pub fn write_file_atomic(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::User(format!("path has no parent: {}", path.display())))?;
    ensure_dir(parent)?;
    let base = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let mut tmp = None;
    let mut file = None;
    for _ in 0..16 {
        let candidate = parent.join(format!(
            ".{base}.tmp-{}-{:08x}",
            std::process::id(),
            rand::random::<u32>()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&candidate)
        {
            Ok(f) => {
                tmp = Some(candidate);
                file = Some(f);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    let (tmp, mut file) = match (tmp, file) {
        (Some(tmp), Some(file)) => (tmp, file),
        _ => return Err(Error::User("could not allocate a temporary file".into())),
    };
    let write_res = (|| -> Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

/// Atomically write a private (`0600`) file.
pub fn write_private_atomic(path: &Path, data: &[u8]) -> Result<()> {
    write_file_atomic(path, data, 0o600)
}

/// Atomically write a systemd-style readable (`0644`) file.
pub fn write_system_file(path: &Path, data: &[u8]) -> Result<()> {
    write_file_atomic(path, data, 0o644)
}

/// Stricter "type the literal phrase" confirmation for destructive ops.
/// Returns true only if the user types `phrase` exactly (case-sensitive).
pub fn confirm_phrase(question: &str, phrase: &str) -> bool {
    print!("{question} ");
    io::stdout().flush().ok();
    let mut line = String::new();
    io::stdin().read_line(&mut line).ok();
    line.trim() == phrase
}
