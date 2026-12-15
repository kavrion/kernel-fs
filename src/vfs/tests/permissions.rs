use super::*;
use kernel_abi::flags::AccessMode;
use kernel_abi::types::Mode as FsMode;

#[test]
fn open_as_enforces_file_permissions_and_root_bypass() {
    let vfs = root_vfs();
    let owner = Credentials::new(1000, 1000, 0);
    let other = Credentials::new(2000, 2000, 0);

    vfs.mkdir("/home", FsMode::new(0o755)).unwrap();
    vfs.create("/home/secret", FsMode::new(0o600)).unwrap();
    let inode = vfs.resolve("/home/secret").unwrap();
    inode.set_owner(1000, 1000).unwrap();

    assert!(
        vfs.open_as("/home/secret", OpenFlags::RDONLY, &owner)
            .is_ok()
    );
    assert_eq!(
        vfs.open_as("/home/secret", OpenFlags::RDONLY, &other).err(),
        Some(KernelError::Abi(Errno::EACCES))
    );
    assert!(
        vfs.open_as("/home/secret", OpenFlags::RDWR, &other)
            .is_err()
    );
    assert!(
        vfs.open_as("/home/secret", OpenFlags::RDWR, &Credentials::root())
            .is_ok()
    );
    assert_eq!(
        vfs.check_access("/home/secret", AccessMode::READ, &other)
            .err(),
        Some(KernelError::Abi(Errno::EACCES))
    );
    assert!(vfs.may_access("/home/secret", AccessMode::READ, &owner));
    assert!(!vfs.may_access("/home/secret", AccessMode::READ, &other));
    assert!(!vfs.may_access("/does-not-exist", AccessMode::F_OK, &owner));
    assert_eq!(
        vfs.check_access("/home/secret", AccessMode(0o10), &owner)
            .err(),
        Some(KernelError::InvalidArgument)
    );
}

#[test]
fn path_walk_requires_directory_search_permission() {
    let vfs = root_vfs();
    vfs.mkdir("/locked", FsMode::new(0o755)).unwrap();
    vfs.create("/locked/file", FsMode::new(0o644)).unwrap();
    let locked = vfs.resolve("/locked").unwrap();
    locked.set_mode(FsMode::new(0o000)).unwrap();
    let other = Credentials::new(1000, 1000, 0);

    assert_eq!(
        vfs.resolve_as("/locked/file", &other).err(),
        Some(KernelError::Abi(Errno::EACCES))
    );
    // Root still needs at least one execute bit to search a directory.
    assert_eq!(
        vfs.resolve_as("/locked/file", &Credentials::root()).err(),
        Some(KernelError::Abi(Errno::EACCES))
    );
    locked.set_mode(FsMode::new(0o011)).unwrap();
    assert!(vfs.resolve_as("/locked/file", &other).is_ok());
    // File mode 0644 lets others read once traversal succeeds.
    assert!(
        vfs.open_as("/locked/file", OpenFlags::RDONLY, &other)
            .is_ok()
    );
}

#[test]
fn create_mkdir_and_unlink_check_parent_and_sticky() {
    let vfs = root_vfs();
    let owner = Credentials::new(1000, 1000, 0);
    let other = Credentials::new(2000, 2000, 0);
    let stranger = Credentials::new(3000, 3000, 0);

    vfs.mkdir("/priv", FsMode::new(0o700)).unwrap();
    let priv_dir = vfs.resolve("/priv").unwrap();
    priv_dir.set_owner(1000, 1000).unwrap();

    assert_eq!(
        vfs.create_as("/priv/new", FsMode::new(0o644), &other).err(),
        Some(KernelError::Abi(Errno::EACCES))
    );
    assert!(
        vfs.create_as("/priv/new", FsMode::new(0o644), &owner)
            .is_ok()
    );
    assert!(
        vfs.mkdir_as("/priv/dir", FsMode::new(0o755), &owner)
            .is_ok()
    );

    vfs.mkdir("/sticky", FsMode::new(0o1777)).unwrap();
    let sticky = vfs.resolve("/sticky").unwrap();
    sticky.set_owner(1000, 1000).unwrap();
    let victim = vfs.create("/sticky/victim", FsMode::new(0o644)).unwrap();
    victim.set_owner(2000, 2000).unwrap();
    let victim_dir = vfs.mkdir("/sticky/dir", FsMode::new(0o755)).unwrap();
    victim_dir.set_owner(2000, 2000).unwrap();

    assert_eq!(
        vfs.unlink_as("/sticky/victim", &stranger).err(),
        Some(KernelError::Abi(Errno::EPERM))
    );
    assert_eq!(
        vfs.rmdir_as("/sticky/dir", &stranger).err(),
        Some(KernelError::Abi(Errno::EPERM))
    );
    assert!(vfs.unlink_as("/sticky/victim", &owner).is_ok());
    assert!(vfs.rmdir_as("/sticky/dir", &owner).is_ok());

    vfs.create("/sticky/root-owned", FsMode::new(0o644))
        .unwrap();
    assert!(
        vfs.unlink_as("/sticky/root-owned", &Credentials::root())
            .is_ok()
    );
}

#[test]
fn legacy_root_paths_keep_working() {
    let vfs = root_vfs();
    vfs.mkdir("/tmp", FsMode::new(0o777)).unwrap();
    vfs.create("/tmp/file", FsMode::new(0o600)).unwrap();
    assert!(vfs.open("/tmp/file", OpenFlags::RDWR).is_ok());
    assert!(vfs.unlink("/tmp/file").is_ok());
    vfs.mkdir("/tmp/dir", FsMode::new(0o755)).unwrap();
    assert!(vfs.rmdir("/tmp/dir").is_ok());
}
