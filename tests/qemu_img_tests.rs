//! qemu-img wrapper tests using a fake executable (no QEMU needed).
//!
//! Kept in a separate test binary so spawning the fake qemu-img child cannot
//! overlap with the flock tests in `qemu_tests.rs` (fork inherits open fds
//! until exec closes CLOEXEC ones).

use std::os::unix::fs::PermissionsExt;
use vm::config::Config;
use vm::qemu::Vm;

#[test]
fn disk_size_falls_back_to_force_share_for_live_images() {
    let td = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.paths.images = td.path().join("images");
    cfg.paths.vms = td.path().join("vms");
    cfg.paths.cloudinit = td.path().join("cloudinit");
    cfg.paths.run = td.path().join("run");
    cfg.ensure_dirs().unwrap();
    let img = td.path().join("fake-qemu-img");
    std::fs::write(
        &img,
        "#!/bin/sh\nif [ \"$1\" = info ] && [ \"$2\" = -U ]; then echo '{\"virtual-size\":2147483648}'; exit 0; fi\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&img, std::fs::Permissions::from_mode(0o755)).unwrap();
    cfg.qemu.img_bin = Some(img);
    let ctl = Vm::new(&cfg);
    assert_eq!(
        ctl.disk_virtual_size_gb(std::path::Path::new("fake.qcow2")),
        Some(2)
    );
}
