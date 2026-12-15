//! Host tests for devtmpfs symbolic links: lookup, VFS follow/nofollow,
//! collision checks, unlink and cleanup.

use super::*;
use crate::path;
use crate::tmpfs::Tmpfs;
use crate::vfs::{S_IFLNK, Vfs};
use kernel_abi::flags::OpenFlags;

/// Read the payload of a symlink inode through the generic VFS contract.
fn link_target(node: &InodeRef) -> String {
    let size = usize::try_from(node.size()).unwrap();
    let mut buffer = vec![0u8; size];
    let read = node.read(0, &mut buffer).unwrap();
    assert_eq!(read, size);
    String::from_utf8(buffer).unwrap()
}

/// Reset every devfs global registry touched by symlink tests.
fn reset_globals() {
    reset_symlinks();
    reset_char_devices();
    reset_block_devices();
}

#[test]
fn symlink_creates_link_inode_with_payload_and_metadata() {
    let _guard = TEST_LOCK.lock();
    reset_globals();
    let root = mounted();
    let target = "/run/systemd/journal/dev-log";

    let link = root.symlink("log", target).unwrap();
    assert_eq!(link.file_type(), FileType::Symlink);
    assert_eq!(link.mode().get(), S_IFLNK | 0o777);
    assert_eq!(link.size(), target.len() as u64);
    assert_eq!(link.uid(), 0);
    assert_eq!(link.gid(), 0);
    assert_eq!(link.nlink(), 1);
    assert_eq!(link.cache_id(), None);
    assert_eq!(link_target(&link), target);

    // Full and partial reads honour the offset and stop at the payload end.
    let mut full = vec![0u8; target.len()];
    assert_eq!(link.read(0, &mut full).unwrap(), target.len());
    assert_eq!(full, target.as_bytes());
    let suffix_offset = target.len() - 4;
    let mut suffix = [0u8; 4];
    assert_eq!(link.read(suffix_offset as u64, &mut suffix).unwrap(), 4);
    assert_eq!(&suffix, b"-log");
    assert_eq!(link.read(target.len() as u64, &mut suffix).unwrap(), 0);
    assert_eq!(link.read(0, &mut []).unwrap(), 0);

    // Repeated lookups return the same inode and metadata persists.
    let by_name = root.lookup("log").unwrap();
    assert_eq!(by_name.ino(), link.ino());
    assert_eq!(by_name.file_type(), FileType::Symlink);
    assert_eq!(link.set_owner(3, 4), Ok(()));
    assert_eq!(link.set_mode(Mode::new(S_IFBLK | 0o755)), Ok(()));
    let again = root.lookup("log").unwrap();
    assert_eq!(again.mode().get(), S_IFLNK | 0o755);
    assert_eq!((again.uid(), again.gid()), (3, 4));
    assert_eq!(again.file_type(), FileType::Symlink);

    let entries = root.readdir().unwrap();
    let entry = entries
        .iter()
        .find(|entry| entry.name == "log")
        .expect("log entry");
    assert_eq!(entry.ino, link.ino());
    assert_eq!(entry.file_type, FileType::Symlink);

    // A symlink payload is read-only.
    assert_eq!(
        link.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::EINVAL))
    );
    assert_eq!(
        link.truncate(0).err(),
        Some(KernelError::Abi(Errno::EINVAL))
    );
    reset_globals();
}

#[test]
fn vfs_walk_follows_and_nofollows_devtmpfs_symlinks() {
    let _guard = TEST_LOCK.lock();
    reset_globals();
    let root_fs = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &root_fs, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mount_fs("/dev", &DevFs::new(), "devtmpfs", MountFlags::empty())
        .unwrap();

    vfs.mkdir("/run", Mode::new(0o755)).unwrap();
    vfs.mkdir("/run/systemd", Mode::new(0o755)).unwrap();
    vfs.mkdir("/run/systemd/journal", Mode::new(0o755)).unwrap();
    let journal = vfs
        .create("/run/systemd/journal/dev-log", Mode::new(0o660))
        .unwrap();

    let dev = vfs.resolve("/dev").unwrap();
    let log = dev.symlink("log", "/run/systemd/journal/dev-log").unwrap();

    // Absolute target: the journal socket path in another mount.
    let followed = vfs.resolve("/dev/log").unwrap();
    assert_eq!(followed.ino(), journal.ino());
    assert_eq!(followed.file_type(), FileType::File);
    let nofollow = vfs.resolve_nofollow("/dev/log").unwrap();
    assert_ne!(nofollow.ino(), followed.ino());
    assert_eq!(nofollow.ino(), log.ino());
    assert_eq!(nofollow.file_type(), FileType::Symlink);
    assert_eq!(link_target(&nofollow), "/run/systemd/journal/dev-log");
    assert_eq!(
        vfs.resolve_relative_nofollow("/dev", "log").unwrap().ino(),
        log.ino()
    );

    // Relative target: `/dev/null-alias` resolves to the fixed null node.
    let null = vfs.resolve("/dev/null").unwrap();
    let alias = dev.symlink("null-alias", "null").unwrap();
    let resolved = vfs.resolve("/dev/null-alias").unwrap();
    assert_eq!(resolved.ino(), null.ino());
    assert_eq!(resolved.file_type(), FileType::CharDevice);
    assert_eq!(resolved.mode().get(), S_IFCHR | 0o666);
    let alias_nofollow = vfs.resolve_nofollow("/dev/null-alias").unwrap();
    assert_eq!(alias_nofollow.ino(), alias.ino());
    assert_eq!(alias_nofollow.file_type(), FileType::Symlink);
    assert_eq!(link_target(&alias_nofollow), "null");

    // Opening through the symlink follows it; nofollow resolution keeps it.
    let opened = vfs.open("/dev/null-alias", OpenFlags::RDONLY).unwrap();
    assert_eq!(opened.inode_ref().ino(), null.ino());

    // A chain resolves through both links.
    dev.symlink("chain", "null-alias").unwrap();
    assert_eq!(vfs.resolve("/dev/chain").unwrap().ino(), null.ino());
    let chain_nofollow = vfs.resolve_nofollow("/dev/chain").unwrap();
    assert_eq!(link_target(&chain_nofollow), "null-alias");

    // A dangling link fails when followed but is still readable as a link.
    dev.symlink("dangling", "missing").unwrap();
    assert_eq!(
        vfs.resolve("/dev/dangling").err(),
        Some(KernelError::NotFound)
    );
    let dangling = vfs.resolve_nofollow("/dev/dangling").unwrap();
    assert_eq!(dangling.file_type(), FileType::Symlink);
    assert_eq!(link_target(&dangling), "missing");

    reset_globals();
}

#[test]
fn symlink_rejects_duplicates_and_collisions() {
    let _guard = TEST_LOCK.lock();
    reset_globals();
    let root = mounted();

    for name in ["null", "zero", "console", "ttyS0", "ptmx", "pts", "shm"] {
        assert_eq!(
            root.symlink(name, "target").err(),
            Some(KernelError::AlreadyExists),
            "{name}"
        );
    }

    register_block_device("vda", pattern_device(1), SECTOR_SIZE, true).unwrap();
    assert_eq!(
        root.symlink("vda", "target").err(),
        Some(KernelError::AlreadyExists)
    );

    register_char_device("dri/card0", 226, 0, MockChar::new() as Arc<dyn CharDevice>).unwrap();
    let dri = root.lookup("dri").unwrap();
    assert_eq!(dri.file_type(), FileType::Dir);
    assert_eq!(
        root.symlink("dri", "target").err(),
        Some(KernelError::AlreadyExists)
    );
    assert_eq!(
        dri.symlink("card0", "target").err(),
        Some(KernelError::AlreadyExists)
    );

    let link = root.symlink("log", "null").unwrap();
    assert_eq!(
        root.symlink("log", "zero").err(),
        Some(KernelError::AlreadyExists)
    );
    assert_eq!(root.lookup("log").unwrap().ino(), link.ino());

    // Reverse direction: device registries reject live symlink names.
    root.symlink("reserved", "null").unwrap();
    assert_eq!(
        register_block_device("reserved", pattern_device(1), SECTOR_SIZE, true).err(),
        Some(KernelError::AlreadyExists)
    );
    assert_eq!(
        register_char_device("reserved", 1, 1, MockChar::new() as Arc<dyn CharDevice>).err(),
        Some(KernelError::AlreadyExists)
    );
    dri.symlink("link", "card0").unwrap();
    assert_eq!(
        register_char_device("dri/link", 1, 1, MockChar::new() as Arc<dyn CharDevice>).err(),
        Some(KernelError::AlreadyExists)
    );
    root.symlink("dri2", "null").unwrap();
    assert_eq!(
        register_char_device("dri2/card0", 1, 1, MockChar::new() as Arc<dyn CharDevice>).err(),
        Some(KernelError::AlreadyExists)
    );

    reset_globals();
}

#[test]
fn symlinks_in_dynamic_directories_are_pruned_with_the_directory() {
    let _guard = TEST_LOCK.lock();
    reset_globals();
    let root = mounted();
    register_char_device("dri/card0", 226, 0, MockChar::new() as Arc<dyn CharDevice>).unwrap();
    let dri = root.lookup("dri").unwrap();
    let link = dri.symlink("primary", "card0").unwrap();
    assert_eq!(link.file_type(), FileType::Symlink);
    assert_eq!(link_target(&link), "card0");
    assert_eq!(dri.lookup("primary").unwrap().ino(), link.ino());

    let entries = dri.readdir().unwrap();
    let entry = entries
        .iter()
        .find(|entry| entry.name == "primary")
        .expect("primary entry");
    assert_eq!(entry.file_type, FileType::Symlink);

    unregister_char_device("dri/card0").unwrap();
    assert_eq!(root.lookup("dri").err(), Some(KernelError::NotFound));

    register_char_device("dri/card0", 226, 0, MockChar::new() as Arc<dyn CharDevice>).unwrap();
    let dri_again = root.lookup("dri").unwrap();
    assert_eq!(
        dri_again.lookup("primary").err(),
        Some(KernelError::NotFound)
    );
    reset_globals();
}

#[test]
fn symlink_validates_names_and_targets() {
    let _guard = TEST_LOCK.lock();
    reset_globals();
    let root = mounted();

    for name in ["", ".", "..", "a/b", "a\0b"] {
        assert_eq!(
            root.symlink(name, "target").err(),
            Some(KernelError::InvalidArgument),
            "{name}"
        );
    }
    let long_name = "a".repeat(path::MAX_NAME_LEN + 1);
    assert_eq!(
        root.symlink(&long_name, "target").err(),
        Some(KernelError::Abi(Errno::ENAMETOOLONG))
    );

    for target in ["", "a\0b"] {
        assert_eq!(
            root.symlink("log", target).err(),
            Some(KernelError::InvalidArgument),
            "{target}"
        );
    }
    let long_target = "a".repeat(path::MAX_PATH_LEN + 1);
    assert_eq!(
        root.symlink("log", &long_target).err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(root.lookup("log").err(), Some(KernelError::NotFound));

    let max_target = "a".repeat(path::MAX_PATH_LEN);
    let link = root.symlink("log", &max_target).unwrap();
    assert_eq!(link.size(), path::MAX_PATH_LEN as u64);
    let mut buffer = vec![0u8; path::MAX_PATH_LEN];
    assert_eq!(link.read(0, &mut buffer).unwrap(), path::MAX_PATH_LEN);
    assert_eq!(buffer, max_target.as_bytes());

    let null = root.lookup("null").unwrap();
    assert_eq!(
        null.symlink("x", "target").err(),
        Some(KernelError::NotSupported)
    );
    reset_globals();
}

#[test]
fn unlink_and_rmdir_handle_symlinks_and_keep_devices() {
    let _guard = TEST_LOCK.lock();
    reset_globals();
    let root = mounted();

    let link = root.symlink("log", "/run/first").unwrap();
    assert!(
        root.readdir()
            .unwrap()
            .iter()
            .any(|entry| entry.name == "log" && entry.file_type == FileType::Symlink)
    );
    assert_eq!(root.unlink("missing").err(), Some(KernelError::NotFound));
    assert_eq!(root.unlink("log"), Ok(()));
    assert_eq!(root.lookup("log").err(), Some(KernelError::NotFound));
    assert!(
        root.readdir()
            .unwrap()
            .iter()
            .all(|entry| entry.name != "log")
    );
    assert_eq!(root.unlink("log").err(), Some(KernelError::NotFound));

    // Replacing a link requires unlink first; the new inode is fresh.
    root.symlink("log", "null").unwrap();
    assert_eq!(
        root.symlink("log", "zero").err(),
        Some(KernelError::AlreadyExists)
    );
    assert_eq!(root.unlink("log"), Ok(()));
    let second = root.symlink("log", "zero").unwrap();
    assert_ne!(second.ino(), link.ino());
    assert_eq!(link_target(&root.lookup("log").unwrap()), "zero");

    // rmdir never accepts a symlink or a device; directories stay read-only.
    assert_eq!(
        root.rmdir("log").err(),
        Some(KernelError::Abi(Errno::ENOTDIR))
    );
    assert_eq!(root.unlink("log"), Ok(()));
    assert_eq!(root.unlink("null").err(), Some(KernelError::NotSupported));
    assert_eq!(root.unlink("pts").err(), Some(KernelError::NotSupported));
    assert_eq!(root.rmdir("pts").err(), Some(KernelError::NotSupported));
    assert_eq!(root.rmdir("missing").err(), Some(KernelError::NotFound));
    assert_eq!(
        root.rmdir("null").err(),
        Some(KernelError::Abi(Errno::ENOTDIR))
    );
    assert_eq!(root.unlink("").err(), Some(KernelError::InvalidArgument));
    assert_eq!(root.rmdir("..").err(), Some(KernelError::InvalidArgument));

    reset_globals();
}

#[test]
fn reset_symlinks_clears_table_and_restarts_inode_sequence() {
    let _guard = TEST_LOCK.lock();
    reset_globals();
    let root = mounted();
    let first = root.symlink("log", "null").unwrap();
    root.symlink("other", "zero").unwrap();

    reset_symlinks();
    assert_eq!(root.lookup("log").err(), Some(KernelError::NotFound));
    assert_eq!(root.lookup("other").err(), Some(KernelError::NotFound));
    assert!(
        root.readdir()
            .unwrap()
            .iter()
            .all(|entry| entry.name != "log" && entry.name != "other")
    );

    let again = root.symlink("log", "null").unwrap();
    assert_eq!(again.ino(), first.ino());
    reset_globals();
}
