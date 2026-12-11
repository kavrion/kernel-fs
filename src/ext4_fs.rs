//! ext4 filesystem adapter for the VFS.
//!
//! The on-disk parser lives in the `ext4-ro` library under `libs/ext4-ro`.
//! This module adapts a [`BlockDevice`] to the library traits and exposes the
//! mounted tree as [`Inode`] objects. A mount is read-write only when the
//! block device reports [`BlockDevice::is_writable`]; otherwise every mutating
//! operation fails with `EROFS`.
//!
//! [`Ext4Fs`] guards the parser and its block device with one `SpinLock`;
//! inode methods never take the global VFS lock, so ext4 I/O is not performed
//! while the mount table is locked.
//!
//! The library write API is path-based and owns file data via whole-file
//! primitives. Offset writes therefore read the current contents, splice the
//! new bytes and rewrite the file through `set_len(0)` plus
//! `write_file_data`. This keeps the adapter small at the cost of O(size)
//! rewrites; a block-mapped write primitive is the documented next step.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::block::BlockDevice;
use crate::mount::MountFlags;
use crate::vfs::{
    CacheId, DirEntry, FileSystem, FileType, Inode, InodeRef, StatFs, next_fs_id, notify_modified,
};
use ext4_ro::{
    CreateOptions, EXT4_ROOT_INO, Error as Ext4Error, Ext4 as Ext4Reader, FileType as Ext4FileType,
    MAX_NAME_LEN, MAX_PATH_LEN, WritableBlockDevice, WriteError,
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

impl WritableBlockDevice for Ext4Device {
    fn write_blocks(&mut self, first: u64, buf: &[u8]) -> Result<(), Ext4Error> {
        self.inner
            .write_blocks(first, buf)
            .map_err(map_device_error)
    }

    fn barrier(&mut self) -> Result<(), Ext4Error> {
        self.inner.flush().map_err(map_device_error)
    }
}

/// Map a kernel block-layer error into the `ext4-ro` error vocabulary.
fn map_device_error(error: KernelError) -> Ext4Error {
    match error {
        KernelError::NoMemory => Ext4Error::NoMemory,
        KernelError::InvalidArgument => Ext4Error::InvalidArgument,
        _ => Ext4Error::Io,
    }
}

/// A mounted ext4 filesystem.
pub struct Ext4Fs {
    fs_id: u64,
    root: InodeRef,
    state: Arc<SpinLock<Ext4Reader<Ext4Device>>>,
    block_size: u32,
    blocks: u64,
    inodes: u64,
    writable: bool,
}

impl Ext4Fs {
    /// Mount the ext4 filesystem stored on `device`.
    ///
    /// The superblock and group descriptors are validated by `ext4-ro` before
    /// the root inode is materialized. Images that need journal recovery or
    /// use unsupported features fail with a typed [`KernelError`]. Write
    /// support is inherited from the block device and never changes after
    /// mount.
    pub fn new(device: Arc<dyn BlockDevice>) -> KernelResult<Self> {
        let writable = device.is_writable();
        let fs_id = next_fs_id();
        let mut filesystem = Ext4Reader::mount(Ext4Device::new(device)).map_err(map_error)?;
        let root_inode = filesystem.inode(EXT4_ROOT_INO).map_err(map_error)?;
        if !root_inode.is_dir() {
            return Err(KernelError::Corrupted);
        }
        let block_size = filesystem.block_size();
        let blocks = filesystem.superblock().blocks_count();
        let inodes = u64::from(filesystem.superblock().inodes_count);
        let state = Arc::new(SpinLock::new(filesystem));
        let root = Arc::new(Ext4Inode::from_inode(
            Arc::clone(&state),
            fs_id,
            writable,
            String::from("/"),
            &root_inode,
        )) as InodeRef;
        Ok(Self {
            fs_id,
            root,
            state,
            block_size,
            blocks,
            inodes,
            writable,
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

    /// Whether the underlying block device accepts writes.
    pub fn is_writable(&self) -> bool {
        self.writable
    }
}

/// Reject a read-write mount when the block device is read-only.
fn check_mount_mode(flags: MountFlags, writable: bool) -> KernelResult<()> {
    if !flags.contains(MountFlags::RDONLY) && !writable {
        return Err(KernelError::Abi(Errno::EROFS));
    }
    Ok(())
}

impl FileSystem for Ext4Fs {
    fn name(&self) -> &'static str {
        "ext4"
    }

    /// Return the already-mounted root.
    ///
    /// A read-write request succeeds only when the block device reports write
    /// support; the resulting mount flags decide whether the VFS forwards
    /// mutations. Read-only requests always succeed.
    fn mount(&self, _source: &str, flags: MountFlags) -> KernelResult<InodeRef> {
        check_mount_mode(flags, self.writable)?;
        Ok(Arc::clone(&self.root))
    }

    fn statfs(&self) -> KernelResult<StatFs> {
        let filesystem = self.state.lock();
        let superblock = filesystem.superblock();
        let blocks_free = superblock.free_blocks_count();
        Ok(StatFs {
            block_size: self.block_size,
            blocks: self.blocks,
            blocks_free,
            blocks_available: blocks_free,
            files: self.inodes,
            files_free: u64::from(superblock.free_inodes_count),
            name_len: MAX_NAME_LEN as u32,
        })
    }
}

/// One VFS inode backed by an ext4 inode number and filesystem path.
///
/// `path` is absolute inside the mounted filesystem (`/` is the mount root);
/// it is exactly what the path-based `ext4-ro` mutation API expects, so the
/// adapter never needs to strip a VFS mount prefix.
struct Ext4Inode {
    state: Arc<SpinLock<Ext4Reader<Ext4Device>>>,
    fs_id: u64,
    writable: bool,
    path: String,
    ino: u32,
    mode: u32,
    size: AtomicU64,
    file_type: FileType,
}

impl Ext4Inode {
    fn from_inode(
        state: Arc<SpinLock<Ext4Reader<Ext4Device>>>,
        fs_id: u64,
        writable: bool,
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
            writable,
            path,
            ino: inode.ino,
            mode: u32::from(inode.mode),
            size: AtomicU64::new(inode.size),
            file_type,
        }
    }

    /// Build a VFS inode for a child created or looked up in this directory.
    fn child(&self, path: String, inode: &ext4_ro::Inode) -> InodeRef {
        Arc::new(Self::from_inode(
            Arc::clone(&self.state),
            self.fs_id,
            self.writable,
            path,
            inode,
        ))
    }

    fn require_writable(&self) -> KernelResult<()> {
        if self.writable {
            Ok(())
        } else {
            Err(KernelError::Abi(Errno::EROFS))
        }
    }

    fn modified(&self) {
        notify_modified((self.fs_id, u64::from(self.ino)));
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
        self.size.load(Ordering::Relaxed)
    }

    fn file_type(&self) -> FileType {
        self.file_type
    }

    fn cache_id(&self) -> Option<CacheId> {
        Some((self.fs_id, u64::from(self.ino)))
    }

    fn cache_sharable(&self) -> bool {
        // A writable mount must keep private copies until mappings can be
        // invalidated atomically; read-only mounts stay shareable.
        !self.writable
    }

    fn relative_path(&self) -> Option<&str> {
        Some(&self.path)
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        let child = self
            .state
            .lock()
            .lookup(self.ino, name)
            .map_err(map_error)?;
        let path = child_path(&self.path, name);
        Ok(self.child(path, &child))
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
        if self.file_type == FileType::Symlink {
            let target = filesystem.readlink(&self.path).map_err(map_error)?;
            return copy_range(&target, offset, buf);
        }
        let inode = filesystem.inode(self.ino).map_err(map_error)?;
        filesystem.read_at(&inode, offset, buf).map_err(map_error)
    }

    fn write(&self, offset: u64, data: &[u8]) -> KernelResult<usize> {
        self.require_writable()?;
        if data.is_empty() {
            return Ok(0);
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(KernelError::InvalidArgument)?;
        let time = now_seconds();
        let mut filesystem = self.state.lock();
        let inode = filesystem.inode(self.ino).map_err(map_error)?;
        if !inode.is_regular() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        let old_size = inode.size;
        let new_len = usize::try_from(old_size.max(end)).map_err(|_| KernelError::NoMemory)?;
        let mut contents = Vec::new();
        contents
            .try_reserve_exact(new_len)
            .map_err(|_| KernelError::NoMemory)?;
        contents.resize(new_len, 0);
        if old_size > 0 {
            let old_len = usize::try_from(old_size).map_err(|_| KernelError::NoMemory)?;
            let prefix = contents.get_mut(..old_len).ok_or(KernelError::Corrupted)?;
            filesystem.read_at(&inode, 0, prefix).map_err(map_error)?;
        }
        let start = usize::try_from(offset).map_err(|_| KernelError::InvalidArgument)?;
        let write_end = start
            .checked_add(data.len())
            .ok_or(KernelError::InvalidArgument)?;
        contents
            .get_mut(start..write_end)
            .ok_or(KernelError::InvalidArgument)?
            .copy_from_slice(data);
        // The library only rewrites empty files, so reuse `set_len(0)` to
        // release the old map before writing the spliced contents.
        if old_size > 0 {
            filesystem
                .set_len(self.ino, 0, time)
                .map_err(map_write_error)?;
        }
        let updated = filesystem
            .write_file_data(self.ino, &contents, time)
            .map_err(map_write_error)?;
        self.size.store(updated.size, Ordering::Relaxed);
        drop(filesystem);
        self.modified();
        Ok(data.len())
    }

    fn create(&self, name: &str, mode: Mode) -> KernelResult<InodeRef> {
        self.require_writable()?;
        let path = child_path(&self.path, name);
        let options = create_options(mode);
        let inode = self
            .state
            .lock()
            .create_file(&path, &options)
            .map_err(map_write_error)?;
        Ok(self.child(path, &inode))
    }

    fn mkdir(&self, name: &str, mode: Mode) -> KernelResult<InodeRef> {
        self.require_writable()?;
        let path = child_path(&self.path, name);
        let options = create_options(mode);
        let inode = self
            .state
            .lock()
            .mkdir(&path, &options)
            .map_err(map_write_error)?;
        Ok(self.child(path, &inode))
    }

    fn unlink(&self, name: &str) -> KernelResult<()> {
        self.require_writable()?;
        let path = child_path(&self.path, name);
        let time = now_seconds();
        self.state
            .lock()
            .unlink(&path, time)
            .map_err(map_write_error)?;
        self.modified();
        Ok(())
    }

    fn rmdir(&self, name: &str) -> KernelResult<()> {
        self.require_writable()?;
        let path = child_path(&self.path, name);
        let time = now_seconds();
        self.state
            .lock()
            .rmdir(&path, time)
            .map_err(map_write_error)?;
        self.modified();
        Ok(())
    }

    fn symlink(&self, name: &str, target: &str) -> KernelResult<InodeRef> {
        self.require_writable()?;
        let path = child_path(&self.path, name);
        let options = create_options(Mode::new(0o777));
        let inode = self
            .state
            .lock()
            .symlink(&path, target, &options)
            .map_err(map_write_error)?;
        Ok(self.child(path, &inode))
    }

    fn hard_link(&self, name: &str, target: &InodeRef) -> KernelResult<()> {
        self.require_writable()?;
        if target.filesystem_id() != Some(self.fs_id) {
            return Err(KernelError::Abi(Errno::EXDEV));
        }
        let existing = target
            .relative_path()
            .ok_or(KernelError::Abi(Errno::EXDEV))?;
        let new_path = child_path(&self.path, name);
        let time = now_seconds();
        self.state
            .lock()
            .hardlink(existing, &new_path, time)
            .map_err(map_write_error)?;
        self.modified();
        Ok(())
    }

    fn rename(&self, old_name: &str, new_parent: &InodeRef, new_name: &str) -> KernelResult<()> {
        self.require_writable()?;
        if new_parent.filesystem_id() != Some(self.fs_id) {
            return Err(KernelError::Abi(Errno::EXDEV));
        }
        let new_directory = new_parent
            .relative_path()
            .ok_or(KernelError::Abi(Errno::EXDEV))?;
        let old_path = child_path(&self.path, old_name);
        let new_path = child_path(new_directory, new_name);
        let time = now_seconds();
        self.state
            .lock()
            .rename(&old_path, &new_path, time)
            .map_err(map_write_error)?;
        self.modified();
        Ok(())
    }

    fn truncate(&self, size: u64) -> KernelResult<()> {
        self.require_writable()?;
        let time = now_seconds();
        let updated = self
            .state
            .lock()
            .set_len(self.ino, size, time)
            .map_err(map_write_error)?;
        self.size.store(updated.size, Ordering::Relaxed);
        self.modified();
        Ok(())
    }
}

/// Current wall-clock time truncated to ext4's second-resolution timestamps.
fn now_seconds() -> u32 {
    let epoch = kernel_core::time::realtime_epoch();
    u32::try_from(epoch.max(0)).unwrap_or(u32::MAX)
}

/// Build library creation options from a VFS mode.
fn create_options(mode: Mode) -> CreateOptions {
    CreateOptions {
        mode: (mode.get() & 0o7777) as u16,
        uid: 0,
        gid: 0,
        time: now_seconds(),
    }
}

/// Copy an in-memory symlink target into a caller buffer.
fn copy_range(source: &[u8], offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
    if buf.is_empty() || offset >= source.len() as u64 {
        return Ok(0);
    }
    let start = usize::try_from(offset).map_err(|_| KernelError::InvalidArgument)?;
    let count = (source.len() - start).min(buf.len());
    let end = start.checked_add(count).ok_or(KernelError::Corrupted)?;
    let src = source.get(start..end).ok_or(KernelError::Corrupted)?;
    let dst = buf.get_mut(..count).ok_or(KernelError::Corrupted)?;
    dst.copy_from_slice(src);
    Ok(count)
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

/// Map a mutating-operation error to the closest `errno`.
fn map_write_error(error: WriteError) -> KernelError {
    match error {
        WriteError::Filesystem(inner) => map_error(inner),
        WriteError::NoSpace => KernelError::Abi(Errno::ENOSPC),
        WriteError::AlreadyExists => KernelError::AlreadyExists,
        WriteError::FileTooLarge => KernelError::Abi(Errno::EFBIG),
        WriteError::NotEmpty => KernelError::Abi(Errno::ENOTEMPTY),
        WriteError::IsADirectory => KernelError::Abi(Errno::EISDIR),
        WriteError::TooManyLinks => KernelError::Abi(Errno::EMLINK),
        WriteError::InvalidRename => KernelError::Abi(Errno::EINVAL),
    }
}

#[cfg(test)]
mod tests;
