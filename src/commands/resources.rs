use crate::cmd::run;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::qemu::Vm;
use crate::util::prompt_bool;
use std::time::Duration;

pub fn set_cpu(cfg: &Config, name: &str, n: u32) -> Result<()> {
    if n == 0 {
        return Err(Error::User("CPUs must be > 0".into()));
    }
    let vm = Vm::new(cfg);
    vm.update_config(name, |vm| vm.cpus = n)?;
    println!("CPUs for '{name}' set to {n}. Stop and start the VM to apply.");
    Ok(())
}

pub fn set_ram(cfg: &Config, name: &str, gb: u32) -> Result<()> {
    if gb == 0 {
        return Err(Error::User("memory (GB) must be > 0".into()));
    }
    let vm = Vm::new(cfg);
    vm.update_config(name, |vm| vm.memory_gb = gb)?;
    println!("RAM for '{name}' set to {gb}G. Stop and start the VM to apply.");
    Ok(())
}

pub fn resize_disk(cfg: &Config, name: &str, size: &str) -> Result<()> {
    let vm = Vm::new(cfg);
    vm.require_defined(name)?;
    let _lock = vm.lock_operation(name, "resize")?;
    let disk = vm.paths(name).disk;
    if !disk.exists() {
        return Err(Error::User(format!(
            "disk file not found: {}",
            disk.display()
        )));
    }

    if vm.is_running(name) {
        if !prompt_bool("VM must be off first. Shut down now?", false) {
            return Err(Error::User("aborted.".into()));
        }
        vm.stop_and_wait(name, Duration::from_secs(120))?;
    }
    vm.recover_overlay(name)?;

    let img = vm.qemu_img_bin();
    run(&img, ["resize", disk.to_str().unwrap_or_default(), size])?;
    // Keep metadata's disk_gb in sync for future clone/export.
    if let Some(gb) = vm.disk_virtual_size_gb(&disk) {
        let _ = vm.update_config(name, |vm| vm.disk_gb = gb);
    }
    println!("Disk resized. cloud-init grows the root partition on next boot.");
    Ok(())
}
