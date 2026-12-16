//! `vm snap` — VM snapshot management using QEMU internal snapshots.
//!
//! Running VMs use the QEMU human monitor (`savevm`/`loadvm`/`delvm`), which
//! stores disk + VM state inside the qcow2 file. Stopped VMs use `qemu-img
//! snapshot`, which manages disk-only internal snapshots.

use crate::config::Config;
use crate::error::{Error, Result};
use crate::qemu::Vm;

pub fn create(cfg: &Config, name: &str, snap: &str, quiesce: bool) -> Result<()> {
    Vm::new(cfg).snapshot_create(name, snap, quiesce)?;
    println!("Created snapshot '{snap}' on '{name}'.");
    Ok(())
}

pub fn list(cfg: &Config, name: &str) -> Result<()> {
    let vm = Vm::new(cfg);
    vm.require_defined(name)?;
    let snaps = vm.snapshot_list(name)?;
    if snaps.is_empty() {
        println!("No snapshots for '{name}'.");
        return Ok(());
    }
    println!("{:<28} {name}", "SNAPSHOT");
    for s in snaps {
        println!("{s:<28} {name}");
    }
    Ok(())
}

pub fn revert(cfg: &Config, name: &str, snap: &str, running: bool) -> Result<()> {
    Vm::new(cfg).snapshot_revert(name, snap, running)?;
    println!("Reverted '{name}' to snapshot '{snap}'.");
    Ok(())
}

pub fn remove(cfg: &Config, name: &str, snap: &str) -> Result<()> {
    Vm::new(cfg).snapshot_delete(name, snap)?;
    println!("Removed snapshot '{snap}' from '{name}'.");
    Ok(())
}

/// Delete all but the newest N snapshots on `name`.
pub fn rotate(cfg: &Config, name: &str, keep: u32) -> Result<()> {
    let vm = Vm::new(cfg);
    vm.require_defined(name)?;
    let _lock = vm.lock_operation(name, "snapshot rotate")?;
    if keep == 0 {
        return Err(Error::User("--keep must be >= 1".into()));
    }
    let snaps = vm.snapshot_list(name)?; // oldest first
    if snaps.len() <= keep as usize {
        println!(
            "'{name}' has {} snapshot(s); nothing to rotate.",
            snaps.len()
        );
        return Ok(());
    }
    let drop_count = snaps.len() - keep as usize;
    println!("Keeping newest {}, removing {}:", keep, drop_count);
    for s in &snaps[..drop_count] {
        println!("  - {s}");
        vm.snapshot_delete(name, s)?;
    }
    Ok(())
}

// ── silent variants for TUI use ──────────────────────────────────────────────

pub fn create_silent(cfg: &Config, name: &str, snap: &str, quiesce: bool) -> Result<()> {
    Vm::new(cfg).snapshot_create(name, snap, quiesce)
}

pub fn revert_silent(cfg: &Config, name: &str, snap: &str, running: bool) -> Result<()> {
    Vm::new(cfg).snapshot_revert(name, snap, running)
}

pub fn remove_silent(cfg: &Config, name: &str, snap: &str) -> Result<()> {
    Vm::new(cfg).snapshot_delete(name, snap)
}

/// Parsed snapshot names for the TUI, newest first.
pub fn list_parsed(cfg: &Config, name: &str) -> Result<Vec<String>> {
    let mut v = Vm::new(cfg).snapshot_list(name)?;
    v.reverse();
    Ok(v)
}
