use crate::config::Config;
use crate::error::{Error, Result};
use crate::qemu::Vm;
use crate::util::confirm_phrase;
use std::fs;

pub fn run(cfg: &Config, name: &str, force: bool) -> Result<()> {
    let vm = Vm::new(cfg);
    vm.require_defined(name)?;

    if !force
        && !confirm_phrase(
            &format!("Delete '{name}' and all its data? Type 'yes':"),
            "yes",
        )
    {
        println!("Cancelled.");
        return Ok(());
    }
    let _lock = vm.lock_operation(name, "delete")?;

    if vm.is_running(name) {
        vm.destroy(name).map_err(|e| {
            Error::User(format!(
                "failed to stop '{name}': {e}\nVM and files were NOT removed."
            ))
        })?;
    }

    // Remove metadata first so the VM immediately disappears from listings,
    // then clean the managed files. Report any unremovable file honestly.
    let paths = vm.paths(name);
    let mut errors = Vec::new();
    for file in [
        &paths.meta,
        &paths.disk,
        &paths.seed_iso,
        &paths.qmp,
        &paths.qga,
        &paths.serial,
        &paths.pid,
        &paths.overlay,
    ] {
        if file.exists() {
            if let Err(e) = fs::remove_file(file) {
                errors.push(format!("{}: {e}", file.display()));
            }
        }
    }
    if paths.ci_dir.exists() {
        if let Err(e) = fs::remove_dir_all(&paths.ci_dir) {
            errors.push(format!("{}: {e}", paths.ci_dir.display()));
        }
    }
    vm.disable_autostart(name)?;

    if errors.is_empty() {
        println!("Deleted '{name}'.");
        Ok(())
    } else {
        Err(Error::User(format!(
            "VM '{name}' removed, but some files could not be deleted:\n  {}",
            errors.join("\n  ")
        )))
    }
}
