use super::*;
use crate::block::test_support::VecBlockDevice;
use core::sync::atomic::AtomicU32;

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
    assert_eq!(inner.snapshot(1024, 1024), payload);
    ext4_ro::WritableBlockDevice::barrier(&mut device).unwrap();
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
