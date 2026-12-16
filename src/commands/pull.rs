use crate::config::Config;
use crate::error::{Error, Result};
use crate::util::FileLock;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// `vm pull ...`: pull/update explicit distros, or all missing/updated
/// images for this architecture with `--all`.
pub fn run(cfg: &Config, distros: &[String], all: bool, force: bool) -> Result<()> {
    if distros.is_empty() && !all {
        return Err(Error::User(
            "specify a distro (e.g. `vm pull debian:13`) or `--all`.".into(),
        ));
    }
    if !distros.is_empty() && all {
        return Err(Error::User(
            "use either explicit distro names or --all, not both".into(),
        ));
    }
    cfg.ensure_dirs()?;
    if all {
        return pull_all(cfg, force);
    }

    let mut failed: Vec<(String, String)> = Vec::new();
    for distro in distros {
        match pull_one(cfg, distro) {
            Ok(()) => println!("Ready: {}", cfg.image_path(distro)?.display()),
            Err(e) => {
                eprintln!("  {} {distro}: {e}", crate::style::err("✗"));
                failed.push((distro.clone(), e.to_string()));
            }
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(Error::User(format!(
            "{} of {} pull(s) failed: {}",
            failed.len(),
            distros.len(),
            failed
                .iter()
                .map(|(d, _)| d.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )))
    }
}

fn pull_all(cfg: &Config, force: bool) -> Result<()> {
    let host = crate::arch::host();
    let keys: Vec<String> = cfg.distros.keys().cloned().collect();
    let mut pulled = 0usize;
    let mut skipped = 0usize;
    let mut failed: Vec<(String, String)> = Vec::new();
    for key in keys {
        let d = &cfg.distros[&key];
        let Ok((image, _)) = d.variant_for(host) else {
            continue;
        };
        let dest = cfg.paths.images.join(image);
        if dest.exists() && !force {
            println!(
                "  {} {key} (already present; use --force to re-download)",
                crate::style::dim("·")
            );
            skipped += 1;
            continue;
        }
        println!(
            "{} {key}:",
            if dest.exists() { "Updating" } else { "Pulling" }
        );
        match pull_one(cfg, &key) {
            Ok(()) => pulled += 1,
            Err(e) => {
                eprintln!("  {} {key}: {e}", crate::style::err("✗"));
                failed.push((key, e.to_string()));
            }
        }
    }
    println!(
        "{} pulled {pulled}, skipped {skipped}, failed {}",
        if failed.is_empty() {
            crate::style::ok("✓")
        } else {
            crate::style::warn("!")
        },
        failed.len()
    );
    if failed.is_empty() {
        Ok(())
    } else {
        Err(Error::User(format!(
            "{} image pull(s) failed: {}",
            failed.len(),
            failed
                .iter()
                .map(|(d, _)| d.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )))
    }
}

/// Atomic, locked download for a single distro: stream into a unique
/// temp sibling, verify the byte count when Content-Length is known, then
/// rename into place. Existing VMs are unaffected because their disks are
/// full copies; replacing a base image only affects future `vm create`s.
pub fn pull_one(cfg: &Config, distro: &str) -> Result<()> {
    cfg.ensure_dirs()?;
    let url = cfg.image_url(distro)?;
    let dest = cfg.image_path(distro)?;
    let image_name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| Error::User(format!("invalid image path {}", dest.display())))?;
    if dest.exists() {
        println!("Updating {distro}:");
    } else {
        println!("Pulling {distro}:");
    }
    println!("  {url}");
    println!("  -> {}", dest.display());

    // Serialize concurrent pulls/updates of the same base image.
    let lock_path = cfg.paths.images.join(format!(".{image_name}.lock"));
    let _lock = FileLock::acquire(&lock_path)?;

    let tmp = unique_partial_path(&dest);
    if let Err(e) = download_with_progress(&url, &tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(Error::User(format!(
            "download failed for {distro}: {e}; {} is unchanged.",
            dest.display()
        )));
    }
    if let Err(e) = fs::rename(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o600));
    // Best-effort directory fsync so the rename is durable.
    if let Ok(dir) = fs::File::open(&cfg.paths.images) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn unique_partial_path(dest: &Path) -> PathBuf {
    let name = dest.file_name().and_then(|s| s.to_str()).unwrap_or("image");
    dest.with_file_name(format!(
        ".{name}.partial-{}-{:08x}",
        std::process::id(),
        rand::random::<u32>()
    ))
}

/// HTTP GET + stream to disk with a single-line progress indicator.
fn download_with_progress(url: &str, dest: &Path) -> std::result::Result<(), String> {
    let resp = ureq::get(url)
        .call()
        .map_err(|e| format!("HTTP request: {e}"))?;
    if resp.status() != 200 {
        return Err(format!("HTTP {} from server", resp.status()));
    }
    let total: u64 = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dest)
        .map_err(|e| format!("create {}: {e}", dest.display()))?;
    let mut body = resp.into_body().into_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut downloaded: u64 = 0;
    let mut last_paint = Instant::now() - Duration::from_secs(1);
    let started = Instant::now();

    loop {
        let n = body.read(&mut buf).map_err(|e| format!("read: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("write: {e}"))?;
        downloaded += n as u64;
        if last_paint.elapsed() >= Duration::from_millis(120) {
            paint_progress(downloaded, total, started.elapsed());
            last_paint = Instant::now();
        }
    }
    paint_progress(downloaded, total, started.elapsed());
    eprintln!();
    if total > 0 && downloaded != total {
        return Err(format!(
            "incomplete download: got {downloaded} of {total} bytes"
        ));
    }
    file.sync_all().map_err(|e| format!("sync: {e}"))?;
    Ok(())
}

/// Single-line progress drawn to stderr with `\r` so subsequent paints
/// overwrite. Falls back to a counter-only display if Content-Length was
/// missing.
fn paint_progress(done: u64, total: u64, elapsed: Duration) {
    let mb = (done as f64) / 1024.0 / 1024.0;
    let speed = if elapsed.as_secs_f64() > 0.0 {
        mb / elapsed.as_secs_f64()
    } else {
        0.0
    };

    if total > 0 {
        let pct = ((done as f64 / total as f64) * 100.0).min(100.0);
        let total_mb = (total as f64) / 1024.0 / 1024.0;
        // 30-wide bar: `[█████···                    ]`
        let bar_w = 30usize;
        let filled = ((pct / 100.0) * bar_w as f64).round() as usize;
        let filled = filled.min(bar_w);
        let mut bar = String::with_capacity(bar_w);
        for _ in 0..filled {
            bar.push('█');
        }
        for _ in 0..(bar_w - filled) {
            bar.push(' ');
        }
        eprint!("\r  [{bar}] {pct:>5.1}%  {mb:>6.1}/{total_mb:.1} MB  {speed:>5.1} MB/s");
    } else {
        eprint!("\r  {mb:>6.1} MB  {speed:.1} MB/s");
    }
    let _ = std::io::stderr().flush();
}
