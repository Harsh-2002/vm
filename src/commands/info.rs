use crate::cloudinit::login_user_of;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::qemu::Vm;
use crate::style;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct LsRow {
    pub name: String,
    pub state: String,
    pub id: Option<u32>,
    pub ip: Option<String>,
}

pub fn ls(cfg: &Config, json: bool) -> Result<()> {
    let vm = Vm::new(cfg);
    let doms = vm.domains()?;
    let rows: Vec<LsRow> = doms
        .iter()
        .map(|d| LsRow {
            name: d.name.clone(),
            state: d.state.clone(),
            id: d.id,
            ip: if d.state == "running" {
                vm.ipv4(&d.name)
            } else {
                None
            },
        })
        .collect();

    if json {
        let out = serde_json::to_string_pretty(&rows)
            .map_err(|e| Error::User(format!("json encode: {e}")))?;
        println!("{out}");
        return Ok(());
    }

    println!(
        "  {}  {}  {}  {}",
        style::label(format!("{:>3}", "PID")),
        style::label(format!("{:<20}", "NAME")),
        style::label(format!("{:<10}", "STATE")),
        style::label("IP"),
    );
    if rows.is_empty() {
        println!("  {}", style::dim("(no VMs defined)"));
        return Ok(());
    }
    for r in &rows {
        let id_col = match r.id {
            Some(n) => format!("{n:>3}"),
            None => "  -".into(),
        };
        let ip_col = r.ip.as_deref().unwrap_or("-");
        println!(
            "  {}  {:<20}  {:<10}  {}",
            style::dim(id_col),
            r.name,
            style::state_styled(&r.state),
            style::dim(ip_col),
        );
    }
    Ok(())
}

pub fn inspect(cfg: &Config, name: &str) -> Result<()> {
    let vm = Vm::new(cfg);
    vm.require_defined(name)?;
    print!("{}", vm.dominfo(name)?);
    Ok(())
}

pub fn ip(cfg: &Config, name: &str) -> Result<()> {
    let vm = Vm::new(cfg);
    vm.require_running(name)?;
    match vm.ipv4(name) {
        Some(ip) => {
            println!("{ip}");
            Ok(())
        }
        None => Err(Error::User(
            "no IP yet - VM may still be booting; retry in ~30s.".into(),
        )),
    }
}

fn ssh_endpoint_for(vm: &Vm, name: &str) -> Result<(String, Option<u16>)> {
    vm.require_running(name)?;
    let cfg_vm = vm.load_config(name)?;
    if cfg_vm.network_mode == crate::config::NetworkMode::None {
        return Err(Error::User(format!(
            "VM '{name}' has networking disabled (network mode: none); there is no SSH target."
        )));
    }
    let ep = vm
        .ssh_endpoint(name)
        .ok_or_else(|| Error::User("no IP yet - VM may still be booting; retry in ~30s.".into()))?;
    Ok((ep.host, ep.port))
}

pub fn ssh_cmd(cfg: &Config, name: &str) -> Result<()> {
    let vm = Vm::new(cfg);
    let (host, port) = ssh_endpoint_for(&vm, name)?;
    let port_part = port.map(|p| format!("-p {p} ")).unwrap_or_default();
    match login_user_of(cfg, name) {
        Some(u) => println!("ssh {port_part}{u}@{host}"),
        None => println!(
            "ssh {port_part}<user>@{host}    # login user unknown - was this VM created by vm?"
        ),
    }
    Ok(())
}

pub fn ssh_exec(cfg: &Config, name: &str) -> Result<()> {
    let vm = Vm::new(cfg);
    let (host, port) = ssh_endpoint_for(&vm, name)?;
    let user = login_user_of(cfg, name).ok_or_else(|| {
        Error::User(format!(
            "login user for '{name}' unknown — was this VM created by vm?\n  \
             Use `ssh [-p PORT] <user>@{host}` directly."
        ))
    })?;
    let target = format!("{user}@{host}");
    let mut args: Vec<String> = Vec::new();
    if let Some(p) = port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    args.push(target);
    crate::cmd::exec("ssh", args.iter().map(String::as_str))
}

pub fn ssh_exec_cmd(cfg: &Config, name: &str, cmd: &[String]) -> Result<()> {
    if cmd.is_empty() {
        return Err(Error::User(
            "exec needs a command. Use: vm exec <vm> -- <cmd> [args...]".into(),
        ));
    }
    let vm = Vm::new(cfg);
    let (host, port) = ssh_endpoint_for(&vm, name)?;
    let user = login_user_of(cfg, name).ok_or_else(|| {
        Error::User(format!(
            "login user for '{name}' unknown — was this VM created by vm?"
        ))
    })?;
    let target = format!("{user}@{host}");
    let mut args: Vec<String> = Vec::new();
    if let Some(p) = port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    args.push(target);
    args.extend_from_slice(cmd);
    crate::cmd::exec("ssh", args.iter().map(String::as_str))
}
