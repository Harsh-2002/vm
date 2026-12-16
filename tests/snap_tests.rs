use vm::qemu::{parse_hmp_snapshots, parse_qemu_img_snapshots, validate_snapshot_name};

#[test]
fn parses_hmp_info_snapshots_output() {
    let raw = "\
List of snapshots present on all disks:\r
ID        TAG               VM SIZE                DATE     VM CLOCK     ICOUNT\r
--        before-upgrade    2.1 MiB 2026-05-21 10:00:00 00:00:01.000           \r
--        after-upgrade     3.4 MiB 2026-05-21 10:30:00 00:00:02.000           \r
";
    let v = parse_hmp_snapshots(raw);
    assert_eq!(v, vec!["before-upgrade", "after-upgrade"]);
}

#[test]
fn hmp_tags_containing_snapshot_or_tag_are_preserved() {
    let raw = "\
List of snapshots present on all disks:\r
ID        TAG               VM SIZE                DATE     VM CLOCK     ICOUNT\r
--        my-snapshot       2.1 MiB 2026-05-21 10:00:00 00:00:01.000           \r
--        STAGE             2.2 MiB 2026-05-21 10:05:00 00:00:02.000           \r
3         snapshot-1        2.3 MiB 2026-05-21 10:10:00 00:00:03.000           \r
";
    let v = parse_hmp_snapshots(raw);
    assert_eq!(v, vec!["my-snapshot", "STAGE", "snapshot-1"]);
}

#[test]
fn hmp_no_snapshots_is_empty() {
    assert!(parse_hmp_snapshots("There is no snapshot available.\r\n").is_empty());
    assert!(parse_hmp_snapshots("").is_empty());
}

#[test]
fn parses_qemu_img_snapshot_list_output() {
    let raw = "\
Snapshot list:
ID        TAG               VM SIZE                DATE     VM CLOCK     ICOUNT
1         first                 0 B 2026-05-21 10:00:00 00:00:00.000          0
2         second                0 B 2026-05-21 10:30:00 00:00:00.000          0
";
    let v = parse_qemu_img_snapshots(raw);
    assert_eq!(v, vec!["first", "second"]);
    assert!(parse_qemu_img_snapshots("No snapshots available\n").is_empty());
}

#[test]
fn snapshot_names_reject_shell_metacharacters() {
    assert!(validate_snapshot_name("good-snap_1.2").is_ok());
    assert!(validate_snapshot_name("bad name").is_err());
    assert!(validate_snapshot_name("bad;delvm all").is_err());
    assert!(validate_snapshot_name("").is_err());
    assert!(validate_snapshot_name(&"x".repeat(129)).is_err());
}
