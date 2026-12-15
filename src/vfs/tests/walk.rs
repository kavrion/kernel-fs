use super::*;

#[test]
fn relative_symlink_resolves_against_link_directory() {
    let vfs = root_vfs();
    vfs.mkdir("/a", Mode::new(0o755)).unwrap();
    vfs.mkdir("/b", Mode::new(0o755)).unwrap();
    vfs.create("/b/file", Mode::new(0o644)).unwrap();
    symlink_at(&vfs, "/a/link", "../b/file");

    let expected = vfs.resolve("/b/file").unwrap();
    let resolved = vfs.resolve("/a/link").unwrap();
    assert_same_inode(&resolved, &expected);
    assert_eq!(resolved.file_type(), FileType::File);
}

#[test]
fn absolute_symlink_anchors_at_global_root() {
    let vfs = root_vfs();
    vfs.mkdir("/usr", Mode::new(0o755)).unwrap();
    vfs.mkdir("/usr/lib", Mode::new(0o755)).unwrap();
    vfs.create("/usr/lib/os-release", Mode::new(0o644)).unwrap();
    symlink_at(&vfs, "/lib64", "/usr/lib");

    let resolved = vfs.resolve("/lib64/os-release").unwrap();
    assert_same_inode(&resolved, &vfs.resolve("/usr/lib/os-release").unwrap());
    assert_eq!(
        vfs.resolve_from_root("/", "/", "/lib64/os-release")
            .unwrap(),
        "/usr/lib/os-release"
    );
}

#[test]
fn symlink_chain_resolves() {
    let vfs = root_vfs();
    vfs.mkdir("/usr", Mode::new(0o755)).unwrap();
    vfs.mkdir("/usr/bin", Mode::new(0o755)).unwrap();
    vfs.create("/usr/bin/true", Mode::new(0o755)).unwrap();
    symlink_at(&vfs, "/bin", "usr/bin");
    symlink_at(&vfs, "/true", "/bin/true");

    assert_same_inode(
        &vfs.resolve("/true").unwrap(),
        &vfs.resolve("/usr/bin/true").unwrap(),
    );
}

#[test]
fn symlink_loop_returns_eloop() {
    let vfs = root_vfs();
    vfs.mkdir("/a", Mode::new(0o755)).unwrap();
    symlink_at(&vfs, "/a/one", "two");
    symlink_at(&vfs, "/a/two", "one");

    assert_eq!(
        vfs.resolve("/a/one").err().unwrap(),
        KernelError::Abi(Errno::ELOOP)
    );
    assert_eq!(
        vfs.resolve_nofollow("/a/one").unwrap().file_type(),
        FileType::Symlink
    );
}

#[test]
fn symlink_chain_limit_is_forty() {
    let vfs = root_vfs();
    vfs.mkdir("/chain", Mode::new(0o755)).unwrap();
    vfs.create("/chain/end", Mode::new(0o644)).unwrap();
    for index in 0..40 {
        let link = format!("/chain/l{index}");
        let target = if index == 39 {
            String::from("end")
        } else {
            format!("l{}", index + 1)
        };
        symlink_at(&vfs, &link, &target);
    }
    assert_same_inode(
        &vfs.resolve("/chain/l0").unwrap(),
        &vfs.resolve("/chain/end").unwrap(),
    );

    vfs.mkdir("/chain2", Mode::new(0o755)).unwrap();
    vfs.create("/chain2/end", Mode::new(0o644)).unwrap();
    for index in 0..41 {
        let link = format!("/chain2/l{index}");
        let target = if index == 40 {
            String::from("end")
        } else {
            format!("l{}", index + 1)
        };
        symlink_at(&vfs, &link, &target);
    }
    assert_eq!(
        vfs.resolve("/chain2/l0").err().unwrap(),
        KernelError::Abi(Errno::ELOOP)
    );
}

#[test]
fn dotdot_components_clamp_at_root() {
    let vfs = root_vfs();
    vfs.mkdir("/a", Mode::new(0o755)).unwrap();
    vfs.mkdir("/a/b", Mode::new(0o755)).unwrap();
    symlink_at(&vfs, "/a/b/up", "../../..");
    symlink_at(&vfs, "/a/b/abs", "/../../..");

    let root = vfs.resolve("/").unwrap();
    assert_same_inode(&vfs.resolve("/a/b/up").unwrap(), &root);
    assert_same_inode(&vfs.resolve("/a/b/abs").unwrap(), &root);
    assert_same_inode(&vfs.resolve("/../../..").unwrap(), &root);
}

#[test]
fn symlink_to_directory_tracks_dotdot() {
    let vfs = root_vfs();
    vfs.mkdir("/real", Mode::new(0o755)).unwrap();
    vfs.create("/real/x", Mode::new(0o644)).unwrap();
    vfs.create("/x", Mode::new(0o644)).unwrap();
    symlink_at(&vfs, "/p", "real");

    assert_same_inode(
        &vfs.resolve("/p/x").unwrap(),
        &vfs.resolve("/real/x").unwrap(),
    );
    assert_same_inode(
        &vfs.resolve("/p/../x").unwrap(),
        &vfs.resolve("/x").unwrap(),
    );
    assert_same_inode(&vfs.resolve("/p/..").unwrap(), &vfs.resolve("/").unwrap());
}

#[test]
fn nofollow_returns_the_final_symlink() {
    let vfs = root_vfs();
    vfs.create("/target", Mode::new(0o644)).unwrap();
    symlink_at(&vfs, "/link", "target");

    let link = vfs.resolve_nofollow("/link").unwrap();
    assert_eq!(link.file_type(), FileType::Symlink);
    let mut payload = [0u8; 6];
    let read = link.read(0, &mut payload).unwrap();
    assert_eq!(&payload[..read], b"target");
    assert_same_inode(
        &vfs.resolve("/link").unwrap(),
        &vfs.resolve("/target").unwrap(),
    );
    assert_eq!(
        vfs.resolve_relative_nofollow("/", "link")
            .unwrap()
            .file_type(),
        FileType::Symlink
    );
}

#[test]
fn snapshot_walk_follows_and_can_disable_nofollow() {
    let vfs = root_vfs();
    vfs.mkdir("/usr", Mode::new(0o755)).unwrap();
    vfs.mkdir("/usr/lib", Mode::new(0o755)).unwrap();
    vfs.create("/usr/lib/os-release", Mode::new(0o644)).unwrap();
    symlink_at(&vfs, "/lib64", "usr/lib");

    let (mount, path) = vfs.mount_snapshot("/lib64/os-release").unwrap();
    assert_same_inode(
        &walk_mount(&mount, &path).unwrap(),
        &vfs.resolve("/usr/lib/os-release").unwrap(),
    );

    let (mount, path) = vfs.mount_snapshot("/lib64").unwrap();
    assert_eq!(
        walk_mount_nofollow(&mount, &path).unwrap().file_type(),
        FileType::Symlink
    );
    assert_same_inode(
        &walk_mount(&mount, &path).unwrap(),
        &vfs.resolve("/usr/lib").unwrap(),
    );
}

#[test]
fn snapshot_walk_anchors_absolute_links_at_mount_target() {
    let base = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &base, "tmpfs", MountFlags::empty())
        .unwrap();
    let rootfs = Tmpfs::new();
    vfs.mount_fs("/mnt", &rootfs, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/mnt/usr", Mode::new(0o755)).unwrap();
    vfs.create("/mnt/usr/lib", Mode::new(0o644)).unwrap();
    symlink_at(&vfs, "/mnt/lib64", "/usr/lib");

    let (mount, path) = vfs.mount_snapshot("/mnt/lib64").unwrap();
    assert_same_inode(
        &walk_mount(&mount, &path).unwrap(),
        &vfs.resolve("/mnt/usr/lib").unwrap(),
    );
    assert_eq!(
        walk_mount(&mount, "/usr/lib").err().unwrap(),
        KernelError::Abi(Errno::EXDEV)
    );
}

fn arch_rootfs(vfs: &mut Vfs) {
    vfs.mkdir("/mnt", Mode::new(0o755)).ok();
    let rootfs = Tmpfs::new();
    vfs.mount_fs("/mnt", &rootfs, "tmpfs", MountFlags::empty())
        .unwrap();
    for directory in ["usr", "usr/lib", "lib", "lib/systemd", "sbin", "etc"] {
        vfs.mkdir(&format!("/mnt/{directory}"), Mode::new(0o755))
            .unwrap();
    }
    vfs.create("/mnt/usr/lib/os-release", Mode::new(0o644))
        .unwrap();
    vfs.create("/mnt/lib/systemd/systemd", Mode::new(0o755))
        .unwrap();
    vfs.create("/mnt/etc/passwd", Mode::new(0o644)).unwrap();
    symlink_at(vfs, "/mnt/lib64", "usr/lib");
    symlink_at(vfs, "/mnt/sbin/init", "../lib/systemd/systemd");
}

#[test]
fn chroot_resolves_arch_rootfs_links() {
    let mut vfs = root_vfs();
    arch_rootfs(&mut vfs);
    vfs.mkdir("/etc", Mode::new(0o755)).unwrap();
    vfs.create("/etc/passwd", Mode::new(0o644)).unwrap();

    assert_eq!(
        vfs.resolve_from_root("/mnt", "/", "/sbin/init").unwrap(),
        "/mnt/lib/systemd/systemd"
    );
    assert_eq!(
        vfs.resolve_from_root("/mnt", "/", "/lib64/os-release")
            .unwrap(),
        "/mnt/usr/lib/os-release"
    );
    assert_same_inode(
        &vfs.resolve_from_root_with("/mnt", "/", "/sbin/init", true)
            .unwrap()
            .0,
        &vfs.resolve("/mnt/lib/systemd/systemd").unwrap(),
    );
    assert_eq!(
        vfs.resolve("/sbin/init").err().unwrap(),
        KernelError::NotFound
    );
}

#[test]
fn chroot_relative_cwd_and_dotdot_clamp() {
    let mut vfs = root_vfs();
    arch_rootfs(&mut vfs);

    assert_eq!(
        vfs.resolve_from_root("/mnt", "/sbin", "init").unwrap(),
        "/mnt/lib/systemd/systemd"
    );
    assert_eq!(
        vfs.resolve_from_root("/mnt", "sbin", "../lib").unwrap(),
        "/mnt/lib"
    );
    assert_eq!(
        vfs.resolve_from_root("/mnt", "/sbin", "../..").unwrap(),
        "/mnt"
    );
    assert_eq!(
        vfs.resolve_from_root("/mnt", "/sbin", "/../..").unwrap(),
        "/mnt"
    );
}

#[test]
fn chroot_never_escapes_the_logical_root() {
    let mut vfs = root_vfs();
    arch_rootfs(&mut vfs);
    vfs.mkdir("/etc", Mode::new(0o755)).unwrap();
    vfs.create("/etc/passwd", Mode::new(0o644)).unwrap();
    symlink_at(&vfs, "/mnt/escape", "../../../etc/passwd");
    symlink_at(&vfs, "/mnt/abs", "/etc/passwd");
    symlink_at(&vfs, "/mnt/climb", "/../../etc/passwd");

    let inside = vfs.resolve("/mnt/etc/passwd").unwrap();
    let outside = vfs.resolve("/etc/passwd").unwrap();
    for path in ["/escape", "/abs", "/climb"] {
        let canonical = vfs.resolve_from_root("/mnt", "/", path).unwrap();
        assert_eq!(canonical, "/mnt/etc/passwd");
        assert_same_inode(
            &vfs.resolve_from_root_with("/mnt", "/", path, true)
                .unwrap()
                .0,
            &inside,
        );
    }
    assert!(!Arc::ptr_eq(&inside, &outside));
}

#[test]
fn chroot_nofollow_keeps_the_final_link() {
    let mut vfs = root_vfs();
    arch_rootfs(&mut vfs);

    assert_eq!(
        vfs.resolve_from_root_nofollow("/mnt", "/", "/sbin/init")
            .unwrap(),
        "/mnt/sbin/init"
    );
    let (inode, canonical) = vfs
        .resolve_from_root_with("/mnt", "/", "/sbin/init", false)
        .unwrap();
    assert_eq!(canonical, "/mnt/sbin/init");
    assert_eq!(inode.file_type(), FileType::Symlink);
}

#[test]
fn vfs_crosses_nested_mounts_through_symlinks() {
    let base = Tmpfs::new();
    let srv = Tmpfs::new();
    let inner = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &base, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mount_fs("/srv", &srv, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mount_fs("/srv/inner", &inner, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.create("/srv/data", Mode::new(0o644)).unwrap();
    vfs.create("/srv/inner/x", Mode::new(0o644)).unwrap();
    symlink_at(&vfs, "/jump", "/srv/data");
    symlink_at(&vfs, "/deep", "/srv/inner/x");

    assert_same_inode(
        &vfs.resolve("/jump").unwrap(),
        &vfs.resolve("/srv/data").unwrap(),
    );
    assert_same_inode(
        &vfs.resolve("/deep").unwrap(),
        &vfs.resolve("/srv/inner/x").unwrap(),
    );
    assert_eq!(
        vfs.resolve_from_root("/", "/", "/jump").unwrap(),
        "/srv/data"
    );
    assert_eq!(
        vfs.resolve_from_root("/", "/", "/deep").unwrap(),
        "/srv/inner/x"
    );
}

#[test]
fn file_symlink_traversal_is_enotdir() {
    let vfs = root_vfs();
    vfs.create("/file", Mode::new(0o644)).unwrap();
    symlink_at(&vfs, "/link", "file");

    assert_eq!(
        vfs.resolve("/link/..").err().unwrap(),
        KernelError::Abi(Errno::ENOTDIR)
    );
    assert_eq!(
        vfs.resolve("/file/.").err().unwrap(),
        KernelError::Abi(Errno::ENOTDIR)
    );
}
