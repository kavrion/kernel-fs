//! Host tests for the minimal devpts driver.

use super::*;
use crate::vfs::Vfs;

fn mounted() -> InodeRef {
    DevPtsFs::new()
        .mount("devpts", MountFlags::empty())
        .expect("devpts mount")
}

#[test]
fn root_lists_ptmx_and_allocates_slave_metadata() {
    let root = mounted();
    assert_eq!(root.file_type(), FileType::Dir);
    assert_eq!(root.mode(), Mode::new(S_IFDIR | 0o755));

    let entries = root.readdir().unwrap();
    assert_eq!(entries.len(), 3);
    assert!(entries.iter().any(|entry| entry.name == "ptmx"));

    let ptmx = root.lookup("ptmx").unwrap();
    assert_eq!(ptmx.file_type(), FileType::CharDevice);
    assert_eq!(ptmx.mode(), Mode::new(S_IFCHR | 0o666));
    assert_eq!(ptmx_device_numbers(), (5, 2));

    let slave = root.lookup("7").unwrap();
    assert_eq!(slave.file_type(), FileType::CharDevice);
    assert_eq!(slave.mode(), Mode::new(S_IFCHR | 0o620));
    assert_eq!(slave_device_numbers(7), (136, 7));
    assert_eq!(slave.ino(), Ino::new(SLAVE_INO_BASE + 7));

    assert_eq!(root.lookup("pts").err(), Some(KernelError::NotFound));
    assert_eq!(root.lookup("").err(), Some(KernelError::InvalidArgument));
    assert_eq!(
        ptmx.lookup("child").err(),
        Some(KernelError::Abi(Errno::ENOTDIR))
    );
}

#[test]
fn reads_and_writes_defer_to_the_pty_layer() {
    let root = mounted();
    let mut buffer = [0u8; 4];
    assert_eq!(
        root.read(0, &mut buffer).err(),
        Some(KernelError::Abi(Errno::EISDIR))
    );
    let ptmx = root.lookup("ptmx").unwrap();
    assert_eq!(
        ptmx.read(0, &mut buffer).err(),
        Some(KernelError::Abi(Errno::ENXIO))
    );
    assert_eq!(
        ptmx.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::ENXIO))
    );
}

#[test]
fn mutations_fail_with_erofs() {
    let root = mounted();
    assert_eq!(
        root.create("new", Mode::new(0o644)).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        root.mkdir("new", Mode::new(0o755)).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        root.unlink("ptmx").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        root.lookup("ptmx").unwrap().truncate(0).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
}

#[test]
fn slave_nodes_support_chown_and_chmod_like_devpts() {
    let root = mounted();
    let slave = root.lookup("42").unwrap();
    assert_eq!(slave.mode(), Mode::new(S_IFCHR | 0o620));
    assert_eq!((slave.uid(), slave.gid()), (0, 0));
    assert_eq!(slave.rdev(), (u64::from(DEVPTS_MAJOR) << 8) | 42);

    // sudo's get_pty() hands the slave to the invoking user and tty group.
    slave.set_owner(1000, 5).unwrap();
    assert_eq!((slave.uid(), slave.gid()), (1000, 5));
    assert_eq!(
        root.lookup("42").unwrap().uid(),
        1000,
        "ownership must persist across lookups"
    );

    slave.set_mode(Mode::new(0o600)).unwrap();
    assert_eq!(slave.mode(), Mode::new(S_IFCHR | 0o600));
    assert_eq!(slave.uid(), 1000);

    // Releasing the PTY resets the node metadata for the next allocation.
    reset_slave_metadata(42);
    let fresh = root.lookup("42").unwrap();
    assert_eq!(fresh.mode(), Mode::new(S_IFCHR | 0o620));
    assert_eq!((fresh.uid(), fresh.gid()), (0, 0));

    // The root and ptmx nodes remain read-only.
    assert_eq!(
        root.set_owner(1, 1).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        root.lookup("ptmx").unwrap().set_owner(1, 1).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        root.lookup("ptmx").unwrap().rdev(),
        (u64::from(PTMX_MAJOR) << 8) | u64::from(PTMX_MINOR)
    );
}

#[test]
fn mounts_through_the_vfs() {
    let mut vfs = Vfs::new();
    vfs.mount_fs("/dev/pts", &DevPtsFs::new(), "devpts", MountFlags::RDONLY)
        .unwrap();
    assert_eq!(
        vfs.resolve("/dev/pts/ptmx").unwrap().mode(),
        Mode::new(S_IFCHR | 0o666)
    );
    assert_eq!(
        vfs.resolve("/dev/pts/12").unwrap().mode(),
        Mode::new(S_IFCHR | 0o620)
    );
}
