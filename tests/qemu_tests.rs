use std::os::unix::fs::PermissionsExt;
use vm::config::Config;
use vm::qemu::{Vm, VmConfig};

fn temp_cfg(td: &tempfile::TempDir) -> Config {
    let mut cfg = Config::default();
    cfg.paths.images = td.path().join("images");
    cfg.paths.vms = td.path().join("vms");
    cfg.paths.cloudinit = td.path().join("cloudinit");
    cfg.paths.run = td.path().join("run");
    cfg
}

#[test]
fn metadata_roundtrip_and_private_permissions() {
    let td = tempfile::tempdir().unwrap();
    let cfg = temp_cfg(&td);
    cfg.ensure_dirs().unwrap();
    for dir in [
        &cfg.paths.images,
        &cfg.paths.vms,
        &cfg.paths.cloudinit,
        &cfg.paths.run,
    ] {
        let mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{} should be 0700", dir.display());
    }

    let ctl = Vm::new(&cfg);
    assert!(!ctl.exists("web01"));
    ctl.require_absent("web01").unwrap();

    let vmcfg = VmConfig::new(
        &cfg,
        "web01",
        "debian:13",
        2,
        4,
        50,
        true,
        false,
        Some("dev".into()),
        None,
    );
    ctl.save_config(&vmcfg).unwrap();
    assert!(ctl.exists("web01"));
    assert!(ctl.require_absent("web01").is_err());

    let meta_path = ctl.paths("web01").meta;
    let mode = std::fs::metadata(&meta_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "metadata file should be 0600");

    let loaded = ctl.load_config("web01").unwrap();
    assert_eq!(loaded.name, "web01");
    assert_eq!(loaded.cpus, 2);
    assert_eq!(loaded.memory_gb, 4);
    assert_eq!(loaded.login_user.as_deref(), Some("dev"));
    assert!(loaded.mac.starts_with("52:54:00:"));

    let all = ctl.list_configs().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].name, "web01");
}

#[test]
fn metadata_without_network_mode_is_rejected() {
    let td = tempfile::tempdir().unwrap();
    let cfg = temp_cfg(&td);
    cfg.ensure_dirs().unwrap();
    let ctl = Vm::new(&cfg);
    let paths = ctl.paths("oldvm");
    std::fs::create_dir_all(&paths.ci_dir).unwrap();
    std::fs::write(
        &paths.meta,
        r#"{"name":"oldvm","uuid":"x","distro":"debian:13","cpus":1,"memory_gb":1,"disk_gb":8,"nested":false,"uefi":false,"autostart":false,"vnc_bind":"127.0.0.1","arch":"x86_64","mac":"52:54:00:00:00:01"}"#,
    )
    .unwrap();
    assert!(
        ctl.load_config("oldvm").is_err(),
        "metadata missing network_mode must not silently default"
    );
}

#[test]
fn require_defined_rejects_bad_and_missing_names() {
    let td = tempfile::tempdir().unwrap();
    let cfg = temp_cfg(&td);
    cfg.ensure_dirs().unwrap();
    let ctl = Vm::new(&cfg);
    assert!(ctl.require_defined("missing").is_err());
    assert!(ctl.require_defined("../bad").is_err());
}

#[test]
fn snapshot_name_validation_accepts_and_rejects() {
    assert!(vm::qemu::validate_snapshot_name("snap-1").is_ok());
    assert!(vm::qemu::validate_snapshot_name("snap with space").is_err());
    assert!(vm::qemu::validate_snapshot_name("x;quit").is_err());
}

#[test]
fn operation_lock_blocks_concurrent_and_recovers_stale() {
    let td = tempfile::tempdir().unwrap();
    let cfg = temp_cfg(&td);
    cfg.ensure_dirs().unwrap();
    let ctl = Vm::new(&cfg);
    let vmcfg = VmConfig::new(&cfg, "web01", "debian:13", 1, 1, 1, true, false, None, None);
    ctl.save_config(&vmcfg).unwrap();

    let guard = ctl.lock_operation("web01", "clone").unwrap();
    std::thread::scope(|scope| {
        assert!(
            !scope
                .spawn(|| ctl.lock_operation("web01", "export").is_ok())
                .join()
                .unwrap(),
            "another thread must get busy while the lock is held"
        );
    });
    drop(guard);
    let guard2 = ctl.lock_operation("web01", "export").unwrap();
    drop(guard2);

    // A stale lock with a dead pid is reclaimed.
    let lock = ctl.paths("web01").lock;
    std::fs::write(&lock, "999999999\n").unwrap();
    ctl.lock_operation("web01", "clone")
        .expect("stale lock file must be reusable after its holder exits");
}

#[test]
fn overlay_paths_cannot_collide_with_valid_vm_disk_names() {
    let td = tempfile::tempdir().unwrap();
    let cfg = temp_cfg(&td);
    let ctl = Vm::new(&cfg);
    let paths = ctl.paths("web");
    let p = &paths.overlay;
    let fname = p.file_name().unwrap().to_str().unwrap();
    assert!(fname.starts_with('.'), "{fname} must be hidden");
    let stem = p.file_stem().unwrap().to_str().unwrap();
    assert!(!vm::util::valid_vm_name(stem));
}

#[test]
fn network_args_cover_user_bridge_and_none_modes() {
    use vm::config::NetworkMode;
    use vm::qemu::{network_args, validate_bridge_name};
    let mac = "52:54:00:11:22:33";
    let user = network_args(NetworkMode::User, None, Some(2222), mac).unwrap();
    assert_eq!(user[0], "-netdev");
    assert_eq!(user[1], "user,id=net0,hostfwd=tcp:127.0.0.1:2222-:22");
    assert_eq!(user[2], "-device");
    assert_eq!(user[3], format!("virtio-net-pci,netdev=net0,mac={mac}"));
    assert!(network_args(NetworkMode::User, None, None, mac).is_err());

    let bridge = network_args(NetworkMode::Bridge, Some("br0"), None, mac).unwrap();
    assert_eq!(bridge[1], "bridge,id=net0,br=br0");
    assert_eq!(bridge[3], format!("virtio-net-pci,netdev=net0,mac={mac}"));
    assert!(network_args(NetworkMode::Bridge, Some("bad bridge"), None, mac).is_err());

    let none = network_args(NetworkMode::None, None, None, mac).unwrap();
    assert_eq!(none, vec!["-nic".to_string(), "none".to_string()]);

    assert!(validate_bridge_name("br0").is_ok());
    assert!(validate_bridge_name("").is_err());
    assert!(validate_bridge_name("a-very-long-bridge-name").is_err());
}

#[test]
fn lock_is_reentrant_and_exclusive_across_threads() {
    let td = tempfile::tempdir().unwrap();
    let cfg = temp_cfg(&td);
    cfg.ensure_dirs().unwrap();
    let ctl = Vm::new(&cfg);
    let outer = ctl.lock_operation("web01", "clone").unwrap();
    let inner = ctl.lock_operation("web01", "start").unwrap();
    std::thread::scope(|scope| {
        assert!(
            !scope
                .spawn(|| ctl.lock_operation("web01", "export").is_ok())
                .join()
                .unwrap(),
            "another thread must not acquire a held lock"
        );
        drop(inner);
        assert!(
            !scope
                .spawn(|| ctl.lock_operation("web01", "export").is_ok())
                .join()
                .unwrap(),
            "outer guard still holds the lock"
        );
    });
    drop(outer);
    ctl.lock_operation("web01", "export")
        .expect("lock must be released after the outermost guard drops");
}
