use std::collections::HashSet;
use vm::commands::cleanup::{scan_with, OrphanKind};
use vm::config::Config;

#[test]
fn cleanup_skips_hidden_overlays_of_existing_vms_and_flags_stale_runtime() {
    let td = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.paths.images = td.path().join("images");
    cfg.paths.vms = td.path().join("vms");
    cfg.paths.cloudinit = td.path().join("cloudinit");
    cfg.paths.run = td.path().join("run");
    cfg.ensure_dirs().unwrap();

    let disk = cfg.paths.vms.join("web.qcow2");
    let overlay = cfg.paths.vms.join(".vm-overlay-web.qcow2");
    for p in [&disk, &overlay] {
        std::fs::write(p, b"x").unwrap();
    }
    let live_qmp = cfg.paths.run.join("web.qmp");
    let stale_qmp = cfg.paths.run.join("gone.qmp");
    for p in [&live_qmp, &stale_qmp] {
        std::fs::write(p, b"socket").unwrap();
    }

    let live: HashSet<String> = ["web".to_string()].into_iter().collect();
    let orphans = scan_with(&cfg, &live);
    assert!(
        !orphans
            .iter()
            .any(|o| o.path == disk || o.path == overlay || o.path == live_qmp),
        "live VM files must not be flagged: {orphans:?}"
    );
    assert!(
        orphans
            .iter()
            .any(|o| o.path == stale_qmp && o.kind == OrphanKind::Runtime),
        "stale runtime socket should be flagged: {orphans:?}"
    );

    // Without live metadata, hidden overlays are orphans too.
    let empty = HashSet::new();
    let orphans = scan_with(&cfg, &empty);
    assert!(orphans.iter().any(|o| o.path == overlay));

    // An in-progress creation holds the per-VM lock; cleanup must not treat
    // its partial disk as an orphan while the lock is held.
    let ctl = vm::qemu::Vm::new(&cfg);
    let guard = ctl.lock_operation("web", "create").unwrap();
    let orphans = scan_with(&cfg, &empty);
    assert!(
        !orphans
            .iter()
            .any(|o| o.name == "web" || o.name == ".vm-overlay-web"),
        "locked in-progress files must be skipped: {orphans:?}"
    );
    drop(guard);
    assert!(scan_with(&cfg, &empty)
        .iter()
        .any(|o| o.path == disk || o.path == overlay));
}
