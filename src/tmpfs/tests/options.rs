use super::*;

use kernel_abi::types::Mode;

#[test]
fn tmpfs_with_mount_data_applies_mode_and_size() {
    let fs = Tmpfs::with_mount_data("mode=1777,size=4K").unwrap();
    let root = fs.root();
    assert_eq!(root.mode().get(), S_IFDIR | 0o1777);
    assert_eq!(fs.size_limit(), Some(4096));
    let file = root.create("f", Mode::new(0o644)).unwrap();
    assert_eq!(file.write(0, &[1u8; 4096]).unwrap(), 4096);
    assert_eq!(fs.used_bytes(), 4096);
    assert_eq!(
        file.write(4096, b"x").err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );
    assert_eq!(file.size(), 4096);
}

#[test]
fn tmpfs_mount_data_defaults_stay_unchanged() {
    let fs = Tmpfs::new();
    let root = fs.root();
    assert_eq!(root.mode().get(), S_IFDIR | 0o1777);
    assert_eq!(fs.size_limit(), None);
    assert_eq!(fs.used_bytes(), 0);

    let file = root.create("f", Mode::new(0o644)).unwrap();
    assert_eq!(file.write(0, b"hello").unwrap(), 5);
    assert_eq!(fs.used_bytes(), 5);
    assert_eq!(fs.size_limit(), None);

    let with_empty = Tmpfs::with_mount_data("").unwrap();
    assert_eq!(with_empty.root().mode().get(), S_IFDIR | 0o1777);
    assert_eq!(with_empty.size_limit(), None);
}

#[test]
fn mount_with_data_rejects_invalid_options_without_mutating_root() {
    let fs = Tmpfs::new();
    let root = fs.root();
    for data in ["mode=888", "size=abc", "mode=", "size="] {
        assert_eq!(
            fs.apply_mount_data(data).err(),
            Some(KernelError::InvalidArgument),
            "{data}"
        );
    }
    assert_eq!(root.mode().get(), S_IFDIR | 0o1777);
    assert_eq!(fs.size_limit(), None);
    assert_eq!(fs.used_bytes(), 0);
}

#[test]
fn tmpfs_mount_options_parse_assigns_unknown_options_and_suffixes() {
    let fs = Tmpfs::with_mount_data("nr_inodes=10,mode=0700,size=1M").unwrap();
    assert_eq!(fs.root().mode().get(), S_IFDIR | 0o0700);
    assert_eq!(fs.size_limit(), Some(1024 * 1024));
    assert_eq!(fs.inode_limit(), Some(10));
}

#[test]
fn tmpfs_uid_gid_apply_to_root_and_reconfigure_preserves_other_ids() {
    let fs = Tmpfs::with_mount_data("mode=0770,uid=1000,gid=2000").unwrap();
    let root = fs.root();
    assert_eq!(root.uid(), 1000);
    assert_eq!(root.gid(), 2000);
    assert_eq!(root.mode().get(), S_IFDIR | 0o0770);

    fs.apply_mount_data("uid=0").unwrap();
    assert_eq!(root.uid(), 0);
    assert_eq!(root.gid(), 2000);
    fs.apply_mount_data("gid=42,nr_inodes=3").unwrap();
    assert_eq!(root.uid(), 0);
    assert_eq!(root.gid(), 42);
    assert_eq!(fs.inode_limit(), Some(3));

    for data in ["uid=4294967296", "gid=-1", "nr_inodes=0", "nr_inodes=abc"] {
        assert_eq!(
            fs.apply_mount_data(data).err(),
            Some(KernelError::InvalidArgument),
            "{data}"
        );
    }
}

#[test]
fn tmpfs_nr_inodes_caps_create_mkdir_mknod_and_symlink() {
    let fs = Tmpfs::with_mount_data("nr_inodes=3").unwrap();
    let root = fs.root();
    assert_eq!(fs.live_inodes(), 1);

    let file = root.create("a", Mode::new(0o644)).unwrap();
    root.mkdir("dir", Mode::new(0o755)).unwrap();
    assert_eq!(fs.live_inodes(), 3);
    assert_eq!(
        root.create("b", Mode::new(0o644)).err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );
    assert_eq!(
        root.mkdir("dir2", Mode::new(0o755)).err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );
    assert_eq!(
        root.mknod("pipe", Mode::new(S_IFIFO | 0o600), 0).err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );
    assert_eq!(
        root.mknod("sock", Mode::new(S_IFSOCK | 0o755), 0).err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );
    assert_eq!(
        root.symlink("ln", "/a").err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );
    assert_eq!(fs.live_inodes(), 3);

    // Unlinking releases the live inode and allows a new node.
    root.unlink("a").unwrap();
    drop(file);
    assert_eq!(fs.live_inodes(), 2);
    root.mknod("sock", Mode::new(S_IFSOCK | 0o755), 0).unwrap();
    assert_eq!(fs.live_inodes(), 3);
    assert_eq!(fs.statfs().unwrap().files_free, 0);
}

#[test]
fn tmpfs_default_root_mode_is_sticky_world_writable() {
    // Linux uses 0777 | S_ISVTX when mode= is omitted; /dev/shm relies on it.
    let fs = Tmpfs::new();
    let root = fs.root();
    assert_eq!(root.mode().get(), S_IFDIR | 0o1777);
    let file = root.create("shm", Mode::new(0o600)).unwrap();
    assert!(file.shared_writable());
}
