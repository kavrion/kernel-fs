//! Host tests for devtmpfs: fixed nodes, block devices and the dynamic
//! character registry (lookup, readdir, permissions and teardown).

use super::*;
use crate::block::test_support::VecBlockDevice;
use crate::block::{BlockDevice, SECTOR_SIZE};
use crate::char::{self, CharDevice};
use crate::mount::MountFlags;
use crate::vfs::{FileSystem, FileType, InodeRef, S_IFBLK, S_IFCHR, S_IFDIR, S_IFMT, S_IFREG};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

mod symlink;

static TEST_LOCK: SpinLock<()> = SpinLock::new(());
static CONSOLE_BYTES: AtomicUsize = AtomicUsize::new(0);
static CONSOLE_INPUT: AtomicU64 = AtomicU64::new(0);

fn test_write(data: &[u8]) {
    CONSOLE_BYTES.fetch_add(data.len(), Ordering::Relaxed);
}

fn test_read(buffer: &mut [u8]) -> usize {
    if buffer.is_empty() {
        return 0;
    }
    buffer[0] = CONSOLE_INPUT.load(Ordering::Relaxed) as u8;
    1
}

fn mounted() -> InodeRef {
    DevFs::new().mount("devtmpfs", MountFlags::empty()).unwrap()
}

fn pattern_device(sectors: usize) -> Arc<dyn BlockDevice> {
    let mut data = vec![0u8; sectors * SECTOR_SIZE as usize];
    for (index, chunk) in data.chunks_mut(SECTOR_SIZE as usize).enumerate() {
        chunk.fill(index as u8);
    }
    Arc::new(VecBlockDevice::from_bytes(SECTOR_SIZE as u32, data))
}

#[test]
fn mount_builds_the_expected_tree() {
    let _guard = TEST_LOCK.lock();
    reset_block_devices();
    let root = mounted();
    assert_eq!(root.file_type(), FileType::Dir);
    assert_eq!(root.ino(), Ino::new(ROOT_INO));

    let mut names: Vec<String> = root
        .readdir()
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    names.sort();
    let expected = [
        ".", "..", "console", "fd", "full", "null", "ptmx", "pts", "random", "shm", "stderr",
        "stdin", "stdout", "tty", "tty0", "tty1", "ttyS0", "urandom", "zero",
    ];
    assert_eq!(names, expected);

    let entries = root.readdir().unwrap();
    assert_eq!(entries.len(), 19);
    assert!(
        entries
            .iter()
            .any(|entry| entry.name == "." && entry.ino == root.ino())
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry.name == ".." && entry.ino == root.ino())
    );

    assert_eq!(
        root.lookup("null").unwrap().file_type(),
        FileType::CharDevice
    );
    let fd = root.lookup("fd").unwrap();
    assert_eq!(fd.file_type(), FileType::Symlink);
    let mut target = [0u8; 13];
    assert_eq!(fd.read(0, &mut target).unwrap(), 13);
    assert_eq!(&target, b"/proc/self/fd");
    assert_eq!(root.lookup("missing").err().unwrap(), KernelError::NotFound);
    assert_eq!(
        root.lookup("..").err().unwrap(),
        KernelError::InvalidArgument
    );
}

#[test]
fn nodes_are_character_devices() {
    let root = mounted();
    for name in ["null", "zero", "full", "random", "urandom", "ptmx"] {
        let node = root.lookup(name).unwrap();
        assert_eq!(node.file_type(), FileType::CharDevice);
        assert_eq!(node.mode().get() & S_IFMT, S_IFCHR);
        assert_eq!(node.mode().get(), S_IFCHR | 0o666);
        assert_eq!(node.size(), 0);
    }
    for name in ["console", "tty", "tty0", "ttyS0", "tty1"] {
        let node = root.lookup(name).unwrap();
        assert_eq!(node.file_type(), FileType::CharDevice);
        assert_eq!(node.mode().get(), S_IFCHR | 0o600);
    }
    let pts = root.lookup("pts").unwrap();
    assert_eq!(pts.file_type(), FileType::Dir);
    assert_eq!(pts.mode().get(), S_IFDIR | 0o755);
    assert_eq!(pts.readdir().unwrap().len(), 2);
    assert_ne!(root.mode().get() & S_IFMT, S_IFREG);
}

#[test]
fn null_zero_and_full_behave() {
    let root = mounted();
    let null = root.lookup("null").unwrap();
    let mut untouched = [0xaau8; 8];
    assert_eq!(null.read(0, &mut untouched).unwrap(), 0);
    assert_eq!(untouched, [0xaau8; 8]);
    assert_eq!(null.write(0, b"discard").unwrap(), 7);

    let zero = root.lookup("zero").unwrap();
    let mut zeros = [0xffu8; 16];
    assert_eq!(zero.read(123, &mut zeros).unwrap(), 16);
    assert_eq!(zeros, [0u8; 16]);
    assert_eq!(zero.write(0, b"ignored").unwrap(), 7);

    let full = root.lookup("full").unwrap();
    let mut full_buffer = [0xffu8; 4];
    assert_eq!(full.read(0, &mut full_buffer).unwrap(), 4);
    assert_eq!(full_buffer, [0u8; 4]);
    assert_eq!(
        full.write(0, b"x").err().unwrap(),
        KernelError::Abi(Errno::ENOSPC)
    );
}

#[test]
fn random_is_seeded_per_node() {
    let root = mounted();
    let random = root.lookup("random").unwrap();
    let urandom = root.lookup("urandom").unwrap();

    let mut first = [0u8; 64];
    assert_eq!(random.read(0, &mut first).unwrap(), 64);
    assert!(first.iter().any(|byte| *byte != 0));

    let mut second = [0u8; 64];
    assert_eq!(random.read(0, &mut second).unwrap(), 64);
    assert_ne!(first, second);

    let mut other = [0u8; 64];
    assert_eq!(urandom.read(0, &mut other).unwrap(), 64);
    assert_ne!(first, other);

    assert_eq!(random.write(0, b"seed").unwrap(), 4);
    assert_eq!(urandom.write(0, b"seed").unwrap(), 4);
}

#[test]
fn console_uses_installed_callbacks() {
    let _guard = TEST_LOCK.lock();
    *CONSOLE_IO.lock() = None;
    CONSOLE_BYTES.store(0, Ordering::Relaxed);
    CONSOLE_INPUT.store(b'Z' as u64, Ordering::Relaxed);

    let root = mounted();
    for name in ["console", "tty"] {
        let node = root.lookup(name).unwrap();
        assert_eq!(
            node.read(0, &mut [0u8; 4]).err().unwrap(),
            KernelError::Abi(Errno::ENXIO)
        );
        assert_eq!(
            node.write(0, b"x").err().unwrap(),
            KernelError::Abi(Errno::ENXIO)
        );
    }

    set_console_io(test_write, test_read).unwrap();
    assert_eq!(
        set_console_io(test_write, test_read).err().unwrap(),
        KernelError::AlreadyExists
    );

    let console = root.lookup("console").unwrap();
    assert_eq!(console.write(0, b"hello").unwrap(), 5);
    assert_eq!(CONSOLE_BYTES.load(Ordering::Relaxed), 5);

    let mut input = [0u8; 4];
    assert_eq!(console.read(0, &mut input).unwrap(), 1);
    assert_eq!(input[0], b'Z');

    *CONSOLE_IO.lock() = None;
    assert_eq!(
        console.read(0, &mut input).err().unwrap(),
        KernelError::Abi(Errno::ENXIO)
    );
}

#[test]
fn serial_and_virtual_tty_aliases_share_the_console_callbacks() {
    let _guard = TEST_LOCK.lock();
    *CONSOLE_IO.lock() = None;
    CONSOLE_BYTES.store(0, Ordering::Relaxed);
    CONSOLE_INPUT.store(b'S' as u64, Ordering::Relaxed);

    let root = mounted();
    set_console_io(test_write, test_read).unwrap();

    for name in ["ttyS0", "tty0", "tty1"] {
        let node = root.lookup(name).unwrap();
        assert_eq!(node.file_type(), FileType::CharDevice);
        assert_eq!(node.mode().get(), S_IFCHR | 0o600);
        assert_eq!(node.write(0, b"serial").unwrap(), 6);
        let mut input = [0u8; 2];
        assert_eq!(node.read(0, &mut input).unwrap(), 1);
        assert_eq!(input[0], b'S');
    }
    assert_eq!(CONSOLE_BYTES.load(Ordering::Relaxed), 18);
    assert_eq!(fixed_device_numbers("ttyS0"), Some((4, 64)));
    assert_eq!(fixed_device_numbers("tty0"), Some((4, 0)));
    assert_eq!(fixed_device_numbers("tty1"), Some((4, 1)));
    assert_eq!(fixed_device_numbers("console"), Some((5, 1)));

    let numbers = char_device_numbers();
    for name in ["ttyS0", "tty0", "tty1", "console"] {
        assert!(
            numbers.iter().any(|entry| entry.0 == name),
            "missing {name}"
        );
    }
    *CONSOLE_IO.lock() = None;
}

#[test]
fn block_device_numbers_and_sizes_follow_the_registry() {
    let _guard = TEST_LOCK.lock();
    reset_block_devices();
    register_block_device("vdb", pattern_device(4), 4 * SECTOR_SIZE, true).unwrap();
    register_block_device("vda", pattern_device(2), 2 * SECTOR_SIZE, true).unwrap();

    assert_eq!(block_device_numbers("vda"), Some((BLOCK_MAJOR, 0)));
    assert_eq!(block_device_numbers("vdb"), Some((BLOCK_MAJOR, 1)));
    assert_eq!(block_device_numbers("missing"), None);
    assert_eq!(block_device_size("vda"), Some(2 * SECTOR_SIZE));
    assert_eq!(block_device_size("missing"), None);
    reset_block_devices();
}

#[test]
fn mutations_are_not_supported() {
    let root = mounted();
    let null = root.lookup("null").unwrap();
    assert_eq!(
        root.create("new", Mode::new(0o644)).err().unwrap(),
        KernelError::NotSupported
    );
    assert_eq!(
        root.mkdir("dir", Mode::new(0o755)).err().unwrap(),
        KernelError::NotSupported
    );
    assert_eq!(
        root.unlink("null").err().unwrap(),
        KernelError::NotSupported
    );
    assert_eq!(null.truncate(0).err().unwrap(), KernelError::NotSupported);
    assert_eq!(
        root.read(0, &mut [0u8; 1]).err().unwrap(),
        KernelError::NotSupported
    );
}

#[test]
fn block_devices_register_after_mount_and_read_by_sectors() {
    let _guard = TEST_LOCK.lock();
    reset_block_devices();
    let root = mounted();

    register_block_device("vda1", pattern_device(4), 4 * SECTOR_SIZE, true).unwrap();
    let node = root.lookup("vda1").unwrap();
    assert_eq!(node.file_type(), FileType::BlockDevice);
    assert_eq!(node.mode().get(), S_IFBLK | BLOCK_PERMISSIONS);
    assert_eq!(node.size(), 4 * SECTOR_SIZE);
    assert_eq!(node.cache_id(), None);
    assert_eq!(node.ino(), root.lookup("vda1").unwrap().ino());

    let mut buffer = [0u8; 1024];
    assert_eq!(node.read(0, &mut buffer).unwrap(), 1024);
    assert_eq!(&buffer[..SECTOR_SIZE as usize], &[0u8; 512]);
    assert_eq!(&buffer[SECTOR_SIZE as usize..], &[1u8; 512]);

    let mut second = [0u8; 512];
    assert_eq!(node.read(SECTOR_SIZE, &mut second).unwrap(), 512);
    assert_eq!(second, [1u8; 512]);

    assert_eq!(node.read(1, &mut second), Err(KernelError::InvalidArgument));
    assert_eq!(
        node.read(0, &mut [0u8; 513]),
        Err(KernelError::InvalidArgument)
    );
    assert_eq!(
        node.read(4 * SECTOR_SIZE, &mut second),
        Err(KernelError::InvalidArgument)
    );
    assert_eq!(
        node.write(0, b"x").err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        node.truncate(0).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );

    assert!(block_device("vda1").is_ok());
    assert_eq!(block_device_names(), vec![String::from("vda1")]);
    unregister_block_device("vda1").unwrap();
    assert_eq!(root.lookup("vda1").err().unwrap(), KernelError::NotFound);
    assert_eq!(block_device("vda1").err(), Some(KernelError::NotFound));
    assert!(
        root.readdir()
            .unwrap()
            .iter()
            .all(|entry| entry.name != "vda1")
    );
}

#[test]
fn block_devices_registered_before_mount_are_sorted() {
    let _guard = TEST_LOCK.lock();
    reset_block_devices();
    register_block_device("vdb", pattern_device(2), 2 * SECTOR_SIZE, true).unwrap();
    register_block_device("vda", pattern_device(2), 2 * SECTOR_SIZE, true).unwrap();

    let root = mounted();
    let names: Vec<String> = root
        .readdir()
        .unwrap()
        .into_iter()
        .filter(|entry| entry.file_type == FileType::BlockDevice)
        .map(|entry| entry.name)
        .collect();
    assert_eq!(names, vec![String::from("vda"), String::from("vdb")]);

    let first = root.lookup("vda").unwrap();
    let second = root.lookup("vda").unwrap();
    assert_eq!(first.ino(), second.ino());
    assert_eq!(first.mode().get(), S_IFBLK | 0o660);

    reset_block_devices();
    assert_eq!(root.lookup("vda").err().unwrap(), KernelError::NotFound);
    assert!(block_device_names().is_empty());
}

#[test]
fn block_device_names_are_validated() {
    let _guard = TEST_LOCK.lock();
    reset_block_devices();

    for name in ["", ".", "..", "a/b"] {
        assert_eq!(
            register_block_device(name, pattern_device(1), SECTOR_SIZE, true).err(),
            Some(KernelError::InvalidArgument)
        );
    }
    for name in ["null", "console", "pts", "shm"] {
        assert_eq!(
            register_block_device(name, pattern_device(1), SECTOR_SIZE, true).err(),
            Some(KernelError::AlreadyExists)
        );
    }

    let long = "a".repeat(MAX_BLOCK_NAME_LEN + 1);
    assert_eq!(
        register_block_device(&long, pattern_device(1), SECTOR_SIZE, true).err(),
        Some(KernelError::InvalidArgument)
    );

    register_block_device("vda", pattern_device(1), SECTOR_SIZE, true).unwrap();
    assert_eq!(
        register_block_device("vda", pattern_device(1), SECTOR_SIZE, true).err(),
        Some(KernelError::AlreadyExists)
    );
    assert_eq!(
        unregister_block_device("missing").err(),
        Some(KernelError::NotFound)
    );
    reset_block_devices();
}

#[test]
fn writable_block_nodes_accept_sector_writes_and_flush() {
    let _guard = TEST_LOCK.lock();
    reset_block_devices();
    let root = mounted();
    register_block_device("vdz", pattern_device(2), 2 * SECTOR_SIZE, false).unwrap();
    let node = root.lookup("vdz").unwrap();
    assert_eq!(
        node.write(0, b"x").err().unwrap(),
        KernelError::InvalidArgument
    );
    let mut payload = [0u8; 512];
    payload[..4].copy_from_slice(b"test");
    assert_eq!(node.write(SECTOR_SIZE, &payload).unwrap(), 512);
    let mut readback = [0u8; 512];
    assert_eq!(node.read(SECTOR_SIZE, &mut readback).unwrap(), 512);
    assert_eq!(readback, payload);
    assert_eq!(node.sync(), Ok(()));
    // Out-of-bounds writes are rejected.
    assert_eq!(
        node.write(2 * SECTOR_SIZE, &payload).err().unwrap(),
        KernelError::InvalidArgument
    );
    reset_block_devices();
}

/// Host-only character node with observable read/write/ioctl calls.
struct MockChar {
    reads: AtomicUsize,
    writes: AtomicUsize,
    ioctls: AtomicUsize,
}

impl MockChar {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            reads: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            ioctls: AtomicUsize::new(0),
        })
    }
}

impl CharDevice for MockChar {
    fn read(&self, _offset: u64, buffer: &mut [u8]) -> KernelResult<usize> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        buffer.fill(b'c');
        Ok(buffer.len())
    }

    fn write(&self, _offset: u64, data: &[u8]) -> KernelResult<usize> {
        self.writes.fetch_add(1, Ordering::Relaxed);
        Ok(data.len())
    }

    fn ioctl(&self, request: u32, _arg: u64) -> KernelResult<i64> {
        self.ioctls.fetch_add(1, Ordering::Relaxed);
        Ok(i64::from(request) + 1)
    }

    fn is_tty(&self) -> bool {
        false
    }
}

#[test]
fn char_devices_register_after_mount_with_nested_directories() {
    let _guard = TEST_LOCK.lock();
    reset_block_devices();
    reset_char_devices();
    let root = mounted();

    let mock = MockChar::new();
    register_char_device(
        "dri/card0",
        226,
        0,
        Arc::clone(&mock) as Arc<dyn CharDevice>,
    )
    .unwrap();

    let dri = root.lookup("dri").unwrap();
    assert_eq!(dri.file_type(), FileType::Dir);
    assert_eq!(dri.mode().get(), S_IFDIR | 0o755);
    let card = dri.lookup("card0").unwrap();
    assert_eq!(card.file_type(), FileType::CharDevice);
    assert_eq!(card.mode().get(), S_IFCHR | 0o600);
    assert_eq!(card.size(), 0);
    assert_eq!(card.cache_id(), None);
    assert_eq!(card.ino(), char::entry("dri/card0").unwrap().ino);
    assert_eq!(char::entry("dri/card0").unwrap().major, 226);
    assert_eq!(char::entry("dri/card0").unwrap().minor, 0);

    let mut names: Vec<String> = dri
        .readdir()
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![String::from("."), String::from(".."), String::from("card0")]
    );
    assert!(
        root.readdir()
            .unwrap()
            .iter()
            .any(|entry| entry.name == "dri" && entry.file_type == FileType::Dir)
    );

    let mut buffer = [0u8; 4];
    assert_eq!(card.read(7, &mut buffer).unwrap(), 4);
    assert_eq!(buffer, *b"cccc");
    assert_eq!(card.write(7, b"xy").unwrap(), 2);
    assert_eq!(mock.reads.load(Ordering::Relaxed), 1);
    assert_eq!(mock.writes.load(Ordering::Relaxed), 1);
    assert_eq!(char_device("dri/card0").unwrap().ioctl(9, 0).unwrap(), 10);
    assert_eq!(mock.ioctls.load(Ordering::Relaxed), 1);
    assert!(char_device_names().contains(&String::from("dri/card0")));

    unregister_char_device("dri/card0").unwrap();
    assert_eq!(root.lookup("dri").err(), Some(KernelError::NotFound));
    assert_eq!(char_device("dri/card0").err(), Some(KernelError::NotFound));
    assert!(
        root.readdir()
            .unwrap()
            .iter()
            .all(|entry| entry.name != "dri")
    );
    reset_char_devices();
}

#[test]
fn char_registry_validates_names_and_collisions() {
    let _guard = TEST_LOCK.lock();
    reset_block_devices();
    reset_char_devices();

    for name in ["", ".", "..", "dri/", "/dri", "dri//card0", "a/../b"] {
        assert_eq!(
            register_char_device(name, 1, 1, MockChar::new() as Arc<dyn CharDevice>).err(),
            Some(KernelError::InvalidArgument),
            "{name}"
        );
    }
    for name in [
        "null", "console", "pts", "pts/0", "shm", "ttyS0", "tty0", "tty1",
    ] {
        assert_eq!(
            register_char_device(name, 1, 1, MockChar::new() as Arc<dyn CharDevice>).err(),
            Some(KernelError::AlreadyExists),
            "{name}"
        );
    }

    register_block_device("vda", pattern_device(1), SECTOR_SIZE, true).unwrap();
    assert_eq!(
        register_char_device("vda", 1, 1, MockChar::new() as Arc<dyn CharDevice>).err(),
        Some(KernelError::AlreadyExists)
    );
    reset_block_devices();

    register_char_device("dri/card0", 1, 1, MockChar::new() as Arc<dyn CharDevice>).unwrap();
    assert_eq!(
        register_char_device("dri/card0", 1, 1, MockChar::new() as Arc<dyn CharDevice>).err(),
        Some(KernelError::AlreadyExists)
    );
    // A block node cannot reuse a live dynamic character directory, and
    // a character file cannot shadow that directory either.
    assert_eq!(
        register_block_device("dri", pattern_device(1), SECTOR_SIZE, true).err(),
        Some(KernelError::AlreadyExists)
    );
    assert_eq!(
        register_char_device("dri", 1, 1, MockChar::new() as Arc<dyn CharDevice>).err(),
        Some(KernelError::AlreadyExists)
    );
    // Adding a sibling keeps the directory alive; removing it does not.
    register_char_device(
        "dri/renderD128",
        226,
        128,
        MockChar::new() as Arc<dyn CharDevice>,
    )
    .unwrap();
    unregister_char_device("dri/card0").unwrap();
    assert!(char::directory("dri").is_some());
    unregister_char_device("dri/renderD128").unwrap();
    assert!(char::directory("dri").is_none());
    // The inverse collision: an existing file blocks a nested child.
    register_char_device("plain", 1, 1, MockChar::new() as Arc<dyn CharDevice>).unwrap();
    assert_eq!(
        register_char_device("plain/child", 1, 1, MockChar::new() as Arc<dyn CharDevice>).err(),
        Some(KernelError::AlreadyExists)
    );
    unregister_char_device("plain").unwrap();
    assert_eq!(
        unregister_char_device("missing").err(),
        Some(KernelError::NotFound)
    );
    reset_char_devices();
}

#[test]
fn char_registry_directories_report_the_root_as_parent() {
    let _guard = TEST_LOCK.lock();
    reset_char_devices();
    let root = mounted();
    register_char_device("dri/card0", 226, 0, MockChar::new() as Arc<dyn CharDevice>).unwrap();
    let dri = root.lookup("dri").unwrap();
    let entries = dri.readdir().unwrap();
    let parent = entries.iter().find(|entry| entry.name == "..").unwrap().ino;
    assert_eq!(parent, Ino::new(ROOT_INO));
    reset_char_devices();
}

#[test]
fn fixed_tty_nodes_accept_metadata_updates_and_preserve_type() {
    let _guard = TEST_LOCK.lock();
    let root = mounted();
    let tty = root.lookup("ttyS0").unwrap();
    assert_eq!(tty.mode().get(), S_IFCHR | 0o600);
    assert_eq!((tty.uid(), tty.gid()), (0, 0));

    // agetty/login do fchown(tty, 0, tty_gid) and fchmod(tty, 0600).
    assert_eq!(tty.set_owner(0, 5), Ok(()));
    assert_eq!(tty.set_mode(Mode::new(0o620)), Ok(()));
    let again = root.lookup("ttyS0").unwrap();
    assert_eq!(again.mode().get(), S_IFCHR | 0o620);
    assert_eq!((again.uid(), again.gid()), (0, 5));

    // Passing file-type bits to set_mode must not turn the node into a file.
    assert_eq!(again.set_mode(Mode::new(S_IFREG | 0o644)), Ok(()));
    assert_eq!(again.mode().get(), S_IFCHR | 0o644);
    assert_eq!(again.file_type(), FileType::CharDevice);

    // Sibling nodes keep their own metadata.
    let tty1 = root.lookup("tty1").unwrap();
    assert_eq!(tty1.mode().get(), S_IFCHR | 0o600);
    assert_eq!((tty1.uid(), tty1.gid()), (0, 0));
}

#[test]
fn directories_accept_metadata_updates_and_preserve_directory_type() {
    let _guard = TEST_LOCK.lock();
    let root = mounted();
    assert_eq!(root.set_owner(1, 2), Ok(()));
    assert_eq!(root.set_mode(Mode::new(S_IFBLK | 0o750)), Ok(()));
    assert_eq!(root.mode().get(), S_IFDIR | 0o750);
    assert_eq!((root.uid(), root.gid()), (1, 2));
    assert_eq!(root.file_type(), FileType::Dir);

    let pts = root.lookup("pts").unwrap();
    assert_eq!(pts.set_owner(3, 4), Ok(()));
    assert_eq!(pts.set_mode(Mode::new(0o711)), Ok(()));
    assert_eq!(pts.mode().get(), S_IFDIR | 0o711);
    assert_eq!((pts.uid(), pts.gid()), (3, 4));

    let shm = root.lookup("shm").unwrap();
    assert_eq!(shm.mode().get(), S_IFDIR | 0o1777);
}

#[test]
fn block_inode_metadata_persists_across_lookups() {
    let _guard = TEST_LOCK.lock();
    reset_block_devices();
    register_block_device("vda", pattern_device(1), SECTOR_SIZE, true).unwrap();
    let root = mounted();
    let first = root.lookup("vda").unwrap();
    assert_eq!(first.mode().get(), S_IFBLK | 0o660);
    assert_eq!(first.set_owner(10, 20), Ok(()));
    assert_eq!(first.set_mode(Mode::new(S_IFCHR | 0o640)), Ok(()));

    let second = root.lookup("vda").unwrap();
    assert_eq!(second.mode().get(), S_IFBLK | 0o640);
    assert_eq!((second.uid(), second.gid()), (10, 20));
    assert_eq!(second.file_type(), FileType::BlockDevice);
    reset_block_devices();
}

#[test]
fn char_inode_and_directory_metadata_persist_across_lookups() {
    let _guard = TEST_LOCK.lock();
    reset_char_devices();
    register_char_device("dri/card0", 226, 0, MockChar::new() as Arc<dyn CharDevice>).unwrap();
    let root = mounted();

    let card = root.lookup("dri").unwrap().lookup("card0").unwrap();
    assert_eq!(card.set_owner(7, 8), Ok(()));
    assert_eq!(card.set_mode(Mode::new(S_IFBLK | 0o660)), Ok(()));
    let card_again = root.lookup("dri").unwrap().lookup("card0").unwrap();
    assert_eq!(card_again.mode().get(), S_IFCHR | 0o660);
    assert_eq!((card_again.uid(), card_again.gid()), (7, 8));

    let dri = root.lookup("dri").unwrap();
    assert_eq!(dri.set_owner(5, 6), Ok(()));
    assert_eq!(dri.set_mode(Mode::new(0o700)), Ok(()));
    let dri_again = root.lookup("dri").unwrap();
    assert_eq!(dri_again.mode().get(), S_IFDIR | 0o700);
    assert_eq!((dri_again.uid(), dri_again.gid()), (5, 6));

    unregister_char_device("dri/card0").unwrap();
    reset_char_devices();
}
