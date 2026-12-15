use super::*;

use kernel_abi::types::Mode;

#[test]
fn size_limit_is_enforced_across_files_and_overwrites_are_free() {
    let fs = Tmpfs::with_mount_data("size=10").unwrap();
    let root = fs.root();
    let a = root.create("a", Mode::new(0o644)).unwrap();
    let b = root.create("b", Mode::new(0o644)).unwrap();

    assert_eq!(a.write(0, b"123456").unwrap(), 6);
    assert_eq!(fs.used_bytes(), 6);
    assert_eq!(a.write(0, b"abc").unwrap(), 3);
    assert_eq!(fs.used_bytes(), 6);

    // Only four bytes fit in b: the limit is 10 total.
    assert_eq!(b.write(0, b"1234").unwrap(), 4);
    assert_eq!(fs.used_bytes(), 10);
    assert_eq!(
        b.write(4, b"x").err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );
    assert_eq!(b.size(), 4);
    assert_eq!(fs.used_bytes(), 10);
}

#[test]
fn truncate_and_fallocate_enforce_size_limit() {
    let fs = Tmpfs::with_mount_data("size=8").unwrap();
    let root = fs.root();
    let file = root.create("f", Mode::new(0o644)).unwrap();

    assert_eq!(
        file.truncate(9).err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );
    assert_eq!(file.size(), 0);
    assert_eq!(fs.used_bytes(), 0);

    assert_eq!(
        file.fallocate(0, 9).err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );
    assert_eq!(file.size(), 0);
    assert_eq!(fs.used_bytes(), 0);

    file.fallocate(0, 8).unwrap();
    assert_eq!(file.size(), 8);
    assert_eq!(fs.used_bytes(), 8);
    // Fallocate inside the existing size is a no-op.
    file.fallocate(0, 8).unwrap();
    assert_eq!(fs.used_bytes(), 8);
}

#[test]
fn shrinking_and_unlinking_release_accounted_bytes() {
    let fs = Tmpfs::with_mount_data("size=8").unwrap();
    let root = fs.root();
    let file = root.create("f", Mode::new(0o644)).unwrap();
    assert_eq!(file.write(0, b"12345678").unwrap(), 8);
    assert_eq!(fs.used_bytes(), 8);

    file.truncate(3).unwrap();
    assert_eq!(fs.used_bytes(), 3);
    assert_eq!(file.write(3, b"12345").unwrap(), 5);
    assert_eq!(fs.used_bytes(), 8);
    assert_eq!(
        file.write(8, b"x").err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );

    root.unlink("f").unwrap();
    // The test still holds the inode handle; dropping it releases its data.
    assert_eq!(fs.used_bytes(), 8);
    drop(file);
    assert_eq!(fs.used_bytes(), 0);
}

#[test]
fn hard_links_share_one_size_account() {
    let fs = Tmpfs::with_mount_data("size=4").unwrap();
    let root = fs.root();
    let file = root.create("a", Mode::new(0o644)).unwrap();
    root.hard_link("b", &file).unwrap();
    assert_eq!(file.write(0, b"1234").unwrap(), 4);
    assert_eq!(fs.used_bytes(), 4);
    let alias = root.lookup("b").unwrap();
    assert_eq!(alias.size(), 4);
    assert_eq!(
        alias.write(4, b"5").err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );
    root.unlink("a").unwrap();
    assert_eq!(fs.used_bytes(), 4);
    root.unlink("b").unwrap();
    assert_eq!(fs.used_bytes(), 4);
    drop(alias);
    assert_eq!(fs.used_bytes(), 4);
    drop(file);
    assert_eq!(fs.used_bytes(), 0);
}

#[test]
fn per_file_cap_still_reports_efbig_before_size_limit() {
    let fs = Tmpfs::with_mount_data("size=64").unwrap();
    let file = fs.root().create("f", Mode::new(0o644)).unwrap();
    assert_eq!(
        file.truncate(TMPFS_MAX_FILE_SIZE + 1).err(),
        Some(KernelError::Abi(Errno::EFBIG))
    );
    assert_eq!(fs.used_bytes(), 0);
}
