//! Read-only ext4 filesystem adapter for the VFS.
//!
//! The on-disk parser lives in the `ext4-ro` library under `libs/ext4-ro`.
//! This module only adapts a [`BlockDevice`] to the library trait and exposes
//! the mounted tree as [`Inode`] objects.
//!
//! The mount is inherently read-only: every mutating operation returns
//! `EROFS`. [`Ext4Fs`] guards the parser and its block device with one
//! `SpinLock`; inode methods never take the global VFS lock, so ext4 I/O is
//! not performed while the mount table is locked.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::block::BlockDevice;
use crate::mount::MountFlags;
use crate::vfs::{CacheId, DirEntry, FileSystem, FileType, Inode, InodeRef, StatFs, next_fs_id};
use ext4_ro::{
    EXT4_ROOT_INO, Error as Ext4Error, Ext4 as Ext4Reader, FileType as Ext4FileType, MAX_NAME_LEN,
    MAX_PATH_LEN,
};

/// Adapter that lets [`ext4_ro::Ext4`] read through a kernel block device.
pub struct Ext4Device {
    inner: Arc<dyn BlockDevice>,
}

impl Ext4Device {
    pub fn new(inner: Arc<dyn BlockDevice>) -> Self {
        Self { inner }
    }
}

impl ext4_ro::BlockDevice for Ext4Device {
    fn block_size(&self) -> u32 {
        self.inner.block_size()
    }

    fn read_blocks(&mut self, first: u64, buf: &mut [u8]) -> Result<(), Ext4Error> {
        self.inner
            .read_blocks(first, buf)
            .map_err(|_| Ext4Error::Io)
    }
}

/// A mounted read-only ext4 filesystem.
pub struct Ext4Fs {
    fs_id: u64,
    root: InodeRef,
    block_size: u32,
    blocks: u64,
    inodes: u64,
    free_inodes: u64,
}

impl Ext4Fs {
    /// Mount the ext4 filesystem stored on `device`.
    ///
    /// The superblock and group descriptors are validated by `ext4-ro` before
    /// the root inode is materialized. Images that need journal recovery or
    /// use unsupported features fail with a typed [`KernelError`].
    pub fn new(device: Arc<dyn BlockDevice>) -> KernelResult<Self> {
        let fs_id = next_fs_id();
        let mut filesystem = Ext4Reader::mount(Ext4Device::new(device)).map_err(map_error)?;
        let root_inode = filesystem.inode(EXT4_ROOT_INO).map_err(map_error)?;
        if !root_inode.is_dir() {
            return Err(KernelError::Corrupted);
        }
        let block_size = filesystem.block_size();
        let blocks = filesystem.superblock().blocks_count();
        let inodes = u64::from(filesystem.superblock().inodes_count);
        let free_inodes = u64::from(filesystem.superblock().free_inodes_count);
        let state = Arc::new(SpinLock::new(filesystem));
        let root = Arc::new(Ext4Inode::from_inode(
            Arc::clone(&state),
            fs_id,
            String::from("/"),
            &root_inode,
        )) as InodeRef;
        Ok(Self {
            fs_id,
            root,
            block_size,
            blocks,
            inodes,
            free_inodes,
        })
    }

    /// Mounted root inode (`ino` 2).
    pub fn root(&self) -> InodeRef {
        Arc::clone(&self.root)
    }

    /// Filesystem instance identifier used in inode cache keys.
    pub fn fs_id(&self) -> u64 {
        self.fs_id
    }
}

impl FileSystem for Ext4Fs {
    fn name(&self) -> &'static str {
        "ext4"
    }

    /// Return the already-mounted root. The driver only accepts a read-only
    /// mount; the caller still stores [`MountFlags::RDONLY`] in the mount
    /// point so `Vfs::open` rejects write access before reaching the inode.
    fn mount(&self, _source: &str, flags: MountFlags) -> KernelResult<InodeRef> {
        if !flags.contains(MountFlags::RDONLY) {
            return Err(KernelError::Abi(Errno::EROFS));
        }
        Ok(Arc::clone(&self.root))
    }

    fn statfs(&self) -> KernelResult<StatFs> {
        Ok(StatFs {
            block_size: self.block_size,
            blocks: self.blocks,
            // A read-only mount cannot allocate or free blocks.
            blocks_free: 0,
            blocks_available: 0,
            files: self.inodes,
            files_free: self.free_inodes,
            name_len: MAX_NAME_LEN as u32,
        })
    }
}

/// One VFS inode backed by an ext4 inode number and absolute path.
struct Ext4Inode {
    state: Arc<SpinLock<Ext4Reader<Ext4Device>>>,
    fs_id: u64,
    path: String,
    ino: u32,
    mode: u32,
    size: u64,
    file_type: FileType,
}

impl Ext4Inode {
    fn from_inode(
        state: Arc<SpinLock<Ext4Reader<Ext4Device>>>,
        fs_id: u64,
        path: String,
        inode: &ext4_ro::Inode,
    ) -> Self {
        let file_type = inode
            .file_type()
            .map(map_file_type)
            .unwrap_or(FileType::Unknown);
        Self {
            state,
            fs_id,
            path,
            ino: inode.ino,
            mode: u32::from(inode.mode),
            size: inode.size,
            file_type,
        }
    }
}

impl Inode for Ext4Inode {
    fn ino(&self) -> Ino {
        Ino::new(u64::from(self.ino))
    }

    fn mode(&self) -> Mode {
        Mode::new(self.mode)
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn file_type(&self) -> FileType {
        self.file_type
    }

    fn cache_id(&self) -> Option<CacheId> {
        Some((self.fs_id, u64::from(self.ino)))
    }

    fn cache_sharable(&self) -> bool {
        true
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        let child = self
            .state
            .lock()
            .lookup(self.ino, name)
            .map_err(map_error)?;
        let path = child_path(&self.path, name);
        Ok(Arc::new(Ext4Inode::from_inode(
            Arc::clone(&self.state),
            self.fs_id,
            path,
            &child,
        )))
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        let entries = self.state.lock().readdir(&self.path).map_err(map_error)?;
        let mut output = Vec::new();
        output
            .try_reserve(entries.len())
            .map_err(|_| KernelError::NoMemory)?;
        for entry in entries {
            let name = entry.name_str().map_err(|_| KernelError::Corrupted)?;
            output.push(DirEntry::new(
                String::from(name),
                Ino::new(u64::from(entry.inode)),
                map_file_type(entry.file_type),
            ));
        }
        Ok(output)
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        let mut filesystem = self.state.lock();
        let inode = filesystem.inode(self.ino).map_err(map_error)?;
        filesystem.read_at(&inode, offset, buf).map_err(map_error)
    }

    fn write(&self, _offset: u64, _data: &[u8]) -> KernelResult<usize> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn create(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn mkdir(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn unlink(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn rmdir(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn truncate(&self, _size: u64) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }
}

fn child_path(parent: &str, name: &str) -> String {
    let length = parent.len().saturating_add(name.len()).saturating_add(2);
    let mut path = String::with_capacity(length.min(MAX_PATH_LEN));
    if parent == "/" {
        path.push('/');
    } else {
        path.push_str(parent);
        path.push('/');
    }
    path.push_str(name);
    path
}

const fn map_file_type(file_type: Ext4FileType) -> FileType {
    match file_type {
        Ext4FileType::Regular => FileType::File,
        Ext4FileType::Directory => FileType::Dir,
        Ext4FileType::Symlink => FileType::Symlink,
        Ext4FileType::Character => FileType::CharDevice,
        Ext4FileType::Block => FileType::BlockDevice,
        Ext4FileType::Fifo => FileType::Fifo,
        Ext4FileType::Socket => FileType::Socket,
        Ext4FileType::Unknown => FileType::Unknown,
    }
}

fn map_error(error: Ext4Error) -> KernelError {
    match error {
        Ext4Error::Io => KernelError::Io,
        Ext4Error::InvalidArgument => KernelError::InvalidArgument,
        Ext4Error::BadMagic
        | Ext4Error::InvalidSuperblock
        | Ext4Error::Corrupted
        | Ext4Error::OutOfBounds
        | Ext4Error::NotClean
        | Ext4Error::NeedsRecovery
        | Ext4Error::DeletedInode
        | Ext4Error::InvalidInode => KernelError::Corrupted,
        Ext4Error::UnsupportedFeature | Ext4Error::UnsupportedBlockSize => {
            KernelError::NotSupported
        }
        Ext4Error::NotFound => KernelError::NotFound,
        Ext4Error::NotADirectory => KernelError::Abi(Errno::ENOTDIR),
        Ext4Error::NotAFile => KernelError::Abi(Errno::EISDIR),
        Ext4Error::NotASymlink | Ext4Error::InvalidPath | Ext4Error::InvalidName => {
            KernelError::InvalidArgument
        }
        Ext4Error::NameTooLong => KernelError::Abi(Errno::ENAMETOOLONG),
        Ext4Error::TooManySymlinks => KernelError::Abi(Errno::ELOOP),
        Ext4Error::NoMemory => KernelError::NoMemory,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicU32, Ordering};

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
    }

    #[test]
    fn non_ext4_device_fails_mount_with_typed_error() {
        let device: Arc<dyn BlockDevice> = Arc::new(ZeroDevice::default());
        assert_eq!(Ext4Fs::new(device).err().unwrap(), KernelError::Corrupted);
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
}
