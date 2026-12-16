//! Import tar extraction tests (no QEMU needed).

use std::io::Write;
use vm::commands::import::extract_safe;

#[test]
fn extract_safe_accepts_and_expands_sparse_regular_files() {
    let td = tempfile::tempdir().unwrap();
    let src_dir = td.path().join("src");
    let staging = td.path().join("staging");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&staging).unwrap();

    // Create a sparse 1 MiB file with data only at both ends.
    let src = src_dir.join("disk.qcow2");
    {
        use std::io::{Seek, SeekFrom};
        let mut f = std::fs::File::create(&src).unwrap();
        f.set_len(1024 * 1024).unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(b"HEAD").unwrap();
        f.seek(SeekFrom::Start(1024 * 1024 - 4)).unwrap();
        f.write_all(b"TAIL").unwrap();
    }

    let tar_path = td.path().join("archive.tar");
    {
        let file = std::fs::File::create(&tar_path).unwrap();
        let mut builder = tar::Builder::new(file);
        builder.sparse(true);
        builder.append_path_with_name(&src, "disk.qcow2").unwrap();
        builder.finish().unwrap();
    }

    extract_safe(&tar_path, &staging).unwrap();
    let extracted = std::fs::read(staging.join("disk.qcow2")).unwrap();
    assert_eq!(extracted.len(), 1024 * 1024);
    assert_eq!(&extracted[..4], b"HEAD");
    assert_eq!(&extracted[1024 * 1024 - 4..], b"TAIL");
    assert!(extracted[4..1024 * 1024 - 4].iter().all(|b| *b == 0));
}

#[test]
fn extract_safe_rejects_symlinks() {
    let td = tempfile::tempdir().unwrap();
    let staging = td.path().join("staging");
    std::fs::create_dir_all(&staging).unwrap();
    let tar_path = td.path().join("bad.tar");
    {
        let file = std::fs::File::create(&tar_path).unwrap();
        let mut builder = tar::Builder::new(file);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_cksum();
        builder
            .append_data(&mut header, "disk.qcow2", std::io::empty())
            .unwrap();
        builder.finish().unwrap();
    }
    let err = extract_safe(&tar_path, &staging).expect_err("symlink must be rejected");
    assert!(err.to_string().contains("non-regular"), "{err}");
}
