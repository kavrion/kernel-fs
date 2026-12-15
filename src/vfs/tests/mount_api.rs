use super::*;
use crate::mount as mount_abi;
use kernel_abi::mount as abi_mount;

fn root_with_mounts() -> Vfs {
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/mnt", Mode::new(0o755)).unwrap();
    vfs.mount_fs("/mnt", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/mnt/sub", Mode::new(0o755)).unwrap();
    vfs.mount_fs("/mnt/sub", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    vfs
}

#[test]
fn cloned_namespace_mounts_and_umounts_stay_isolated() {
    let original = root_with_mounts();
    original.mkdir("/orig", Mode::new(0o755)).unwrap();
    let mut clone = Vfs::from_namespace(original.clone_namespace());

    clone
        .mount_fs("/orig", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    clone.create("/orig/only-clone", Mode::new(0o644)).unwrap();
    assert!(clone.resolve("/orig/only-clone").is_ok());
    assert_eq!(
        original.resolve("/orig/only-clone").err(),
        Some(KernelError::NotFound)
    );
    assert_eq!(
        original
            .mounts()
            .iter()
            .filter(|mount| mount.target() == "/orig")
            .count(),
        0
    );

    // Original mounts stay untouched when the clone unmounts them.
    clone.umount("/mnt/sub").unwrap();
    assert!(
        !clone
            .mounts()
            .iter()
            .any(|mount| mount.target() == "/mnt/sub")
    );
    assert!(
        original
            .mounts()
            .iter()
            .any(|mount| mount.target() == "/mnt/sub")
    );

    // Bind and move only affect the namespace where they run.
    clone.mkdir("/bind", Mode::new(0o755)).unwrap();
    clone
        .bind_mount("/mnt", "/bind", false, MountFlags::RDONLY)
        .unwrap();
    assert!(
        !original
            .mounts()
            .iter()
            .any(|mount| mount.target() == "/bind")
    );
    let bound = clone
        .mounts()
        .iter()
        .find(|mount| mount.target() == "/bind")
        .unwrap();
    assert!(bound.flags().contains(MountFlags::RDONLY));

    // Overmount and move preserve their existing semantics inside a clone.
    clone
        .mount_fs("/orig", &Tmpfs::new(), "tmpfs", MountFlags::NOEXEC)
        .unwrap();
    assert_eq!(
        clone
            .mounts()
            .iter()
            .filter(|mount| mount.target() == "/orig")
            .count(),
        1
    );
    let moved_id = clone
        .mounts()
        .iter()
        .find(|mount| mount.target() == "/orig")
        .unwrap()
        .id();
    clone.mkdir("/moved", Mode::new(0o755)).unwrap();
    clone.move_mount("/orig", "/moved").unwrap();
    assert_eq!(
        clone
            .mounts()
            .iter()
            .find(|mount| mount.target() == "/moved")
            .map(MountPoint::id),
        Some(moved_id)
    );
    assert_eq!(
        original
            .mounts()
            .iter()
            .find(|mount| mount.target() == "/orig")
            .map(MountPoint::flags),
        None
    );
}

#[test]
fn recursive_mount_attrs_update_descendants_and_can_clear() {
    let mut vfs = root_with_mounts();
    let set = abi_mount::MOUNT_ATTR_RDONLY | abi_mount::MOUNT_ATTR_NOEXEC;
    vfs.set_mount_attrs("/mnt", set, 0, true).unwrap();

    let flags_at = |vfs: &Vfs, target: &str| {
        vfs.mounts()
            .iter()
            .find(|mount| mount.target() == target)
            .unwrap()
            .flags()
    };
    assert!(flags_at(&vfs, "/mnt").contains(MountFlags::RDONLY));
    assert!(flags_at(&vfs, "/mnt").contains(MountFlags::NOEXEC));
    assert!(flags_at(&vfs, "/mnt/sub").contains(MountFlags::RDONLY));
    assert!(!flags_at(&vfs, "/").contains(MountFlags::RDONLY));

    // Non-recursive change via a path inside the mount updates only it.
    vfs.set_mount_attrs("/mnt/sub", abi_mount::MOUNT_ATTR_NODEV, 0, false)
        .unwrap();
    assert!(flags_at(&vfs, "/mnt/sub").contains(MountFlags::NODEV));
    assert!(!flags_at(&vfs, "/mnt").contains(MountFlags::NODEV));

    // Clearing RDONLY removes it from the selected subtree.
    vfs.set_mount_attrs(
        "/mnt",
        0,
        abi_mount::MOUNT_ATTR_RDONLY | abi_mount::MOUNT_ATTR_NOEXEC,
        true,
    )
    .unwrap();
    assert!(!flags_at(&vfs, "/mnt").contains(MountFlags::RDONLY));
    assert!(!flags_at(&vfs, "/mnt").contains(MountFlags::NOEXEC));
    assert!(!flags_at(&vfs, "/mnt/sub").contains(MountFlags::RDONLY));
    assert!(flags_at(&vfs, "/mnt/sub").contains(MountFlags::NODEV));

    assert_eq!(
        vfs.set_mount_attrs("/missing", set, 0, true).err(),
        Some(KernelError::NotFound)
    );
    assert_eq!(
        vfs.set_mount_attrs("/mnt", 0x8000, 0, false).err(),
        Some(KernelError::Abi(Errno::EINVAL))
    );
    assert_eq!(
        vfs.set_mount_attrs("/mnt", abi_mount::MOUNT_ATTR_IDMAP, 0, false)
            .err(),
        Some(KernelError::Abi(Errno::EINVAL))
    );
}

#[test]
fn detached_mount_tree_is_isolated_and_reattachable() {
    let original = root_with_mounts();
    let tree = original.clone_mount_tree("/mnt", true).unwrap();
    assert_eq!(tree.mounts().len(), 2);
    assert!(tree.root_inode().is_some());

    let mut target = Vfs::new();
    target
        .mount_fs("/", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    target.mkdir("/copy", Mode::new(0o755)).unwrap();
    target.attach_mount_tree(&tree, "/copy").unwrap();
    assert!(
        original
            .mounts()
            .iter()
            .all(|mount| !mount.target().starts_with("/copy"))
    );
    assert!(
        target
            .mounts()
            .iter()
            .any(|mount| mount.target() == "/copy")
    );
    assert!(
        target
            .mounts()
            .iter()
            .any(|mount| mount.target() == "/copy/sub")
    );
    assert_eq!(
        target.resolve("/copy/sub").unwrap().file_type(),
        FileType::Dir
    );

    // The detached tree remains usable for a second attach and changes in the
    // attached copy do not leak into the original namespace.
    target
        .mount_fs("/copy/sub", &Tmpfs::new(), "tmpfs", MountFlags::NODEV)
        .unwrap();
    assert_eq!(
        original
            .mounts()
            .iter()
            .find(|mount| mount.target() == "/mnt/sub")
            .map(MountPoint::flags),
        Some(MountFlags::empty())
    );
    assert_eq!(tree.mounts().len(), 2);

    let mut second = Vfs::new();
    second
        .mount_fs("/", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    second.attach_mount_tree(&tree, "/").unwrap();
    assert!(second.mounts().iter().any(|mount| mount.target() == "/sub"));

    match original.open_tree("/mnt/sub", false, false).unwrap() {
        mount_abi::OpenTree::Reference(mount) => assert_eq!(mount.target(), "/mnt/sub"),
        mount_abi::OpenTree::Detached(_) => panic!("expected a reference"),
    }
    match original.open_tree("/mnt", true, true).unwrap() {
        mount_abi::OpenTree::Detached(detached) => assert_eq!(detached.mounts().len(), 2),
        mount_abi::OpenTree::Reference(_) => panic!("expected a detached tree"),
    }
}

#[test]
fn mount_fs_with_data_forwards_tmpfs_options() {
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/tmp", Mode::new(0o755)).unwrap();
    vfs.mount_fs_with_data(
        "/tmp",
        &Tmpfs::new(),
        "tmpfs",
        MountFlags::empty(),
        "mode=1777,size=4K",
    )
    .unwrap();
    let root = vfs.resolve("/tmp").unwrap();
    assert_eq!(root.mode().get(), S_IFDIR | 0o1777);
    let file = vfs.create("/tmp/file", Mode::new(0o644)).unwrap();
    assert_eq!(file.write(0, &[0u8; 4096]).unwrap(), 4096);
    assert_eq!(
        file.write(4096, b"x").err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );

    vfs.mkdir("/bad", Mode::new(0o755)).unwrap();
    assert_eq!(
        vfs.mount_fs_with_data(
            "/bad",
            &Tmpfs::new(),
            "tmpfs",
            MountFlags::empty(),
            "mode=888"
        )
        .err(),
        Some(KernelError::InvalidArgument)
    );
    assert!(
        !vfs.mounts().iter().any(|mount| mount.target() == "/bad"),
        "failed mount must not attach anything"
    );
}
