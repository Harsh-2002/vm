use vm::qemu::iso9660::build_iso;

#[test]
fn build_contains_volume_and_file_data() {
    let files = [
        ("user-data", &b"#cloud-config\n"[..]),
        ("meta-data", &b"instance-id: x\n"[..]),
    ];
    let iso = build_iso(&files).expect("iso builds");
    assert_eq!(iso.len() % 2048, 0);
    let pvd = &iso[16 * 2048..17 * 2048];
    assert_eq!(&pvd[1..6], b"CD001");
    assert_eq!(&pvd[40..46], b"cidata");
    assert!(iso
        .windows(b"#cloud-config\n".len())
        .any(|w| w == b"#cloud-config\n"));
    assert!(iso.windows(9).any(|w| w == b"user-data"));
    assert!(iso.windows(9).any(|w| w == b"meta-data"));
}

#[test]
fn build_rejects_path_names_and_empty_sets() {
    assert!(build_iso(&[]).is_err());
    let files = [("../evil", &b"x"[..])];
    assert!(build_iso(&files).is_err());
    let files = [("sub/file", &b"x"[..])];
    assert!(build_iso(&files).is_err());
}
