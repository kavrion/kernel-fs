use super::*;
use crate::block::test_support::VecBlockDevice;
use crate::vfs::FileType;
use core::sync::atomic::{AtomicU32, Ordering};

use ext4_ro::{Error as Ext4Error, WriteError};
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};

#[derive(Default)]
struct ZeroDevice {
    reads: AtomicU32,
}

impl BlockDevice for ZeroDevice {
    fn block_size(&self) -> u32 {
        crate::block::BLOCK_SIZE
    }

    fn read_blocks(&self, _first: u64, buf: &mut [u8]) -> KernelResult<()> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        buf.fill(0);
        Ok(())
    }
}

#[test]
fn device_adapter_forwards_block_size_and_reads() {
    let inner = Arc::new(ZeroDevice::default());
    let mut device = Ext4Device::new(inner.clone());
    assert_eq!(ext4_ro::BlockDevice::block_size(&device), 512);
    let mut buffer = [0xffu8; 1024];
    assert!(ext4_ro::BlockDevice::read_blocks(&mut device, 2, &mut buffer).is_ok());
    assert_eq!(buffer, [0u8; 1024]);
    assert_eq!(inner.reads.load(Ordering::Relaxed), 1);
    assert!(!ext4_ro::WritableBlockDevice::barrier(&mut device).is_err());
}

#[test]
fn device_adapter_forwards_writes_when_writable() {
    let inner = Arc::new(VecBlockDevice::from_bytes(512, vec![0u8; 4096]));
    let mut device = Ext4Device::new(inner.clone());
    let payload = [0x5au8; 1024];
    ext4_ro::WritableBlockDevice::write_blocks(&mut device, 2, &payload).unwrap();
    // Small writes are buffered in the block cache until the barrier.
    let mut readback = [0u8; 1024];
    ext4_ro::BlockDevice::read_blocks(&mut device, 2, &mut readback).unwrap();
    assert_eq!(readback, payload);
    ext4_ro::WritableBlockDevice::barrier(&mut device).unwrap();
    assert_eq!(inner.snapshot(1024, 1024), payload);
}

#[test]
fn device_adapter_maps_write_errors() {
    let inner = Arc::new(ZeroDevice::default());
    let mut device = Ext4Device::new(inner);
    assert_eq!(
        ext4_ro::WritableBlockDevice::write_blocks(&mut device, 0, &[0u8; 512]),
        Err(Ext4Error::Io)
    );
}

#[test]
fn non_ext4_device_fails_mount_with_typed_error() {
    let device: Arc<dyn BlockDevice> = Arc::new(ZeroDevice::default());
    assert_eq!(Ext4Fs::new(device).err().unwrap(), KernelError::Corrupted);
}

#[test]
fn mount_mode_requires_a_writable_device_for_read_write() {
    assert_eq!(
        check_mount_mode(MountFlags::empty(), false),
        Err(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(check_mount_mode(MountFlags::RDONLY, false), Ok(()));
    assert_eq!(check_mount_mode(MountFlags::empty(), true), Ok(()));
    assert_eq!(check_mount_mode(MountFlags::RDONLY, true), Ok(()));
}

#[test]
fn ext4_errors_map_to_kernel_errors() {
    assert_eq!(map_error(Ext4Error::NotFound), KernelError::NotFound);
    assert_eq!(
        map_error(Ext4Error::NotADirectory),
        KernelError::Abi(Errno::ENOTDIR)
    );
    assert_eq!(
        map_error(Ext4Error::NotAFile),
        KernelError::Abi(Errno::EISDIR)
    );
    assert_eq!(
        map_error(Ext4Error::UnsupportedFeature),
        KernelError::NotSupported
    );
    assert_eq!(map_error(Ext4Error::BadMagic), KernelError::Corrupted);
    assert_eq!(map_error(Ext4Error::NoMemory), KernelError::NoMemory);
}

#[test]
fn write_errors_map_to_precise_errnos() {
    assert_eq!(
        map_write_error(WriteError::NoSpace),
        KernelError::Abi(Errno::ENOSPC)
    );
    assert_eq!(
        map_write_error(WriteError::AlreadyExists),
        KernelError::AlreadyExists
    );
    assert_eq!(
        map_write_error(WriteError::FileTooLarge),
        KernelError::Abi(Errno::EFBIG)
    );
    assert_eq!(
        map_write_error(WriteError::NotEmpty),
        KernelError::Abi(Errno::ENOTEMPTY)
    );
    assert_eq!(
        map_write_error(WriteError::IsADirectory),
        KernelError::Abi(Errno::EISDIR)
    );
    assert_eq!(
        map_write_error(WriteError::TooManyLinks),
        KernelError::Abi(Errno::EMLINK)
    );
    assert_eq!(
        map_write_error(WriteError::InvalidRename),
        KernelError::Abi(Errno::EINVAL)
    );
    assert_eq!(
        map_write_error(WriteError::Filesystem(Ext4Error::NotFound)),
        KernelError::NotFound
    );
    assert_eq!(
        map_write_error(WriteError::Filesystem(Ext4Error::NoMemory)),
        KernelError::NoMemory
    );
}

#[test]
fn child_paths_match_the_library_root_convention() {
    assert_eq!(child_path("/", "a"), "/a");
    assert_eq!(child_path("/a", "b"), "/a/b");
    assert_eq!(child_path("/a/b", "c"), "/a/b/c");
}

const TEST_FS_BLOCK: usize = 4096;
const TEST_IMAGE_BLOCKS: usize = 128;
const TEST_IMAGE_SIZE: usize = TEST_FS_BLOCK * TEST_IMAGE_BLOCKS;
const TEST_DEVICE_BLOCK: u32 = 512;
const TEST_INODE_SIZE: usize = 256;
const TEST_INODES: u32 = 32;
const TEST_ROOT_INO: u32 = 2;
const TEST_CHILD_INO: u32 = 13;
const TEST_INODE_TABLE_BLOCK: usize = 3;
const TEST_ROOT_DIR_BLOCK: usize = 6;
const TEST_ROOT_ATIME: u32 = 1_700_000_000;
const TEST_ROOT_MTIME: u32 = 1_700_000_002;
const TEST_ROOT_CTIME: u32 = 1_700_000_001;
const TEST_CHILD_ATIME: u32 = 1_600_000_000;
const TEST_CHILD_MTIME: u32 = 1_600_000_002;
const TEST_CHILD_CTIME: u32 = 1_600_000_001;

struct ReadOnlyDevice(Arc<VecBlockDevice>);

impl BlockDevice for ReadOnlyDevice {
    fn block_size(&self) -> u32 {
        self.0.block_size()
    }

    fn read_blocks(&self, first: u64, buf: &mut [u8]) -> KernelResult<()> {
        self.0.read_blocks(first, buf)
    }
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn extent_root(physical: u64) -> [u8; 60] {
    let mut block = [0u8; 60];
    put_u16(&mut block[..], 0, ext4_ro::EXTENT_MAGIC);
    put_u16(&mut block[..], 2, 1);
    put_u16(&mut block[..], 4, 4);
    put_u16(&mut block[..], 6, 0);
    put_u32(&mut block[..], 8, 0);
    put_u32(&mut block[..], 12, 0);
    put_u16(&mut block[..], 16, 1);
    put_u16(&mut block[..], 18, (physical >> 32) as u16);
    put_u32(&mut block[..], 20, physical as u32);
    block
}

fn root_inode() -> ext4_ro::Inode {
    ext4_ro::Inode {
        ino: TEST_ROOT_INO,
        mode: 0o040755,
        uid: 0,
        gid: 0,
        size: TEST_FS_BLOCK as u64,
        atime: TEST_ROOT_ATIME,
        ctime: TEST_ROOT_CTIME,
        mtime: TEST_ROOT_MTIME,
        dtime: 0,
        links_count: 2,
        blocks: 8,
        flags: ext4_ro::EXTENTS_FL,
        generation: 0,
        file_acl: 0,
        block: extent_root(TEST_ROOT_DIR_BLOCK as u64),
        extra_isize: 32,
        projid: 0,
    }
}

fn child_inode() -> ext4_ro::Inode {
    ext4_ro::Inode {
        ino: TEST_CHILD_INO,
        mode: 0o100644,
        uid: 1000,
        gid: 1000,
        size: 0,
        atime: TEST_CHILD_ATIME,
        ctime: TEST_CHILD_CTIME,
        mtime: TEST_CHILD_MTIME,
        dtime: 0,
        links_count: 1,
        blocks: 0,
        flags: 0,
        generation: 0,
        file_acl: 0,
        block: [0u8; 60],
        extra_isize: 32,
        projid: 0,
    }
}

fn encode_inode(image: &mut [u8], ino: u32, inode: &ext4_ro::Inode) {
    let offset = TEST_INODE_TABLE_BLOCK * TEST_FS_BLOCK + (ino as usize - 1) * TEST_INODE_SIZE;
    let raw = &mut image[offset..offset + TEST_INODE_SIZE];
    inode.encode(raw).unwrap();
}

fn write_dirent(block: &mut [u8], offset: usize, ino: u32, rec_len: u16, name: &[u8], kind: u8) {
    put_u32(block, offset, ino);
    put_u16(block, offset + 4, rec_len);
    block[offset + 6] = u8::try_from(name.len()).unwrap();
    block[offset + 7] = kind;
    block[offset + 8..offset + 8 + name.len()].copy_from_slice(name);
}

/// Minimal clean ext4 image with one root directory and `hello.txt`.
fn synthetic_image() -> Vec<u8> {
    let mut image = vec![0u8; TEST_IMAGE_SIZE];
    let sb = 1024usize;
    put_u32(&mut image, sb, TEST_INODES);
    put_u32(&mut image, sb + 4, TEST_IMAGE_BLOCKS as u32);
    put_u32(&mut image, sb + 12, 100);
    put_u32(&mut image, sb + 16, 20);
    put_u32(&mut image, sb + 20, 0);
    put_u32(&mut image, sb + 24, 2);
    put_u32(&mut image, sb + 32, 32768);
    put_u32(&mut image, sb + 40, TEST_INODES);
    put_u16(&mut image, sb + 56, 0xEF53);
    put_u16(&mut image, sb + 58, 1);
    put_u32(&mut image, sb + 76, 1);
    put_u16(&mut image, sb + 88, TEST_INODE_SIZE as u16);

    let descriptor = TEST_FS_BLOCK;
    put_u32(&mut image, descriptor, 4);
    put_u32(&mut image, descriptor + 4, 5);
    put_u32(&mut image, descriptor + 8, TEST_INODE_TABLE_BLOCK as u32);
    put_u16(&mut image, descriptor + 12, 100);
    put_u16(&mut image, descriptor + 14, 20);

    // Mark the metadata and root-directory blocks (0..=6) allocated in the
    // block bitmap so writes allocate from block 7 onward.
    image[4 * TEST_FS_BLOCK] = 0b0111_1111;

    encode_inode(&mut image, TEST_ROOT_INO, &root_inode());
    encode_inode(&mut image, TEST_CHILD_INO, &child_inode());

    let dir = TEST_ROOT_DIR_BLOCK * TEST_FS_BLOCK;
    let block = &mut image[dir..dir + TEST_FS_BLOCK];
    write_dirent(block, 0, TEST_ROOT_INO, 12, b".", 2);
    write_dirent(block, 12, TEST_ROOT_INO, 12, b"..", 2);
    write_dirent(
        block,
        24,
        TEST_CHILD_INO,
        (TEST_FS_BLOCK - 24) as u16,
        b"hello.txt",
        1,
    );
    image
}

fn writable_image() -> (Arc<VecBlockDevice>, Vec<u8>) {
    let image = synthetic_image();
    let device = Arc::new(VecBlockDevice::from_bytes(TEST_DEVICE_BLOCK, image.clone()));
    (device, image)
}

#[test]
fn metadata_overrides_survive_new_lookups_on_the_same_mount() {
    let (device, _) = writable_image();
    let fs = Ext4Fs::new(device).unwrap();
    let root = fs.root();
    assert_eq!(root.mode(), Mode::new(0o040755));
    assert_eq!(root.uid(), 0);
    assert_eq!(root.gid(), 0);
    assert_eq!(root.atime(), Timespec::new(i64::from(TEST_ROOT_ATIME), 0));
    assert_eq!(root.mtime(), Timespec::new(i64::from(TEST_ROOT_MTIME), 0));
    assert_eq!(root.ctime(), Timespec::new(i64::from(TEST_ROOT_CTIME), 0));

    let first = root.lookup("hello.txt").unwrap();
    assert_eq!(first.ino(), Ino::new(u64::from(TEST_CHILD_INO)));
    assert_eq!(first.mode(), Mode::new(0o100644));
    assert_eq!(first.uid(), 1000);
    assert_eq!(first.gid(), 1000);
    assert_eq!(first.file_type(), FileType::File);
    assert_eq!(first.atime(), Timespec::new(i64::from(TEST_CHILD_ATIME), 0));
    assert_eq!(first.mtime(), Timespec::new(i64::from(TEST_CHILD_MTIME), 0));
    assert_eq!(first.ctime(), Timespec::new(i64::from(TEST_CHILD_CTIME), 0));

    first.set_mode(Mode::new(0o600)).unwrap();
    assert_eq!(first.mode(), Mode::new(0o100600));
    assert_eq!(first.uid(), 1000);
    assert_eq!(first.file_type(), FileType::File);

    first.set_owner(42, 43).unwrap();
    assert_eq!(first.uid(), 42);
    assert_eq!(first.gid(), 43);

    let atime = Timespec::new(111, 0);
    let mtime = Timespec::new(222, 0);
    first.set_times(Some(atime), Some(mtime)).unwrap();
    assert_eq!(first.atime(), atime);
    assert_eq!(first.mtime(), mtime);

    let second = root.lookup("hello.txt").unwrap();
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(second.mode(), Mode::new(0o100600));
    assert_eq!(second.uid(), 42);
    assert_eq!(second.gid(), 43);
    assert_eq!(second.atime(), atime);
    assert_eq!(second.mtime(), mtime);
    assert_ne!(
        second.ctime(),
        Timespec::new(i64::from(TEST_CHILD_CTIME), 0)
    );

    second.set_mode(Mode::new(0o040_640)).unwrap();
    assert_eq!(second.mode(), Mode::new(0o100640));
    assert_eq!(second.file_type(), FileType::File);

    second.set_times(None, Some(Timespec::new(333, 0))).unwrap();
    let third = root.lookup("hello.txt").unwrap();
    assert_eq!(third.atime(), atime);
    assert_eq!(third.mtime(), Timespec::new(333, 0));
    assert_eq!(third.mode(), Mode::new(0o100640));

    third.set_times(None, None).unwrap();
    assert_eq!(third.atime(), atime);
    assert_eq!(third.mtime(), Timespec::new(333, 0));

    root.set_mode(Mode::new(0o700)).unwrap();
    root.set_owner(1, 2).unwrap();
    let root_again = root.lookup(".").unwrap();
    assert_eq!(root_again.ino(), Ino::new(u64::from(TEST_ROOT_INO)));
    assert_eq!(root_again.mode(), Mode::new(0o040700));
    assert_eq!(root_again.uid(), 1);
    assert_eq!(root_again.gid(), 2);
}

#[test]
fn metadata_overrides_are_isolated_between_mounts() {
    let (device_a, image) = writable_image();
    let device_b = Arc::new(VecBlockDevice::from_bytes(TEST_DEVICE_BLOCK, image));
    let fs_a = Ext4Fs::new(device_a).unwrap();
    let fs_b = Ext4Fs::new(device_b).unwrap();

    let child_a = fs_a.root().lookup("hello.txt").unwrap();
    child_a.set_mode(Mode::new(0o600)).unwrap();
    child_a.set_owner(7, 8).unwrap();
    child_a
        .set_times(Some(Timespec::new(10, 0)), Some(Timespec::new(20, 0)))
        .unwrap();

    let child_b = fs_b.root().lookup("hello.txt").unwrap();
    assert_eq!(child_a.mode(), Mode::new(0o100600));
    assert_eq!(child_a.uid(), 7);
    assert_eq!(child_a.gid(), 8);
    assert_eq!(child_b.mode(), Mode::new(0o100644));
    assert_eq!(child_b.uid(), 1000);
    assert_eq!(child_b.gid(), 1000);
    assert_eq!(
        child_b.atime(),
        Timespec::new(i64::from(TEST_CHILD_ATIME), 0)
    );
    assert_eq!(
        child_b.mtime(),
        Timespec::new(i64::from(TEST_CHILD_MTIME), 0)
    );
}

#[test]
fn metadata_setters_persist_to_the_block_device() {
    let (device, image) = writable_image();
    let before = device.snapshot(0, image.len());
    let fs = Ext4Fs::new(device.clone()).unwrap();
    let root = fs.root();
    let child = root.lookup("hello.txt").unwrap();

    child.set_mode(Mode::new(0o600)).unwrap();
    child.set_owner(7, 8).unwrap();
    child
        .set_times(Some(Timespec::new(1, 0)), Some(Timespec::new(2, 0)))
        .unwrap();
    root.set_mode(Mode::new(0o700)).unwrap();
    root.set_owner(1, 2).unwrap();

    let after = device.snapshot(0, image.len());
    assert_ne!(after, before);

    // A fresh mount of the same image observes the persisted metadata.
    let remounted = Ext4Fs::new(device).unwrap();
    let root = remounted.root();
    assert_eq!(root.mode(), Mode::new(0o040700));
    assert_eq!(root.uid(), 1);
    assert_eq!(root.gid(), 2);
    let child = root.lookup("hello.txt").unwrap();
    assert_eq!(child.mode(), Mode::new(0o100600));
    assert_eq!(child.uid(), 7);
    assert_eq!(child.gid(), 8);
    assert_eq!(child.atime(), Timespec::new(1, 0));
    assert_eq!(child.mtime(), Timespec::new(2, 0));
}

#[test]
fn metadata_setters_fail_with_erofs_on_read_only_devices() {
    let (device, _) = writable_image();
    let read_only = Arc::new(ReadOnlyDevice(device));
    let fs = Ext4Fs::new(read_only).unwrap();
    assert!(!fs.is_writable());
    assert_eq!(
        fs.mount("", MountFlags::empty()).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );

    let root = fs.mount("", MountFlags::RDONLY).unwrap();
    let child = root.lookup("hello.txt").unwrap();
    assert_eq!(child.mode(), Mode::new(0o100644));
    assert_eq!(
        child.set_mode(Mode::new(0o600)),
        Err(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(child.set_owner(7, 8), Err(KernelError::Abi(Errno::EROFS)));
    assert_eq!(
        child.set_times(Some(Timespec::new(1, 0)), Some(Timespec::new(2, 0))),
        Err(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(child.mode(), Mode::new(0o100644));
    assert_eq!(child.uid(), 1000);
    assert_eq!(child.gid(), 1000);
    assert_eq!(child.atime(), Timespec::new(i64::from(TEST_CHILD_ATIME), 0));
}

struct CountingDevice {
    inner: VecBlockDevice,
    reads: AtomicU32,
    writes: AtomicU32,
}

impl CountingDevice {
    fn new(block_size: u32, bytes: Vec<u8>) -> Self {
        Self {
            inner: VecBlockDevice::from_bytes(block_size, bytes),
            reads: AtomicU32::new(0),
            writes: AtomicU32::new(0),
        }
    }

    fn reads(&self) -> u32 {
        self.reads.load(Ordering::Relaxed)
    }

    fn reset_reads(&self) {
        self.reads.store(0, Ordering::Relaxed);
    }
}

impl BlockDevice for CountingDevice {
    fn block_size(&self) -> u32 {
        self.inner.block_size()
    }

    fn read_blocks(&self, first: u64, buf: &mut [u8]) -> KernelResult<()> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.inner.read_blocks(first, buf)
    }

    fn is_writable(&self) -> bool {
        true
    }

    fn write_blocks(&self, first: u64, buf: &[u8]) -> KernelResult<()> {
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.inner.write_blocks(first, buf)
    }
}

#[test]
fn device_cache_serves_repeated_reads_and_buffers_writes_until_barrier() {
    let inner = Arc::new(CountingDevice::new(512, vec![0xA5u8; 64 * 512]));
    let mut device = Ext4Device::with_cache(inner.clone(), 16, 1);

    let mut first = [0u8; 4096];
    ext4_ro::BlockDevice::read_blocks(&mut device, 16, &mut first).unwrap();
    assert_eq!(first, [0xA5u8; 4096]);
    assert_eq!(inner.reads(), 1);

    let mut second = [0u8; 4096];
    ext4_ro::BlockDevice::read_blocks(&mut device, 16, &mut second).unwrap();
    assert_eq!(second, [0xA5u8; 4096]);
    assert_eq!(inner.reads(), 1);

    // A small write stays in the cache until the barrier; reads see it
    // through the cache without touching the device again.
    let payload = [0x3Cu8; 512];
    ext4_ro::WritableBlockDevice::write_blocks(&mut device, 20, &payload).unwrap();
    assert_eq!(inner.writes.load(Ordering::Relaxed), 0);
    let mut refreshed = [0u8; 4096];
    ext4_ro::BlockDevice::read_blocks(&mut device, 16, &mut refreshed).unwrap();
    assert_eq!(inner.reads(), 1);
    assert_eq!(&refreshed[4 * 512..5 * 512], &payload[..]);
    assert_eq!(&refreshed[..4 * 512], &[0xA5u8; 4 * 512][..]);

    // Adjacent dirty cache blocks (payload, then blocks 0 and 1) flush in a
    // single contiguous device write.
    ext4_ro::WritableBlockDevice::write_blocks(&mut device, 0, &[0x11u8; 512]).unwrap();
    ext4_ro::WritableBlockDevice::write_blocks(&mut device, 8, &[0x22u8; 4096]).unwrap();
    ext4_ro::WritableBlockDevice::barrier(&mut device).unwrap();
    assert_eq!(inner.writes.load(Ordering::Relaxed), 1);
    assert_eq!(inner.inner.snapshot(20 * 512, 512), payload);
    assert_eq!(inner.inner.snapshot(0, 512), [0x11u8; 512]);
    assert_eq!(inner.inner.snapshot(8 * 512, 4096), [0x22u8; 4096]);
    // The clean cache still serves the flushed blocks locally.
    ext4_ro::BlockDevice::read_blocks(&mut device, 16, &mut refreshed).unwrap();
    assert_eq!(inner.reads(), 2);
    assert_eq!(&refreshed[4 * 512..5 * 512], &payload[..]);
}

#[test]
fn file_reads_use_the_block_and_inode_caches() {
    let (inner, _) = writable_image();
    let counting = Arc::new(CountingDevice::new(512, inner.snapshot(0, TEST_IMAGE_SIZE)));
    let device: Arc<dyn BlockDevice> = counting.clone();
    let fs = Ext4Fs::new(device).unwrap();
    let child = fs.root().lookup("hello.txt").unwrap();

    let payload = b"cached ext4 contents";
    assert_eq!(child.write(0, payload).unwrap(), payload.len());
    assert_eq!(child.size(), payload.len() as u64);

    counting.reset_reads();
    let mut first = [0u8; 32];
    let count = child.read(0, &mut first).unwrap();
    assert_eq!(&first[..count], payload);
    assert_eq!(counting.reads(), 0);

    counting.reset_reads();
    let mut again = [0u8; 32];
    let count = child.read(0, &mut again).unwrap();
    assert_eq!(&again[..count], payload);
    assert_eq!(counting.reads(), 0);

    let replacement = b"0123456789abcdefghij";
    assert_eq!(replacement.len(), payload.len());
    assert_eq!(child.write(0, replacement).unwrap(), replacement.len());
    counting.reset_reads();
    let mut updated = [0u8; 32];
    let count = child.read(0, &mut updated).unwrap();
    assert_eq!(count, replacement.len());
    assert_eq!(&updated[..count], replacement);
    assert_eq!(counting.reads(), 0);
}

#[test]
fn cached_inode_updates_visible_across_handles_and_metadata() {
    let (inner, _) = writable_image();
    let counting = Arc::new(CountingDevice::new(512, inner.snapshot(0, TEST_IMAGE_SIZE)));
    let device: Arc<dyn BlockDevice> = counting.clone();
    let fs = Ext4Fs::new(device).unwrap();
    let root = fs.root();
    let first = root.lookup("hello.txt").unwrap();
    let second = root.lookup("hello.txt").unwrap();

    let initial_time = first.mtime();
    let initial_ctime = first.ctime();
    let payload = b"abcdef";
    assert_eq!(first.write(0, payload).unwrap(), payload.len());

    assert_eq!(first.size(), payload.len() as u64);
    assert_eq!(second.size(), payload.len() as u64);
    assert_ne!(first.mtime(), initial_time);
    assert_eq!(first.mtime(), second.mtime());
    assert_ne!(first.ctime(), initial_ctime);
    assert_eq!(first.ctime(), second.ctime());

    let mut buffer = [0u8; 16];
    assert_eq!(second.read(0, &mut buffer).unwrap(), payload.len());
    assert_eq!(&buffer[..payload.len()], payload);

    first.truncate(3).unwrap();
    assert_eq!(first.size(), 3);
    assert_eq!(second.size(), 3);
    let mut tail = [0u8; 16];
    assert_eq!(second.read(0, &mut tail).unwrap(), 3);
    assert_eq!(&tail[..3], b"abc");

    // A fresh lookup sees the same size and reads the truncated contents.
    let third = root.lookup("hello.txt").unwrap();
    assert_eq!(third.size(), 3);
    let mut fresh = [0u8; 16];
    assert_eq!(third.read(0, &mut fresh).unwrap(), 3);
    assert_eq!(&fresh[..3], b"abc");
}

#[test]
fn ext4_wall_clock_adds_uptime_to_boot_epoch() {
    assert_eq!(
        super::inode::wall_clock_seconds(1_700_000_000, 0),
        1_700_000_000
    );
    assert_eq!(
        super::inode::wall_clock_seconds(1_700_000_000, 5_999_999_999),
        1_700_000_005
    );
    assert_eq!(
        super::inode::wall_clock_seconds(1_700_000_000, u64::MAX),
        u32::MAX
    );
    assert_eq!(super::inode::wall_clock_seconds(-10, 0), 0);
}

#[test]
fn large_device_reads_bypass_the_metadata_block_cache() {
    let inner = Arc::new(CountingDevice::new(512, vec![0x5Au8; 256 * 1024]));
    let mut device = Ext4Device::with_cache(inner.clone(), 8, 1);
    let mut large = vec![0u8; 128 * 1024];
    ext4_ro::BlockDevice::read_blocks(&mut device, 0, &mut large).unwrap();
    assert_eq!(inner.reads(), 1);
    assert!(large.iter().all(|byte| *byte == 0x5A));
    // A second large read goes straight to the device instead of a tiny
    // metadata cache that would evict useful blocks.
    ext4_ro::BlockDevice::read_blocks(&mut device, 0, &mut large).unwrap();
    assert_eq!(inner.reads(), 2);

    let mut small = [0u8; 4096];
    ext4_ro::BlockDevice::read_blocks(&mut device, 0, &mut small).unwrap();
    assert_eq!(inner.reads(), 3);
    ext4_ro::BlockDevice::read_blocks(&mut device, 0, &mut small).unwrap();
    assert_eq!(inner.reads(), 3);
}

#[test]
fn cached_directory_listing_is_reused_and_invalidated_on_mutations() {
    let (device, _) = writable_image();
    let fs = Ext4Fs::new(device).unwrap();
    let root = fs.root();

    let first = root.readdir_cached().unwrap();
    let second = root.readdir_cached().unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert!(first.iter().any(|entry| entry.name == "hello.txt"));
    // A pending entry from the cached listing resolves lazily through lookup.
    let child = root.lookup("hello.txt").unwrap();
    assert_eq!(child.file_type(), FileType::File);

    let created = root.create("new.txt", Mode::new(0o644)).unwrap();
    assert_eq!(created.file_type(), FileType::File);
    let after_create = root.readdir_cached().unwrap();
    assert!(!Arc::ptr_eq(&first, &after_create));
    assert!(after_create.iter().any(|entry| entry.name == "new.txt"));
    assert!(after_create.iter().any(|entry| entry.name == "hello.txt"));
    // The earlier snapshot is immutable.
    assert!(!first.iter().any(|entry| entry.name == "new.txt"));

    root.rename("new.txt", &root, "moved.txt").unwrap();
    let after_rename = root.readdir_cached().unwrap();
    assert!(!after_rename.iter().any(|entry| entry.name == "new.txt"));
    assert!(after_rename.iter().any(|entry| entry.name == "moved.txt"));
    assert!(after_rename.iter().any(|entry| entry.name == "hello.txt"));
}

#[test]
fn adapter_mutations_pass_e2fsck_on_a_real_image() {
    use std::process::Command;
    if Command::new("mkfs.ext4").arg("-V").output().is_err()
        || Command::new("e2fsck").arg("-V").output().is_err()
    {
        return;
    }
    let dir = std::env::temp_dir().join(format!("kfs-fsck-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("image.ext4");
    let output = Command::new("mkfs.ext4")
        .args(["-q", "-F", "-b", "4096", "-I", "256"])
        .arg(&path)
        .arg("16M")
        .output()
        .unwrap();
    assert!(output.status.success());
    let bytes = std::fs::read(&path).unwrap();
    let len = bytes.len();
    let inner = Arc::new(VecBlockDevice::from_bytes(512, bytes));
    let device: Arc<dyn BlockDevice> = inner.clone();
    let fs = Ext4Fs::new(device).unwrap();
    let root = fs.root();

    let big = root.create("big", Mode::new(0o644)).unwrap();
    let payload = alloc::vec![0x5Au8; 96 * 1024];
    assert_eq!(big.write(0, &payload).unwrap(), payload.len());
    big.write(4096, b"patched").unwrap();
    let sub = root.mkdir("dir", Mode::new(0o755)).unwrap();
    let child = sub.create("child", Mode::new(0o600)).unwrap();
    child.write(0, b"hello").unwrap();
    let link = sub.symlink("link", "child").unwrap();
    assert_eq!(link.read(0, &mut [0u8; 16]).unwrap(), 5);
    sub.hard_link("hard", &big).unwrap();
    root.rename("big", &sub, "renamed").unwrap();
    let listed = sub.readdir_cached().unwrap();
    assert!(listed.iter().any(|entry| entry.name == "child"));
    sub.unlink("hard").unwrap();
    sub.unlink("renamed").unwrap();
    sub.unlink("link").unwrap();
    let after_links = sub.readdir_cached().unwrap();
    assert!(!after_links.iter().any(|entry| entry.name == "link"));
    assert!(after_links.iter().any(|entry| entry.name == "child"));
    sub.unlink("child").unwrap();
    assert!(
        !sub.readdir_cached()
            .unwrap()
            .iter()
            .any(|entry| entry.name == "child")
    );
    root.rmdir("dir").unwrap();
    drop(child);
    drop(link);
    drop(big);
    drop(sub);
    drop(root);
    drop(fs);

    let image = inner.snapshot(0, len);
    std::fs::write(&path, &image).unwrap();
    let check = Command::new("e2fsck")
        .args(["-fn"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "e2fsck failed: {}{}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ext4_xattrs_persist_through_the_adapter() {
    let (device, _) = writable_image();
    let fs = Ext4Fs::new(device.clone()).unwrap();
    let root = fs.root();
    let child = root.lookup("hello.txt").unwrap();
    child.set_xattr("user.note", b"hello", 0).unwrap();
    child
        .set_xattr("security.capability", &[0x01, 0x02, 0x03, 0x04], 0)
        .unwrap();
    assert_eq!(&*child.get_xattr("user.note").unwrap(), b"hello");
    assert_eq!(
        &*child.get_xattr("security.capability").unwrap(),
        &[0x01, 0x02, 0x03, 0x04]
    );
    let mut names = child.list_xattrs().unwrap();
    names.sort();
    assert_eq!(
        names,
        vec![
            String::from("security.capability"),
            String::from("user.note"),
        ]
    );
    assert_eq!(
        child.get_xattr("user.missing").err(),
        Some(KernelError::Abi(kernel_abi::Errno::ENODATA))
    );
    child.remove_xattr("user.note").unwrap();
    assert_eq!(
        child.get_xattr("user.note").err(),
        Some(KernelError::Abi(kernel_abi::Errno::ENODATA))
    );

    // A fresh mount of the same device observes the persisted xattrs.
    drop(child);
    drop(root);
    drop(fs);
    let remounted = Ext4Fs::new(device).unwrap();
    let child = remounted.root().lookup("hello.txt").unwrap();
    assert_eq!(
        &*child.get_xattr("security.capability").unwrap(),
        &[0x01, 0x02, 0x03, 0x04]
    );
    assert_eq!(
        child.get_xattr("user.note").err(),
        Some(KernelError::Abi(kernel_abi::Errno::ENODATA))
    );
}

#[test]
fn ext4_mknod_creates_device_nodes_with_rdev() {
    let (device, _) = writable_image();
    let fs = Ext4Fs::new(device).unwrap();
    let root = fs.root();
    let device_t = (259u32 << 8) | 7;
    let block = root
        .mknod("blk", Mode::new(0o060660), u64::from(device_t))
        .unwrap();
    assert_eq!(block.file_type(), FileType::BlockDevice);
    assert_eq!(block.rdev(), u64::from(device_t));
    assert_eq!(block.mode(), Mode::new(0o060660));
    let ch = root
        .mknod("chr", Mode::new(0o020640), u64::from((13u32 << 8) | 1))
        .unwrap();
    assert_eq!(ch.file_type(), FileType::CharDevice);
    assert_eq!(ch.rdev(), u64::from((13u32 << 8) | 1));
    let fifo = root.mknod("fifo", Mode::new(0o010644), 0).unwrap();
    assert_eq!(fifo.file_type(), FileType::Fifo);
    // Device nodes are reachable through fresh lookups and removable.
    let looked = root.lookup("blk").unwrap();
    assert_eq!(looked.rdev(), u64::from(device_t));
    root.unlink("blk").unwrap();
    assert!(matches!(root.lookup("blk"), Err(KernelError::NotFound)));
}

#[test]
fn ext4_link_counts_statfs_sync_and_shared_writable() {
    let (device, _) = writable_image();
    let fs = Ext4Fs::new(device).unwrap();
    let root = fs.root();
    let child = root.lookup("hello.txt").unwrap();
    assert_eq!(child.nlink(), 1);
    assert!(child.shared_writable());
    assert_eq!(child.sync(), Ok(()));
    root.hard_link("hello2.txt", &child).unwrap();
    assert_eq!(child.nlink(), 2);
    let alias = root.lookup("hello2.txt").unwrap();
    assert_eq!(alias.nlink(), 2);
    assert_eq!(alias.ino(), child.ino());
    root.unlink("hello2.txt").unwrap();
    assert_eq!(child.nlink(), 1);

    let live = root.statfs().unwrap();
    let mount_live = FileSystem::statfs(&fs).unwrap();
    assert_eq!(live.block_size, mount_live.block_size);
    assert_eq!(live.blocks, mount_live.blocks);
    assert_eq!(live.blocks_free, mount_live.blocks_free);
    assert_eq!(live.files, mount_live.files);
    assert!(live.block_size == 4096);
    // Writing a new block lowers the live free-block count.
    let before = root.statfs().unwrap();
    let file = root.create("big-new", Mode::new(0o644)).unwrap();
    let payload = vec![0u8; 8192];
    file.write(0, &payload).unwrap();
    let after = root.statfs().unwrap();
    assert!(after.blocks_free < before.blocks_free);
    assert_eq!(file.blocks(), 16);
    assert_eq!(file.size(), 8192);
}

#[test]
fn adapter_persists_metadata_xattrs_and_device_nodes_on_a_real_image() {
    use std::process::Command;
    if Command::new("mkfs.ext4").arg("-V").output().is_err()
        || Command::new("e2fsck").arg("-V").output().is_err()
    {
        return;
    }
    let dir = std::env::temp_dir().join(format!("kfs-persist-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("image.ext4");
    let output = Command::new("mkfs.ext4")
        .args(["-q", "-F", "-b", "4096", "-I", "256"])
        .arg(&path)
        .arg("16M")
        .output()
        .unwrap();
    assert!(output.status.success());
    let bytes = std::fs::read(&path).unwrap();
    let len = bytes.len();
    let inner = Arc::new(VecBlockDevice::from_bytes(512, bytes));
    let device: Arc<dyn BlockDevice> = inner.clone();
    let fs = Ext4Fs::new(device).unwrap();
    let root = fs.root();
    let file = root.create("persist", Mode::new(0o644)).unwrap();
    file.write(0, b"persisted payload").unwrap();
    root.hard_link("hard", &file).unwrap();
    assert_eq!(file.nlink(), 2);
    file.set_owner(1000, 1000).unwrap();
    file.set_mode(Mode::new(0o600)).unwrap();
    let atime = Timespec::new(1_700_000_000, 0);
    let mtime = Timespec::new(1_700_000_010, 0);
    file.set_times(Some(atime), Some(mtime)).unwrap();
    file.set_xattr("user.note", b"remember", 0).unwrap();
    file.set_xattr(
        "security.capability",
        &[
            0x01, 0x00, 0x00, 0x02, 0x00, 0x20, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0, 0, 0, 0,
        ],
        0,
    )
    .unwrap();
    let block = root
        .mknod(
            "blocknode",
            Mode::new(0o060660),
            u64::from((259u32 << 8) | 7),
        )
        .unwrap();
    assert_eq!(block.rdev(), u64::from((259u32 << 8) | 7));
    drop(file);
    drop(block);
    drop(root);
    drop(fs);

    let image = inner.snapshot(0, len);
    let remounted = Ext4Fs::new(Arc::new(VecBlockDevice::from_bytes(512, image.clone()))).unwrap();
    let root = remounted.root();
    let file = root.lookup("persist").unwrap();
    assert_eq!(file.uid(), 1000);
    assert_eq!(file.gid(), 1000);
    assert_eq!(file.mode(), Mode::new(0o100600));
    assert_eq!(file.atime(), atime);
    assert_eq!(file.mtime(), mtime);
    assert_eq!(file.nlink(), 2);
    assert_eq!(file.size(), 17);
    assert_eq!(&*file.get_xattr("user.note").unwrap(), b"remember");
    assert_eq!(file.get_xattr("security.capability").unwrap().len(), 20);
    let block = root.lookup("blocknode").unwrap();
    assert_eq!(block.file_type(), FileType::BlockDevice);
    assert_eq!(block.rdev(), u64::from((259u32 << 8) | 7));
    root.unlink("hard").unwrap();
    assert_eq!(file.nlink(), 1);
    drop(file);
    drop(block);
    drop(root);
    drop(remounted);

    std::fs::write(&path, &image).unwrap();
    let check = Command::new("e2fsck")
        .args(["-fn"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "e2fsck failed: {}{}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
