use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::Errno;
use kernel_abi::flags::OpenFlags;
use kernel_abi::flags::xattr;
use kernel_abi::types::{Ino, Mode};
use kernel_core::KernelError;

use super::*;
use crate::vfs::{
    CacheId, File, FileType, HookReset, InodeFile, S_IFBLK, S_IFCHR, S_IFIFO, S_IFLNK, S_IFMT,
    S_IFREG, S_IFSOCK, TEST_HOOK_LOCK, set_modify_hook,
};

mod options;
mod size;

static HOOK_CALLS: AtomicU64 = AtomicU64::new(0);
static HOOK_FS: AtomicU64 = AtomicU64::new(0);
static HOOK_INO: AtomicU64 = AtomicU64::new(0);

fn counting_hook(id: CacheId) {
    if id.0 == HOOK_FS.load(Ordering::Relaxed) && id.1 == HOOK_INO.load(Ordering::Relaxed) {
        HOOK_CALLS.fetch_add(1, Ordering::Relaxed);
    }
}

fn expect(id: CacheId) {
    HOOK_FS.store(id.0, Ordering::Relaxed);
    HOOK_INO.store(id.1, Ordering::Relaxed);
    HOOK_CALLS.store(0, Ordering::Relaxed);
}

fn fresh() -> (Tmpfs, InodeRef) {
    let fs = Tmpfs::new();
    let root = fs.root();
    (fs, root)
}

#[test]
fn create_write_read_file() {
    let (_fs, root) = fresh();
    let file = root.create("hello.txt", Mode::new(0o644)).unwrap();
    assert_eq!(file.ino(), Ino::new(2));
    assert_eq!(file.file_type(), FileType::File);
    assert_eq!(file.mode().get() & S_IFMT, S_IFREG);
    assert_eq!(file.size(), 0);

    assert_eq!(file.write(0, b"hello").unwrap(), 5);
    assert_eq!(file.size(), 5);
    let mut buf = [0u8; 5];
    assert_eq!(file.read(0, &mut buf).unwrap(), 5);
    assert_eq!(&buf, b"hello");

    assert_eq!(file.write(3, b"p!").unwrap(), 2);
    let mut all = [0u8; 5];
    assert_eq!(file.read(0, &mut all).unwrap(), 5);
    assert_eq!(&all, b"help!");

    let mut past_end = [0u8; 1];
    assert_eq!(file.read(100, &mut past_end).unwrap(), 0);
}

#[test]
fn mknod_creates_regular_files_and_fifos() {
    let (_fs, root) = fresh();

    let file = root
        .mknod("regular", Mode::new(S_IFREG | 0o640), 0)
        .unwrap();
    assert_eq!(file.file_type(), FileType::File);
    assert_eq!(file.mode().get() & S_IFMT, S_IFREG);
    assert_eq!(file.mode().get() & 0o7777, 0o640);
    assert_eq!(file.size(), 0);
    assert_eq!(file.write(0, b"data").unwrap(), 4);
    let mut buffer = [0u8; 4];
    assert_eq!(file.read(0, &mut buffer).unwrap(), 4);
    assert_eq!(&buffer, b"data");

    let fifo = root.mknod("pipe", Mode::new(S_IFIFO | 0o600), 0).unwrap();
    assert_eq!(fifo.file_type(), FileType::Fifo);
    assert_eq!(fifo.mode().get() & S_IFMT, S_IFIFO);
    assert_eq!(fifo.mode().get() & 0o7777, 0o600);
    assert_eq!(fifo.size(), 0);
    assert_eq!(root.lookup("pipe").unwrap().ino(), fifo.ino());
    assert!(
        root.readdir()
            .unwrap()
            .iter()
            .any(|entry| entry.name == "pipe" && entry.file_type == FileType::Fifo)
    );

    let mut buffer = [0u8; 1];
    assert_eq!(
        fifo.read(0, &mut buffer).err(),
        Some(KernelError::Abi(Errno::ENXIO))
    );
    assert_eq!(
        fifo.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::ENXIO))
    );
    assert_eq!(
        fifo.truncate(0).err(),
        Some(KernelError::Abi(Errno::EINVAL))
    );

    root.unlink("pipe").unwrap();
    assert_eq!(root.lookup("pipe").err(), Some(KernelError::NotFound));
}

#[test]
fn mknod_rejects_duplicates_unsupported_and_invalid_types() {
    let (_fs, root) = fresh();
    root.mknod("node", Mode::new(S_IFREG | 0o600), 0).unwrap();
    assert_eq!(
        root.mknod("node", Mode::new(S_IFIFO | 0o600), 0)
            .err()
            .unwrap(),
        KernelError::AlreadyExists
    );

    let null = root
        .mknod("null", Mode::new(S_IFCHR | 0o666), 0x103)
        .unwrap();
    assert_eq!(null.file_type(), FileType::CharDevice);
    assert_eq!(null.rdev(), 0x103);
    let mut sink = [1u8; 4];
    assert_eq!(null.read(0, &mut sink).unwrap(), 0);
    assert_eq!(null.write(0, b"discard").unwrap(), 7);
    let zero = root
        .mknod("zero", Mode::new(S_IFCHR | 0o666), 0x105)
        .unwrap();
    assert_eq!(zero.read(0, &mut sink).unwrap(), 4);
    assert_eq!(sink, [0u8; 4]);
    let full = root
        .mknod("full", Mode::new(S_IFCHR | 0o666), 0x107)
        .unwrap();
    assert_eq!(
        full.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );
    let random = root
        .mknod("urandom", Mode::new(S_IFCHR | 0o666), 0x109)
        .unwrap();
    assert_eq!(random.read(0, &mut sink).unwrap(), 4);
    let block = root
        .mknod("blk", Mode::new(S_IFBLK | 0o660), 0x801)
        .unwrap();
    assert_eq!(block.file_type(), FileType::BlockDevice);
    assert_eq!(block.rdev(), 0x801);
    assert_eq!(
        block.read(0, &mut sink).err(),
        Some(KernelError::Abi(Errno::ENXIO))
    );

    let socket = root.mknod("sock", Mode::new(S_IFSOCK | 0o755), 0).unwrap();
    assert_eq!(socket.file_type(), FileType::Socket);
    assert_eq!(socket.mode().get() & S_IFMT, S_IFSOCK);
    assert_eq!(socket.mode().get() & 0o7777, 0o755);
    assert_eq!(socket.size(), 0);
    let mut byte = [0u8; 1];
    assert_eq!(
        socket.read(0, &mut byte).err(),
        Some(KernelError::Abi(Errno::ENXIO))
    );
    assert_eq!(
        socket.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::ENXIO))
    );
    assert_eq!(
        socket.truncate(0).err(),
        Some(KernelError::Abi(Errno::EINVAL))
    );
    root.unlink("sock").unwrap();
    assert_eq!(root.lookup("sock").err(), Some(KernelError::NotFound));
    for kind in [0, S_IFDIR, S_IFLNK] {
        assert_eq!(
            root.mknod("bad", Mode::new(kind | 0o600), 0).err().unwrap(),
            KernelError::InvalidArgument,
            "type {kind:o}"
        );
    }
    assert_eq!(root.lookup("device").err(), Some(KernelError::NotFound));
    assert_eq!(root.lookup("bad").err(), Some(KernelError::NotFound));

    let file = root.lookup("node").unwrap();
    assert_eq!(
        file.mknod("child", Mode::new(S_IFREG), 0).err().unwrap(),
        KernelError::Abi(Errno::ENOTDIR)
    );
}

#[test]
fn sparse_write_zero_fills_gap() {
    let (_fs, root) = fresh();
    let file = root.create("sparse", Mode::new(0o600)).unwrap();
    assert_eq!(file.write(4, b"xy").unwrap(), 2);
    let mut buf = [0xffu8; 6];
    assert_eq!(file.read(0, &mut buf).unwrap(), 6);
    assert_eq!(&buf, b"\0\0\0\0xy");
}

#[test]
fn truncate_shrinks_and_grows() {
    let (_fs, root) = fresh();
    let file = root.create("t", Mode::new(0o600)).unwrap();
    file.write(0, b"abcdef").unwrap();
    file.truncate(3).unwrap();
    assert_eq!(file.size(), 3);
    file.truncate(5).unwrap();
    let mut buf = [0xffu8; 5];
    file.read(0, &mut buf).unwrap();
    assert_eq!(&buf, b"abc\0\0");
}

#[test]
fn directory_lookup_and_readdir() {
    let (_fs, root) = fresh();
    let dir = root.mkdir("etc", Mode::new(0o755)).unwrap();
    let file = dir.create("hostname", Mode::new(0o644)).unwrap();

    assert_eq!(dir.file_type(), FileType::Dir);
    assert_eq!(dir.lookup("hostname").unwrap().ino(), file.ino());

    let entries = dir.readdir().unwrap();
    assert!(entries.iter().any(|e| e.name == "hostname"));
    assert!(entries.iter().any(|e| e.name == "." && e.ino == dir.ino()));
    assert!(
        entries
            .iter()
            .any(|e| e.name == ".." && e.ino == root.ino())
    );
    assert_eq!(entries.len(), 3);

    assert_eq!(root.lookup("etc").unwrap().ino(), dir.ino());
    assert_eq!(root.lookup("missing").err().unwrap(), KernelError::NotFound);
}

#[test]
fn readdir_cached_reuses_snapshot_until_namespace_mutation() {
    let (_fs, root) = fresh();
    root.create("a", Mode::new(0o644)).unwrap();
    let first = root.readdir_cached().unwrap();
    let second = root.readdir_cached().unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert!(first.iter().any(|entry| entry.name == "a"));

    let child = root.lookup("a").unwrap();
    child.write(0, b"data").unwrap();
    let third = root.readdir_cached().unwrap();
    assert!(Arc::ptr_eq(&first, &third));

    root.create("b", Mode::new(0o644)).unwrap();
    let after_create = root.readdir_cached().unwrap();
    assert!(!Arc::ptr_eq(&first, &after_create));
    assert!(after_create.iter().any(|entry| entry.name == "b"));
    assert!(!first.iter().any(|entry| entry.name == "b"));

    root.unlink("a").unwrap();
    let after_unlink = root.readdir_cached().unwrap();
    assert!(!after_unlink.iter().any(|entry| entry.name == "a"));
    assert!(after_unlink.iter().any(|entry| entry.name == "b"));
}

#[test]
fn directory_errors() {
    let (_fs, root) = fresh();
    let file = root.create("f", Mode::new(0o644)).unwrap();
    assert_eq!(
        root.create("f", Mode::new(0o644)).err().unwrap(),
        KernelError::AlreadyExists
    );
    assert_eq!(
        file.create("x", Mode::new(0o644)).err().unwrap(),
        KernelError::Abi(Errno::ENOTDIR)
    );
    assert_eq!(
        file.readdir().err().unwrap(),
        KernelError::Abi(Errno::ENOTDIR)
    );
    let mut buf = [0u8; 1];
    assert_eq!(
        root.read(0, &mut buf).err().unwrap(),
        KernelError::Abi(Errno::EISDIR)
    );
    let dir = root.mkdir("d", Mode::new(0o755)).unwrap();
    assert_eq!(
        root.unlink("d").err().unwrap(),
        KernelError::Abi(Errno::EISDIR)
    );
    assert_eq!(
        root.rmdir("f").err().unwrap(),
        KernelError::Abi(Errno::ENOTDIR)
    );
    dir.create("inner", Mode::new(0o644)).unwrap();
    assert_eq!(
        root.rmdir("d").err().unwrap(),
        KernelError::Abi(Errno::ENOTEMPTY)
    );
    assert!(root.rmdir("d").is_err());
}

#[test]
fn unlink_removes_file() {
    let (_fs, root) = fresh();
    root.create("gone", Mode::new(0o644)).unwrap();
    root.unlink("gone").unwrap();
    assert_eq!(root.lookup("gone").err().unwrap(), KernelError::NotFound);
    assert_eq!(root.unlink("gone").err().unwrap(), KernelError::NotFound);
}

#[test]
fn inode_file_honors_flags() {
    let (_fs, root) = fresh();
    let file = root.create("rw", Mode::new(0o644)).unwrap();

    let mut reader = InodeFile::open(Arc::clone(&file), OpenFlags::RDONLY).unwrap();
    assert_eq!(
        reader.write(b"x").err().unwrap(),
        KernelError::Abi(Errno::EBADF)
    );

    let mut writer = InodeFile::open(Arc::clone(&file), OpenFlags::WRONLY).unwrap();
    assert_eq!(writer.write(b"abc").unwrap(), 3);
    let mut buf = [0u8; 3];
    assert_eq!(
        writer.read(&mut buf).err().unwrap(),
        KernelError::Abi(Errno::EBADF)
    );

    let mut appender =
        InodeFile::open(Arc::clone(&file), OpenFlags::WRONLY | OpenFlags::APPEND).unwrap();
    appender.write(b"d").unwrap();
    assert_eq!(file.size(), 4);

    assert_eq!(
        InodeFile::open(Arc::clone(&file), OpenFlags::RDONLY | OpenFlags::DIRECTORY)
            .err()
            .unwrap(),
        KernelError::Abi(Errno::ENOTDIR)
    );
}

#[test]
fn cache_id_is_stable_and_scoped_per_instance() {
    let (fs_a, root_a) = fresh();
    let file = root_a.create("f", Mode::new(0o644)).unwrap();
    let id = file.cache_id().unwrap();
    assert_eq!(id, (fs_a.fs_id(), file.ino().get()));
    assert_eq!(file.cache_id(), Some(id));
    assert_eq!(root_a.lookup("f").unwrap().cache_id(), Some(id));
    assert_eq!(root_a.cache_id(), Some((fs_a.fs_id(), 1)));

    let (fs_b, root_b) = fresh();
    let other = root_b
        .create("f", Mode::new(0o644))
        .unwrap()
        .cache_id()
        .unwrap();
    assert_eq!(other.1, id.1);
    assert_ne!(other.0, id.0);
    assert_eq!(other, (fs_b.fs_id(), other.1));
}

#[test]
fn shared_writable_opt_in_keeps_cache_sharable_false() {
    let (_fs, root) = fresh();
    let file = root.create("mapped", Mode::new(0o644)).unwrap();
    assert!(file.shared_writable());
    assert!(!file.cache_sharable());
    assert!(root.shared_writable());
}

#[test]
fn writes_and_truncates_notify_the_hook() {
    let _guard = TEST_HOOK_LOCK.lock();
    let _reset = HookReset;
    let (_fs, root) = fresh();
    let file = root.create("hooked", Mode::new(0o644)).unwrap();

    expect(file.cache_id().unwrap());
    set_modify_hook(counting_hook);
    file.write(0, b"abc").unwrap();
    assert_eq!(HOOK_CALLS.load(Ordering::Relaxed), 1);
    file.truncate(1).unwrap();
    assert_eq!(HOOK_CALLS.load(Ordering::Relaxed), 2);
}

#[test]
fn unlink_and_rmdir_notify_the_child() {
    let _guard = TEST_HOOK_LOCK.lock();
    let _reset = HookReset;
    let (_fs, root) = fresh();
    let file = root.create("gone", Mode::new(0o644)).unwrap();
    let dir = root.mkdir("empty", Mode::new(0o755)).unwrap();

    set_modify_hook(counting_hook);
    expect(file.cache_id().unwrap());
    root.unlink("gone").unwrap();
    assert_eq!(HOOK_CALLS.load(Ordering::Relaxed), 1);

    expect(dir.cache_id().unwrap());
    root.rmdir("empty").unwrap();
    assert_eq!(HOOK_CALLS.load(Ordering::Relaxed), 1);
}

#[test]
fn xattr_set_get_list_and_remove() {
    let (_fs, root) = fresh();
    let file = root.create("attrs", Mode::new(0o644)).unwrap();

    assert_eq!(
        file.get_xattr("user.missing").err(),
        Some(KernelError::Abi(Errno::ENODATA))
    );
    file.set_xattr("user.beta", b"two", 0).unwrap();
    file.set_xattr("user.alpha", b"one", 0).unwrap();

    assert_eq!(&*file.get_xattr("user.alpha").unwrap(), b"one");
    assert_eq!(
        file.list_xattrs().unwrap(),
        vec![String::from("user.alpha"), String::from("user.beta")]
    );

    file.set_xattr("user.alpha", b"updated", xattr::REPLACE)
        .unwrap();
    assert_eq!(&*file.get_xattr("user.alpha").unwrap(), b"updated");

    file.remove_xattr("user.alpha").unwrap();
    assert_eq!(
        file.remove_xattr("user.alpha").err(),
        Some(KernelError::Abi(Errno::ENODATA))
    );
    assert_eq!(file.list_xattrs().unwrap(), vec![String::from("user.beta")]);

    file.set_xattr("user.empty", b"", 0).unwrap();
    assert_eq!(file.get_xattr("user.empty").unwrap().len(), 0);
}

#[test]
fn xattr_flags_and_namespaces() {
    let (_fs, root) = fresh();
    let file = root.create("flags", Mode::new(0o644)).unwrap();

    file.set_xattr("user.attr", b"v", 0).unwrap();
    assert_eq!(
        file.set_xattr("user.attr", b"v", xattr::CREATE).err(),
        Some(KernelError::AlreadyExists)
    );
    assert_eq!(
        file.set_xattr("user.new", b"v", xattr::REPLACE).err(),
        Some(KernelError::Abi(Errno::ENODATA))
    );
    assert_eq!(
        file.set_xattr("user.attr", b"v", xattr::CREATE | xattr::REPLACE)
            .err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(
        file.set_xattr("user.attr", b"v", 4).err(),
        Some(KernelError::InvalidArgument)
    );

    file.set_xattr("user.new", b"v", xattr::CREATE).unwrap();
    file.set_xattr("user.attr", b"v2", xattr::REPLACE).unwrap();

    for name in ["trusted.x", "security.x", "system.x", "other.x"] {
        assert_eq!(
            file.get_xattr(name).err(),
            Some(KernelError::Abi(Errno::EOPNOTSUPP)),
            "{name}"
        );
        assert_eq!(
            file.set_xattr(name, b"v", 0).err(),
            Some(KernelError::Abi(Errno::EOPNOTSUPP)),
            "{name}"
        );
    }
    for name in ["", "user."] {
        assert_eq!(
            file.get_xattr(name).err(),
            Some(KernelError::InvalidArgument),
            "{name}"
        );
    }
}

#[test]
fn xattr_is_shared_by_hard_links_and_survives_metadata_changes() {
    let (_fs, root) = fresh();
    let file = root.create("original", Mode::new(0o644)).unwrap();
    file.set_xattr("user.tag", b"shared", 0).unwrap();

    root.hard_link("alias", &file).unwrap();
    let alias = root.lookup("alias").unwrap();
    assert_eq!(&*alias.get_xattr("user.tag").unwrap(), b"shared");
    alias
        .set_xattr("user.tag", b"changed", xattr::REPLACE)
        .unwrap();
    assert_eq!(&*file.get_xattr("user.tag").unwrap(), b"changed");

    file.set_mode(Mode::new(0o600)).unwrap();
    file.write(0, b"payload").unwrap();
    file.truncate(0).unwrap();
    assert_eq!(&*file.get_xattr("user.tag").unwrap(), b"changed");
}

#[test]
fn xattr_limits() {
    let (_fs, root) = fresh();
    let names = root.create("names", Mode::new(0o644)).unwrap();
    let mut max_name = String::from("user.");
    while max_name.len() < xattr::NAME_MAX {
        max_name.push('n');
    }
    assert_eq!(max_name.len(), xattr::NAME_MAX);
    names.set_xattr(&max_name, b"v", 0).unwrap();

    let mut long_name = max_name.clone();
    long_name.push('x');
    assert_eq!(
        names.set_xattr(&long_name, b"v", 0).err(),
        Some(KernelError::Abi(Errno::ERANGE))
    );

    let values = root.create("values", Mode::new(0o644)).unwrap();
    let max_value = vec![0u8; xattr::SIZE_MAX];
    values.set_xattr("user.big", &max_value, 0).unwrap();
    assert_eq!(values.get_xattr("user.big").unwrap().len(), xattr::SIZE_MAX);

    let too_big = vec![0u8; xattr::SIZE_MAX + 1];
    assert_eq!(
        values.set_xattr("user.too_big", &too_big, 0).err(),
        Some(KernelError::Abi(Errno::E2BIG))
    );
    assert_eq!(
        values.set_xattr("user.extra", b"x", 0).err(),
        Some(KernelError::Abi(Errno::ENOSPC))
    );

    values
        .set_xattr("user.big", b"tiny", xattr::REPLACE)
        .unwrap();
    values.set_xattr("user.extra", b"x", 0).unwrap();
}

#[test]
fn wall_clock_helper_advances_with_uptime_and_clamps_epoch() {
    use super::node::wall_clock_timespec;
    assert_eq!(
        wall_clock_timespec(1_700_000_000, 0),
        kernel_abi::structs::Timespec::new(1_700_000_000, 0)
    );
    assert_eq!(
        wall_clock_timespec(1_700_000_000, 1_250_000_000),
        kernel_abi::structs::Timespec::new(1_700_000_001, 250_000_000)
    );
    assert_eq!(
        wall_clock_timespec(1_700_000_000, 5_999_999_999),
        kernel_abi::structs::Timespec::new(1_700_000_005, 999_999_999)
    );
    assert_eq!(
        wall_clock_timespec(-10, 2_500_000_000),
        kernel_abi::structs::Timespec::new(0, 500_000_000)
    );
}

#[test]
fn timestamps_track_creation_writes_truncates_and_set_times() {
    use kernel_abi::structs::Timespec;
    let original_epoch = kernel_core::time::realtime_epoch();
    kernel_core::time::set_realtime_epoch(1_700_000_000);
    let (_fs, root) = fresh();

    let file = root.create("stamped", Mode::new(0o644)).unwrap();
    let created = file.mtime();
    assert!(created.tv_sec >= 1_700_000_000);
    assert_eq!(file.atime(), created);
    assert_eq!(file.ctime(), created);
    assert!(root.mtime().tv_sec >= 1_700_000_000);

    kernel_core::time::set_realtime_epoch(1_700_000_100);
    file.write(0, b"hello").unwrap();
    let written = file.mtime();
    assert_eq!(written.tv_sec, 1_700_000_100);
    assert_eq!(file.ctime(), written);
    // Explicit timestamps are stored and ctime follows the wall clock.
    let explicit = Timespec::new(1_500_000_000, 123);
    file.set_times(Some(explicit), Some(explicit)).unwrap();
    assert_eq!(file.atime(), explicit);
    assert_eq!(file.mtime(), explicit);
    assert_eq!(file.ctime().tv_sec, 1_700_000_100);

    kernel_core::time::set_realtime_epoch(1_700_000_200);
    file.truncate(2).unwrap();
    assert_eq!(file.mtime().tv_sec, 1_700_000_200);
    assert_eq!(file.ctime().tv_sec, 1_700_000_200);
    assert_eq!(file.atime(), explicit);

    // Namespace mutations refresh the parent directory timestamps too.
    let dir = root.mkdir("sub", Mode::new(0o755)).unwrap();
    assert_eq!(dir.mtime().tv_sec, 1_700_000_200);
    kernel_core::time::set_realtime_epoch(1_700_000_300);
    root.unlink("stamped").unwrap();
    assert_eq!(root.mtime().tv_sec, 1_700_000_300);

    kernel_core::time::set_realtime_epoch(original_epoch.max(0) as u64);
}

#[test]
fn memfd_sized_sparse_files_beyond_64_mib_are_supported() {
    let (fs, root) = fresh();
    let file = root.create("memfd", Mode::new(0o600)).unwrap();
    let size = 256 * 1024 * 1024u64;
    file.truncate(size).unwrap();
    assert_eq!(file.size(), size);
    assert_eq!(fs.used_bytes(), size);

    let mut tail = [0xffu8; 32];
    assert_eq!(file.read(size - 32, &mut tail).unwrap(), 32);
    assert!(tail.iter().all(|byte| *byte == 0));

    // Sparse growth above the old 64 MiB cap does not materialize backing
    // memory until bytes are actually written.
    file.truncate(300 * 1024 * 1024).unwrap();
    assert_eq!(file.size(), 300 * 1024 * 1024);
    assert_eq!(file.write(0, b"ring-head").unwrap(), 9);
    let mut head = [0u8; 9];
    assert_eq!(file.read(0, &mut head).unwrap(), 9);
    assert_eq!(&head, b"ring-head");
    let mut middle = [0xffu8; 16];
    assert_eq!(file.read(200 * 1024 * 1024, &mut middle).unwrap(), 16);
    assert!(middle.iter().all(|byte| *byte == 0));
}

#[test]
fn truncate_to_max_size_stays_sparse() {
    let (fs, root) = fresh();
    let file = root.create("ring", Mode::new(0o600)).unwrap();
    file.truncate(TMPFS_MAX_FILE_SIZE).unwrap();
    assert_eq!(file.size(), TMPFS_MAX_FILE_SIZE);
    assert_eq!(fs.used_bytes(), TMPFS_MAX_FILE_SIZE);

    let mut tail = [0xffu8; 16];
    assert_eq!(file.read(TMPFS_MAX_FILE_SIZE - 16, &mut tail).unwrap(), 16);
    assert!(tail.iter().all(|byte| *byte == 0));

    file.write(0, b"header").unwrap();
    let mut head = [0u8; 6];
    assert_eq!(file.read(0, &mut head).unwrap(), 6);
    assert_eq!(&head, b"header");

    // Shrinking releases the logical accounting and keeps the written prefix.
    file.truncate(8).unwrap();
    assert_eq!(file.size(), 8);
    assert_eq!(fs.used_bytes(), 8);
    let mut small = [0xffu8; 8];
    assert_eq!(file.read(0, &mut small).unwrap(), 8);
    assert_eq!(&small, b"header\0\0");
}
