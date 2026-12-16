//! Validation-only tests for `vm create` (no QEMU/KVM needed).

use vm::commands::create::{run, Args};
use vm::config::{Config, NetworkMode};

fn temp_cfg(td: &tempfile::TempDir) -> Config {
    let mut cfg = Config::default();
    cfg.paths.images = td.path().join("images");
    cfg.paths.vms = td.path().join("vms");
    cfg.paths.cloudinit = td.path().join("cloudinit");
    cfg.paths.run = td.path().join("run");
    cfg
}

fn args(name: &str) -> Args {
    Args {
        name: name.into(),
        distro: Some("debian:13".into()),
        cpus: Some(1),
        memory_gb: Some(1),
        disk_gb: Some(8),
        user: Some("dev".into()),
        password: Some("secret".into()),
        no_autostart: true,
        nested: Some(false),
        upgrade: false,
        swap: None,
        ip: None,
        gateway: None,
        network: Some(NetworkMode::User),
        bridge: None,
    }
}

#[test]
fn user_networking_rejects_static_ip_before_creating_files() {
    let td = tempfile::tempdir().unwrap();
    let cfg = temp_cfg(&td);
    let mut a = args("web01");
    a.ip = Some("10.1.1.50/24".into());
    a.gateway = Some("10.1.1.1".into());
    let err = run(&cfg, a).expect_err("static IP requires bridge mode");
    assert!(err.to_string().contains("bridge"), "{err}");
    assert!(!cfg.vm_disk("web01").exists());
    assert!(!cfg.vm_ci_dir("web01").exists());
}

#[test]
fn bridge_networking_requires_existing_host_bridge() {
    let td = tempfile::tempdir().unwrap();
    let cfg = temp_cfg(&td);
    let mut a = args("web01");
    a.network = Some(NetworkMode::Bridge);
    a.bridge = Some("vmtestbr9".into());
    let err = run(&cfg, a).expect_err("missing bridge rejected before pull");
    assert!(err.to_string().contains("not found"), "{err}");
    assert!(!cfg.vm_disk("web01").exists());
}

#[test]
fn bridge_flag_with_non_bridge_mode_is_rejected() {
    let td = tempfile::tempdir().unwrap();
    let cfg = temp_cfg(&td);
    let mut a = args("web01");
    a.network = Some(NetworkMode::User);
    a.bridge = Some("br0".into());
    let err = run(&cfg, a).expect_err("conflicting flags rejected");
    assert!(err.to_string().contains("bridge"), "{err}");
}

#[test]
fn pull_requires_a_target_and_rejects_ambiguous_flags() {
    let td = tempfile::tempdir().unwrap();
    let cfg = temp_cfg(&td);
    assert!(vm::commands::pull::run(&cfg, &[], false, false).is_err());
    assert!(vm::commands::pull::run(&cfg, &["debian:13".into()], true, false).is_err());
    let err = vm::commands::pull::run(&cfg, &["nope:nope".into()], false, true)
        .expect_err("unknown distro");
    assert!(err.to_string().contains("unknown distro") || err.to_string().contains("failed"));
}
