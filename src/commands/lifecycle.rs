use crate::config::Config;
use crate::error::{Error, Result};
use crate::qemu::Vm;

#[derive(Debug, Clone, Copy)]
pub enum Verb {
    Start,
    Stop,
    Restart,
    Kill,
}

impl Verb {
    fn label(self) -> &'static str {
        match self {
            Verb::Start => "start",
            Verb::Stop => "stop",
            Verb::Restart => "restart",
            Verb::Kill => "kill",
        }
    }
}

pub fn start(cfg: &Config, name: &str) -> Result<()> {
    Vm::new(cfg).start(name)
}

pub fn stop(cfg: &Config, name: &str) -> Result<()> {
    let vm = Vm::new(cfg);
    vm.require_defined(name)?;
    vm.shutdown(name)
}

pub fn restart(cfg: &Config, name: &str) -> Result<()> {
    let vm = Vm::new(cfg);
    vm.require_defined(name)?;
    vm.reboot(name)
}

pub fn kill(cfg: &Config, name: &str) -> Result<()> {
    let vm = Vm::new(cfg);
    vm.require_defined(name)?;
    vm.destroy(name)
}

fn single(cfg: &Config, v: Verb, name: &str, wait: bool) -> Result<()> {
    let vm = Vm::new(cfg);
    vm.require_defined(name)?;
    match v {
        Verb::Start => vm.start(name),
        Verb::Stop => {
            if wait {
                vm.stop_and_wait(name, std::time::Duration::from_secs(60))
            } else {
                vm.shutdown(name)
            }
        }
        Verb::Restart => vm.reboot(name),
        Verb::Kill => vm.destroy(name),
    }
}

/// Batch dispatch for `vm start a b c`. Prints `✓ name` / `✗ name (err)`
/// per row, returns Err if any failed. Never short-circuits.
pub fn batch(cfg: &Config, v: Verb, names: &[String], all: bool, wait: bool) -> Result<()> {
    use crate::style as s;
    if !all && names.is_empty() {
        return Err(Error::User(format!(
            "specify one or more VM names, or --all (e.g. `vm {} web01` or `vm {} --all`)",
            v.label(),
            v.label()
        )));
    }
    if all && !names.is_empty() {
        return Err(Error::User(
            "use either explicit VM names or --all, not both".into(),
        ));
    }
    let vm = Vm::new(cfg);
    let targets: Vec<String> = if all {
        let doms = vm.domains()?;
        match v {
            Verb::Start => doms
                .into_iter()
                .filter(|d| d.state == "shut off")
                .map(|d| d.name)
                .collect(),
            _ => doms
                .into_iter()
                .filter(|d| d.state != "shut off")
                .map(|d| d.name)
                .collect(),
        }
    } else {
        names.to_vec()
    };

    if targets.is_empty() {
        println!("{} no matching VMs to {}.", s::dim("·"), v.label());
        return Ok(());
    }

    let mut failed: Vec<String> = Vec::new();
    for name in &targets {
        match single(cfg, v, name, wait) {
            Ok(()) => println!("  {} {}", s::ok("✓"), name),
            Err(e) => {
                println!("  {} {}  {}", s::err("✗"), name, s::dim(format!("({e})")));
                failed.push(name.clone());
            }
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(Error::User(format!(
            "{} of {} {} operation(s) failed: {}",
            failed.len(),
            targets.len(),
            v.label(),
            failed.join(", ")
        )))
    }
}
