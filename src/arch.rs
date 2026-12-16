//! Host architecture detection. vm runs on amd64 and arm64 Linux hosts;
//! per-arch differences (qemu binary name, `--machine`, UEFI
//! requirement) consult the helpers here.

use std::sync::OnceLock;

/// Cached machine arch from `uname(2)` (no subprocess), normalized to a
/// Linux-style arch name. Falls back to `std::env::consts::ARCH`.
///
/// Normalization rules:
///   - `arm64` (macOS, FreeBSD) → `aarch64` (Linux)
///   - everything else returned verbatim.
pub fn host() -> &'static str {
    static H: OnceLock<String> = OnceLock::new();
    H.get_or_init(|| {
        let mut uts = std::mem::MaybeUninit::<libc::utsname>::zeroed();
        // SAFETY: uname(2) writes the utsname struct; we only read it after
        // a successful return (0). The buffer is properly aligned and sized.
        let ok = unsafe { libc::uname(uts.as_mut_ptr()) } == 0;
        let raw = if ok {
            // SAFETY: utsname was initialized by a successful uname(2) and
            // machine is a NUL-terminated C string.
            let uts = unsafe { uts.assume_init() };
            let bytes: Vec<u8> = uts
                .machine
                .iter()
                .take_while(|c| **c != 0)
                .map(|c| *c as u8)
                .collect();
            String::from_utf8_lossy(&bytes).trim().to_string()
        } else {
            String::new()
        };
        let raw = if raw.is_empty() {
            std::env::consts::ARCH.to_string()
        } else {
            raw
        };
        match raw.as_str() {
            "arm64" => "aarch64".to_string(),
            _ => raw,
        }
    })
    .as_str()
}

/// The `qemu-system-*` binary expected on this host.
pub fn qemu_system_bin() -> &'static str {
    match host() {
        "aarch64" | "arm64" => "qemu-system-aarch64",
        _ => "qemu-system-x86_64",
    }
}

/// `true` when ARM, where UEFI is mandatory (no SeaBIOS on aarch64).
pub fn is_arm() -> bool {
    matches!(host(), "aarch64" | "arm64")
}
