//! Inode trait, file types, cache identity and modify hook.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::Errno;
use kernel_abi::flags::OpenFlags;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use super::permissions::{AccessMode, Credentials, InodeMeta};

/// Mask selecting the file type bits of a [`Mode`].
pub const S_IFMT: u32 = 0o170000;
pub const S_IFIFO: u32 = 0o010000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFBLK: u32 = 0o060000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFLNK: u32 = 0o120000;
pub const S_IFSOCK: u32 = 0o140000;

/// Kind of filesystem object behind an inode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileType {
    File,
    Dir,
    Symlink,
    CharDevice,
    BlockDevice,
    Fifo,
    Socket,
    #[default]
    Unknown,
}

impl FileType {
    /// Decode the type bits of a POSIX mode.
    pub const fn from_mode(mode: Mode) -> Self {
        match mode.get() & S_IFMT {
            S_IFDIR => Self::Dir,
            S_IFREG => Self::File,
            S_IFLNK => Self::Symlink,
            S_IFCHR => Self::CharDevice,
            S_IFBLK => Self::BlockDevice,
            S_IFIFO => Self::Fifo,
            S_IFSOCK => Self::Socket,
            _ => Self::Unknown,
        }
    }

    /// Encode this kind as the POSIX type bits of a [`Mode`].
    pub const fn to_mode(self) -> u32 {
        match self {
            Self::Dir => S_IFDIR,
            Self::File => S_IFREG,
            Self::Symlink => S_IFLNK,
            Self::CharDevice => S_IFCHR,
            Self::BlockDevice => S_IFBLK,
            Self::Fifo => S_IFIFO,
            Self::Socket => S_IFSOCK,
            Self::Unknown => 0,
        }
    }

    pub const fn is_dir(self) -> bool {
        matches!(self, Self::Dir)
    }
}

/// One directory entry as returned by [`Inode::readdir`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub ino: Ino,
    pub file_type: FileType,
}

impl DirEntry {
    pub fn new(name: String, ino: Ino, file_type: FileType) -> Self {
        Self {
            name,
            ino,
            file_type,
        }
    }
}

/// Reference-counted inode handle.
pub type InodeRef = Arc<dyn Inode>;

/// Stable filesystem-wide identity of one inode: `(fs_id, ino)`.
///
/// The pair keys the future page cache and file-backed mappings, so equal
/// inode numbers from different mounts never collide.
pub type CacheId = (u64, u64);

/// Next filesystem instance identifier. Identifiers start at one and are
/// never reused during a boot.
static NEXT_FS_ID: AtomicU64 = AtomicU64::new(1);

/// Return a fresh filesystem instance identifier.
pub fn next_fs_id() -> u64 {
    NEXT_FS_ID.fetch_add(1, Ordering::Relaxed)
}

/// Callback invoked after a writable inode changes.
pub type ModifyHook = fn(CacheId);

static MODIFY_HOOK: SpinLock<Option<ModifyHook>> = SpinLock::new(None);

/// Install the page-cache invalidation hook.
///
/// The kernel installs it once when the page cache is enabled. Tests replace
/// it temporarily and restore it to `None` afterwards.
pub fn set_modify_hook(hook: ModifyHook) {
    *MODIFY_HOOK.lock() = Some(hook);
}

/// Notify the installed hook that `id` changed.
///
/// The hook is copied out of the lock before it is called, so the callback
/// may take page-cache or VMA locks without inverting the lock order.
pub(crate) fn notify_modified(id: CacheId) {
    let hook = *MODIFY_HOOK.lock();
    if let Some(hook) = hook {
        hook(id);
    }
}

/// Operations every filesystem object must provide.
///
/// Mutating operations default to [`KernelError::NotSupported`] so read-only
/// drivers only implement what they can serve.
pub trait Inode: Send + Sync {
    fn ino(&self) -> Ino;
    fn mode(&self) -> Mode;
    fn size(&self) -> u64;

    /// Allocated size in 512-byte blocks reported by `stat`.
    ///
    /// Drivers that track real block allocation override this; the default
    /// derives an approximate value from the logical size.
    fn blocks(&self) -> u64 {
        self.size().saturating_add(511) / 512
    }

    fn file_type(&self) -> FileType {
        FileType::from_mode(self.mode())
    }

    /// Stable identity of this inode for the page cache and file-backed
    /// mappings.
    ///
    /// Returns `None` for nodes that must not be cached (for example device
    /// nodes); mapping such a file is rejected with `EINVAL`.
    fn cache_id(&self) -> Option<CacheId> {
        None
    }

    /// Whether read-only mappings may share the cached physical pages.
    ///
    /// Only immutable filesystems return `true`. A mutable filesystem must
    /// keep private copies until it can invalidate and unmap pinned mappings
    /// atomically.
    fn cache_sharable(&self) -> bool {
        false
    }

    /// Whether `MAP_SHARED` writable mappings are allowed on this inode.
    ///
    /// Filesystems that keep regular-file data addressable through their
    /// `cache_id` and accept writeback of pinned page-cache pages on unmap and
    /// `msync` return `true`; `tmpfs` opts in. The default preserves `EINVAL`
    /// for writable shared file mappings of other inodes.
    fn shared_writable(&self) -> bool {
        false
    }

    /// Linux `dev_t` numbers reported by `stat` for device nodes.
    fn rdev(&self) -> u64 {
        0
    }

    /// Dynamic character device backing this node, if any.
    ///
    /// devtmpfs returns the registered [`crate::char::CharDevice`] for a
    /// dynamic node. The descriptor layer opens it through
    /// [`crate::char::CharDevice::open`] so a driver can keep per-file state
    /// and serve `ioctl`, `poll` and device `mmap` from the descriptor.
    fn char_device(&self) -> Option<alloc::sync::Arc<dyn crate::char::CharDevice>> {
        None
    }

    /// Block device backing this node, if any (devtmpfs block nodes).
    fn block_device(&self) -> Option<alloc::sync::Arc<dyn crate::block::BlockDevice>> {
        None
    }

    /// Stable filesystem instance identifier, independent of [`Self::cache_id`].
    ///
    /// Used to reject hard links and renames across mounts. Drivers that do
    /// not cache pages may still implement it.
    fn filesystem_id(&self) -> Option<u64> {
        self.cache_id().map(|(fs_id, _)| fs_id)
    }

    /// Path of this inode relative to its mount root.
    ///
    /// Network and host-backed filesystems that address objects by path
    /// expose it so native rename/link implementations can resolve the
    /// destination directory. Drivers with in-memory names return `None`.
    fn relative_path(&self) -> Option<&str> {
        None
    }

    /// Owner user ID reported by `stat`.
    fn uid(&self) -> u32 {
        0
    }

    /// Owner group ID reported by `stat`.
    fn gid(&self) -> u32 {
        0
    }

    /// Number of hard links reported by `stat`.
    fn nlink(&self) -> u32 {
        1
    }

    fn atime(&self) -> Timespec {
        Timespec::ZERO
    }

    fn mtime(&self) -> Timespec {
        Timespec::ZERO
    }

    fn ctime(&self) -> Timespec {
        Timespec::ZERO
    }

    /// Check POSIX DAC permissions on this inode for `creds`.
    ///
    /// The default builds the mode/owner metadata from the inode getters and
    /// applies [`InodeMeta::check_access`]. Filesystems do not need to override
    /// it; callers that already hold the metadata can use [`InodeMeta`]
    /// directly.
    fn check_access(&self, creds: &Credentials, access: AccessMode) -> KernelResult<()> {
        InodeMeta::new(self.mode(), self.uid(), self.gid()).check_access(creds, access)
    }

    /// Boolean form of [`Self::check_access`].
    fn may_access(&self, creds: &Credentials, access: AccessMode) -> bool {
        InodeMeta::new(self.mode(), self.uid(), self.gid()).may_access(creds, access)
    }

    /// Check the permission implied by an `open(2)` access mode and `O_TRUNC`.
    fn check_open(&self, creds: &Credentials, flags: OpenFlags) -> KernelResult<()> {
        InodeMeta::new(self.mode(), self.uid(), self.gid()).check_open(creds, flags)
    }

    fn lookup(&self, _name: &str) -> KernelResult<InodeRef> {
        Err(KernelError::NotSupported)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        Err(KernelError::NotSupported)
    }

    /// Return a shared, immutable snapshot of this directory's entries.
    ///
    /// Filesystems with writable directory state cache the listing and return
    /// the same `Arc` until a mutation invalidates it. The default wraps
    /// [`Self::readdir`] so drivers without cache support keep working.
    fn readdir_cached(&self) -> KernelResult<Arc<Vec<DirEntry>>> {
        Ok(Arc::new(self.readdir()?))
    }

    fn create(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::NotSupported)
    }

    fn mkdir(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::NotSupported)
    }

    /// Create a regular file, FIFO or device node inside this directory.
    fn mknod(&self, _name: &str, _mode: Mode, _dev: u64) -> KernelResult<InodeRef> {
        Err(KernelError::NotSupported)
    }

    /// Return the writable upper backing inode for a layered filesystem.
    ///
    /// Overlay uses it to copy a lower-only target up before creating a hard
    /// link. Non-layered filesystems keep the default.
    fn materialize_upper(&self) -> KernelResult<InodeRef> {
        Err(KernelError::NotSupported)
    }

    fn unlink(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }

    fn rmdir(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }

    /// Create a symbolic link `name` pointing at `target` inside this
    /// directory.
    fn symlink(&self, _name: &str, _target: &str) -> KernelResult<InodeRef> {
        Err(KernelError::NotSupported)
    }

    /// Create a hard link `name` in this directory pointing at `target`.
    fn hard_link(&self, _name: &str, _target: &InodeRef) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }

    /// Remove `name` without adjusting its link count (rename support).
    fn take_child(&self, _name: &str) -> KernelResult<InodeRef> {
        Err(KernelError::NotSupported)
    }

    /// Insert an existing inode under `name` without adjusting its link count.
    fn put_child(&self, _name: &str, _inode: InodeRef) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }

    /// Rename `old_name` in this directory to `new_name` in `new_parent`.
    ///
    /// The default composes [`Self::take_child`] and [`Self::put_child`] so
    /// in-memory filesystems keep their current behavior. Filesystems with a
    /// native rename (for example 9P `Trenameat`) override it.
    fn rename(&self, old_name: &str, new_parent: &InodeRef, new_name: &str) -> KernelResult<()> {
        let source = self.take_child(old_name)?;
        let source_fs = source.filesystem_id();
        let parent_fs = new_parent.filesystem_id();
        if let (Some(source_fs), Some(parent_fs)) = (source_fs, parent_fs)
            && source_fs != parent_fs
        {
            let _ = self.put_child(old_name, source);
            return Err(KernelError::Abi(Errno::EXDEV));
        }
        match new_parent.lookup(new_name) {
            Ok(existing) => {
                if Arc::ptr_eq(&existing, &source) {
                    // Renaming one hard link onto another link of the same
                    // inode is a successful no-op; keep both names.
                    self.put_child(old_name, source)?;
                    return Ok(());
                }
                let result = if existing.file_type().is_dir() {
                    new_parent.rmdir(new_name)
                } else {
                    new_parent.unlink(new_name)
                };
                if let Err(error) = result {
                    let _ = self.put_child(old_name, Arc::clone(&source));
                    return Err(error);
                }
            }
            Err(KernelError::NotFound) => {}
            Err(error) => {
                let _ = self.put_child(old_name, Arc::clone(&source));
                return Err(error);
            }
        }
        if let Err(error) = new_parent.put_child(new_name, Arc::clone(&source)) {
            let _ = self.put_child(old_name, source);
            return Err(error);
        }
        source.set_parent(new_parent.ino())?;
        Ok(())
    }

    /// Update the cached parent inode number of a directory or link.
    fn set_parent(&self, _parent: Ino) -> KernelResult<()> {
        Ok(())
    }

    /// Increment the hard-link count (called by [`Self::hard_link`]).
    fn add_link(&self) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }

    /// Decrement the hard-link count (called by unlink).
    fn drop_link(&self) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }

    fn set_mode(&self, _mode: Mode) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }

    fn set_owner(&self, _uid: u32, _gid: u32) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }

    fn set_times(&self, _atime: Option<Timespec>, _mtime: Option<Timespec>) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }

    fn read(&self, _offset: u64, _buf: &mut [u8]) -> KernelResult<usize> {
        Err(KernelError::NotSupported)
    }

    fn write(&self, _offset: u64, _data: &[u8]) -> KernelResult<usize> {
        Err(KernelError::NotSupported)
    }

    fn truncate(&self, _size: u64) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }

    /// Allocate space or extend the file so it covers `offset..offset + len`.
    ///
    /// This is the mode-0 `fallocate(2)` contract. The default implementation
    /// extends through [`Self::truncate`] when the requested end is past the
    /// current size, so filesystems with size limits keep their `EFBIG` /
    /// `ENOSPC` behavior. Drivers with explicit allocation semantics override
    /// it; `FALLOC_FL_KEEP_SIZE` and mode validation live in the caller.
    fn fallocate(&self, offset: u64, len: u64) -> KernelResult<()> {
        let end = offset
            .checked_add(len)
            .ok_or(KernelError::Abi(Errno::EFBIG))?;
        if end > i64::MAX as u64 {
            return Err(KernelError::Abi(Errno::EFBIG));
        }
        if end > self.size() {
            self.truncate(end)?;
        }
        Ok(())
    }

    /// Flush this inode's filesystem data to stable storage.
    ///
    /// `fsync(2)`/`fdatasync(2)` and `sync(2)` call this. Filesystems with a
    /// write cache override it; in-memory drivers keep the default no-op.
    fn sync(&self) -> KernelResult<()> {
        Ok(())
    }

    /// Report live filesystem usage counters for the mount owning this inode.
    fn statfs(&self) -> KernelResult<super::file::StatFs> {
        Err(KernelError::NotSupported)
    }

    /// Read the extended attribute `name`.
    ///
    /// Missing attributes return `ENODATA`; drivers that do not implement
    /// extended attributes keep the default `EOPNOTSUPP`.
    fn get_xattr(&self, _name: &str) -> KernelResult<Arc<[u8]>> {
        Err(KernelError::Abi(Errno::EOPNOTSUPP))
    }

    /// Create or replace the extended attribute `name`.
    ///
    /// `flags` carries the Linux `XATTR_CREATE`/`XATTR_REPLACE` bits.
    fn set_xattr(&self, _name: &str, _value: &[u8], _flags: u32) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EOPNOTSUPP))
    }

    /// List the extended attribute names of this inode.
    fn list_xattrs(&self) -> KernelResult<Vec<String>> {
        Err(KernelError::Abi(Errno::EOPNOTSUPP))
    }

    /// Remove the extended attribute `name`.
    ///
    /// A missing attribute returns `ENODATA`.
    fn remove_xattr(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EOPNOTSUPP))
    }
}

/// Serializes tests that install the process-wide modify hook.
#[cfg(test)]
pub(crate) static TEST_HOOK_LOCK: SpinLock<()> = SpinLock::new(());

/// Restores the modify hook to `None` when a test ends, even on panic.
#[cfg(test)]
pub(crate) struct HookReset;

#[cfg(test)]
impl Drop for HookReset {
    fn drop(&mut self) {
        *MODIFY_HOOK.lock() = None;
    }
}
