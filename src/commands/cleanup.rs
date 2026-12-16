//! `vm cleanup` — find and remove leftover files from VMs with no metadata.
//!
//! Source of truth for "does this VM exist" is the per-VM `vm.json` metadata
//! under `<cloudinit>/<name>/vm.json`. Anything on disk whose name has no
//! matching VM is an orphan. Transient live-snapshot overlays belonging to a
//! defined VM are never reported as orphans.

use crate::config::Config;
use crate::error::Result;
use crate::qemu::Vm;
use crate::util::{confirm_phrase, is_file_locked};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrphanKind {
    Disk,
    SeedIso,
    SeedDir,
    Runtime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Orphan {
    pub name: String,
    pub kind: OrphanKind,
    pub path: PathBuf,
    pub size: Option<u64>,
}

fn lock_held(cfg: &Config, name: &str) -> bool {
    let base = name.strip_prefix(".vm-overlay-").unwrap_or(name);
    is_file_locked(&cfg.paths.run.join(format!("{name}.lock")))
        || (base != name && is_file_locked(&cfg.paths.run.join(format!("{base}.lock"))))
}

pub fn scan_with(cfg: &Config, live_names: &HashSet<String>) -> Vec<Orphan> {
    let mut out = Vec::new();

    if let Ok(rd) = fs::read_dir(&cfg.paths.vms) {
        for ent in rd.flatten() {
            let p = ent.path();
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
            if ext != "qcow2" && ext != "partial" {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let name = stem.to_string();
            let base = name.strip_prefix(".vm-overlay-").unwrap_or(&name);
            if live_names.contains(&name) || live_names.contains(base) || lock_held(cfg, &name) {
                continue;
            }
            let size = ent.metadata().ok().map(|m| m.len());
            out.push(Orphan {
                name,
                kind: OrphanKind::Disk,
                path: p,
                size,
            });
        }
    }

    if let Ok(rd) = fs::read_dir(&cfg.paths.cloudinit) {
        for ent in rd.flatten() {
            let p = ent.path();
            let Ok(meta) = ent.metadata() else {
                continue;
            };
            if meta.is_file() {
                if p.extension().and_then(|s| s.to_str()) != Some("iso") {
                    continue;
                }
                let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if live_names.contains(stem) || lock_held(cfg, stem) {
                    continue;
                }
                out.push(Orphan {
                    name: stem.to_string(),
                    kind: OrphanKind::SeedIso,
                    path: p,
                    size: Some(meta.len()),
                });
            } else if meta.is_dir() {
                let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if live_names.contains(name) || lock_held(cfg, name) {
                    continue;
                }
                out.push(Orphan {
                    name: name.to_string(),
                    kind: OrphanKind::SeedDir,
                    path: p,
                    size: None,
                });
            }
        }
    }

    // Stale runtime sockets/pidfiles from VMs with no metadata. Lock files
    // are internal and persistent (flock-backed), so never flagged/deleted;
    // dot-prefixed locks (.start.lock etc.) are ignored too.
    if let Ok(rd) = fs::read_dir(&cfg.paths.run) {
        for ent in rd.flatten() {
            let p = ent.path();
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
            if !matches!(ext, "qmp" | "qga" | "serial" | "pid") {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem.starts_with('.') || live_names.contains(stem) || lock_held(cfg, stem) {
                continue;
            }
            let size = ent.metadata().ok().map(|m| m.len());
            out.push(Orphan {
                name: stem.to_string(),
                kind: OrphanKind::Runtime,
                path: p,
                size,
            });
        }
    }
    out
}

pub fn scan(cfg: &Config) -> Result<Vec<Orphan>> {
    let live: HashSet<String> = Vm::new(cfg)
        .list_configs()?
        .into_iter()
        .map(|v| v.name)
        .collect();
    Ok(scan_with(cfg, &live))
}

pub fn run(cfg: &Config, force: bool) -> Result<()> {
    use crate::style as s;
    let orphans = scan(cfg)?;

    if orphans.is_empty() {
        println!("{} no orphan files found.", s::ok("✓"));
        return Ok(());
    }

    println!("{} {} orphan file(s):", s::warn("!"), orphans.len());
    for o in &orphans {
        let kind = match o.kind {
            OrphanKind::Disk => "disk",
            OrphanKind::SeedIso => "seed-iso",
            OrphanKind::SeedDir => "seed-dir",
            OrphanKind::Runtime => "runtime",
        };
        let size = match o.size {
            Some(bytes) => format_bytes(bytes),
            None => "-".into(),
        };
        println!(
            "  {:<8}  {:<24}  {:<10}  {}",
            s::dim(kind),
            o.name,
            size,
            o.path.display()
        );
    }

    if !force && !confirm_phrase("Remove all of the above? Type 'yes':", "yes") {
        println!("Cancelled. Nothing removed.");
        return Ok(());
    }

    let vm = Vm::new(cfg);
    let mut removed = 0usize;
    let mut skipped = 0usize;
    let mut failed: Vec<(PathBuf, String)> = Vec::new();
    for o in &orphans {
        let lock_name = o.name.strip_prefix(".vm-overlay-").unwrap_or(&o.name);
        let _lock = match vm.lock_operation(lock_name, "cleanup") {
            Ok(g) => g,
            Err(_) => {
                println!("  {} {} (busy — skipped)", s::warn("·"), o.path.display());
                skipped += 1;
                continue;
            }
        };
        // Re-check metadata/live state after waiting on the per-VM lock: an
        // operation may have completed between the scan and confirmation.
        if vm.exists(lock_name) {
            skipped += 1;
            continue;
        }
        let res = match o.kind {
            OrphanKind::SeedDir => fs::remove_dir_all(&o.path),
            _ => fs::remove_file(&o.path),
        };
        match res {
            Ok(()) => removed += 1,
            Err(e) => failed.push((o.path.clone(), e.to_string())),
        }
    }

    if failed.is_empty() {
        println!(
            "{} removed {} orphan(s){}.",
            s::ok("✓"),
            removed,
            if skipped > 0 {
                format!("; skipped {skipped} busy")
            } else {
                String::new()
            }
        );
    } else {
        println!(
            "{} removed {}; skipped {}; {} failed:",
            s::warn("!"),
            removed,
            skipped,
            failed.len()
        );
        for (p, e) in &failed {
            println!("  {}  {}", p.display(), e);
        }
    }
    Ok(())
}

fn format_bytes(b: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = b as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{b} B")
    }
}
