//! Virtual filesystem objects and the mount registry.
//!
//! This phase is synchronous and allocation-based: a path is normalized,
//! matched against the longest mount-point prefix and walked one component at
//! a time. Page cache, dentry cache and locking are deliberately out of scope
//! here.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::Errno;
use kernel_abi::flags::OpenFlags;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode, Off, seek};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::mount::{MountFlags, MountPoint, path_covers};
use crate::path;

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

    /// Dynamic character device backing this node, if any.
    ///
    /// devtmpfs returns the registered [`crate::char::CharDevice`] for a
    /// dynamic node. The descriptor layer opens it through
    /// [`crate::char::CharDevice::open`] so a driver can keep per-file state
    /// and serve `ioctl`, `poll` and device `mmap` from the descriptor.
    fn char_device(&self) -> Option<alloc::sync::Arc<dyn crate::char::CharDevice>> {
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

    fn lookup(&self, _name: &str) -> KernelResult<InodeRef> {
        Err(KernelError::NotSupported)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        Err(KernelError::NotSupported)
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

/// An open file: an inode plus a cursor and open flags.
pub trait File: Send {
    fn inode(&self) -> &InodeRef;
    fn offset(&self) -> u64;
    fn read(&mut self, buf: &mut [u8]) -> KernelResult<usize>;
    fn write(&mut self, data: &[u8]) -> KernelResult<usize>;
    fn seek(&mut self, offset: Off, whence: i32) -> KernelResult<u64>;
}

/// Generic [`File`] implementation over an [`Inode`].
pub struct InodeFile {
    inode: InodeRef,
    offset: u64,
    flags: OpenFlags,
}

impl InodeFile {
    pub fn new(inode: InodeRef, flags: OpenFlags) -> Self {
        Self {
            inode,
            offset: 0,
            flags,
        }
    }

    /// Open an inode, validating the directory-related flags.
    pub fn open(inode: InodeRef, flags: OpenFlags) -> KernelResult<Self> {
        let file_type = inode.file_type();
        if file_type.is_dir() && (flags.bits() & 0o3) != 0 {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        if flags.contains(OpenFlags::DIRECTORY) && !file_type.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        Ok(Self::new(inode, flags))
    }

    pub fn readable(&self) -> bool {
        (self.flags.bits() & 0o3) != 0o1
    }

    pub fn writable(&self) -> bool {
        (self.flags.bits() & 0o3) != 0
    }

    pub fn inode_ref(&self) -> &InodeRef {
        &self.inode
    }
}

impl File for InodeFile {
    fn inode(&self) -> &InodeRef {
        &self.inode
    }

    fn offset(&self) -> u64 {
        self.offset
    }

    fn read(&mut self, buf: &mut [u8]) -> KernelResult<usize> {
        if !self.readable() {
            return Err(KernelError::Abi(Errno::EBADF));
        }
        let read = self.inode.read(self.offset, buf)?;
        self.offset += read as u64;
        Ok(read)
    }

    fn write(&mut self, data: &[u8]) -> KernelResult<usize> {
        if !self.writable() {
            return Err(KernelError::Abi(Errno::EBADF));
        }
        if self.flags.contains(OpenFlags::APPEND) {
            self.offset = self.inode.size();
        }
        let written = self.inode.write(self.offset, data)?;
        self.offset += written as u64;
        Ok(written)
    }

    fn seek(&mut self, offset: Off, whence: i32) -> KernelResult<u64> {
        let base: i128 = match whence {
            seek::SET => 0,
            seek::CUR => self.offset as i128,
            seek::END => self.inode.size() as i128,
            _ => return Err(KernelError::InvalidArgument),
        };
        let new_offset = base + offset.get() as i128;
        if new_offset < 0 {
            return Err(KernelError::InvalidArgument);
        }
        if new_offset > u64::MAX as i128 {
            return Err(KernelError::Abi(Errno::EOVERFLOW));
        }
        self.offset = new_offset as u64;
        Ok(self.offset)
    }
}

/// Filesystem usage counters returned by [`FileSystem::statfs`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatFs {
    pub block_size: u32,
    pub blocks: u64,
    pub blocks_free: u64,
    pub blocks_available: u64,
    pub files: u64,
    pub files_free: u64,
    pub name_len: u32,
}

/// A filesystem driver.
pub trait FileSystem: Send + Sync {
    fn name(&self) -> &'static str;

    /// Return the root inode of a freshly mounted instance.
    fn mount(&self, source: &str, flags: MountFlags) -> KernelResult<InodeRef>;

    fn statfs(&self) -> KernelResult<StatFs> {
        Err(KernelError::NotSupported)
    }

    fn sync(&self) -> KernelResult<()> {
        Ok(())
    }
}

/// A mounted filesystem instance.
pub trait Mount: Send + Sync {
    fn target(&self) -> &str;
    fn root(&self) -> &InodeRef;
    fn flags(&self) -> MountFlags;
    fn filesystem_name(&self) -> &'static str;
    fn id(&self) -> u64;
}

/// Mount table and path resolver.
#[derive(Default)]
pub struct Vfs {
    mounts: Vec<MountPoint>,
}

impl Vfs {
    pub const fn new() -> Self {
        Self { mounts: Vec::new() }
    }

    pub fn mounts(&self) -> &[MountPoint] {
        &self.mounts
    }

    /// Attach a mount point. An existing mount at the same target, and any
    /// mount below it, is replaced: the last mount wins over the old subtree.
    ///
    /// The flat mount table has no stacking. A later mount at a target makes
    /// the previous one unreachable instead of keeping it hidden underneath.
    pub fn mount(&mut self, mount: MountPoint) -> KernelResult<()> {
        self.mounts
            .retain(|existing| !mount.covers(existing.target()));
        self.mounts.push(mount);
        Ok(())
    }

    /// Ask a filesystem driver for its root and attach it at `target`.
    pub fn mount_fs(
        &mut self,
        target: &str,
        fs: &dyn FileSystem,
        source: &str,
        flags: MountFlags,
    ) -> KernelResult<()> {
        let root = fs.mount(source, flags)?;
        let mount = MountPoint::new(target, root, flags, fs.name())?;
        self.mount(mount)
    }

    /// Bind the subtree rooted at `source` onto the existing path `target`.
    ///
    /// Both paths are resolved through this table. A directory can only be
    /// bound onto a directory and a non-directory only onto a non-directory;
    /// the mismatch is reported as `ENOTDIR`. `recursive` also clones every
    /// mount below `source`, remapping its target under `target` (`MS_REC`).
    ///
    /// `flags` are per-mount flags added to the top-level bind; the cloned
    /// submounts keep their own flags. The target may already be mounted: the
    /// new bind replaces it and hides the old subtree.
    pub fn bind_mount(
        &mut self,
        source: &str,
        target: &str,
        recursive: bool,
        flags: MountFlags,
    ) -> KernelResult<()> {
        let source = path::normalize(source)?;
        let target = path::normalize(target)?;
        if !path::is_absolute(&source) || !path::is_absolute(&target) {
            return Err(KernelError::InvalidArgument);
        }
        let source_inode = self.resolve(&source)?;
        let target_inode = self.resolve(&target)?;
        if source_inode.file_type().is_dir() != target_inode.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        let source_mount = self
            .find_mount(&source)
            .ok_or(KernelError::NotFound)?
            .clone();

        let mut descendants = Vec::new();
        if recursive {
            for entry in &self.mounts {
                if entry.target() == source || !path_covers(&source, entry.target()) {
                    continue;
                }
                let Some(suffix) = bind_suffix(&source, entry.target()) else {
                    continue;
                };
                descendants.push((bind_target(&target, suffix), entry.clone()));
            }
            descendants.sort_by_key(|(mapped, _)| mapped.len());
        }

        let top = MountPoint::new(
            &target,
            Arc::clone(&source_inode),
            source_mount.flags() | flags,
            source_mount.fs_name(),
        )?;
        self.mount(top)?;
        for (mapped, entry) in descendants {
            self.mount(entry.bind_at(&mapped)?)?;
        }
        Ok(())
    }

    /// Change the per-mount flags of the mount at `target`.
    ///
    /// With `merge` (`MS_REMOUNT|MS_BIND`) only the requested flags are
    /// applied and the rest stay as they were. Without it the mutable flag set
    /// is replaced, which is the classic `MS_REMOUNT` behavior and allows
    /// clearing `RDONLY` with an empty request.
    pub fn remount(&mut self, target: &str, flags: MountFlags, merge: bool) -> KernelResult<()> {
        let target = path::normalize(target)?;
        let mount = self
            .mounts
            .iter_mut()
            .find(|mount| mount.target() == target)
            .ok_or(KernelError::NotFound)?;
        let current = mount.flags();
        let requested = flags.intersection(MountFlags::MUTABLE);
        let next = if merge {
            current.union(requested)
        } else {
            current.without(MountFlags::MUTABLE).union(requested)
        };
        mount.set_flags(next);
        Ok(())
    }

    /// Move the mount at `source` to `target` (`MS_MOVE`).
    ///
    /// The mount keeps its identity. `source` must be an exact mount target and
    /// `target` must exist; an existing mount at `target` is replaced, so the
    /// moved mount becomes the visible one.
    pub fn move_mount(&mut self, source: &str, target: &str) -> KernelResult<()> {
        let source = path::normalize(source)?;
        let target = path::normalize(target)?;
        if !path::is_absolute(&source) || !path::is_absolute(&target) {
            return Err(KernelError::InvalidArgument);
        }
        // Validate the destination before detaching anything.
        self.resolve(&target)?;
        let index = self
            .mounts
            .iter()
            .position(|mount| mount.target() == source)
            .ok_or(KernelError::InvalidArgument)?;
        let mount = self.mounts.remove(index);
        let moved = mount.moved_to(&target)?;
        self.mount(moved)
    }

    pub fn umount(&mut self, target: &str) -> KernelResult<()> {
        let target = path::normalize(target)?;
        if target == "/" {
            return Err(KernelError::Busy);
        }
        let index = self
            .mounts
            .iter()
            .position(|mount| mount.target() == target)
            .ok_or(KernelError::NotFound)?;
        let busy = self
            .mounts
            .iter()
            .any(|other| other.target() != target && path_covers(&target, other.target()));
        if busy {
            return Err(KernelError::Busy);
        }
        self.mounts.remove(index);
        Ok(())
    }

    /// Detach the mount at `target` and every mount below it (`MNT_DETACH`).
    ///
    /// This is the lazy `umount2` path: it does not fail because a nested mount
    /// is still attached. The root mount `/` remains busy.
    pub fn umount_detach(&mut self, target: &str) -> KernelResult<()> {
        let target = path::normalize(target)?;
        if target == "/" {
            return Err(KernelError::Busy);
        }
        if !self.mounts.iter().any(|mount| mount.target() == target) {
            return Err(KernelError::NotFound);
        }
        self.mounts
            .retain(|mount| !path_covers(&target, mount.target()));
        Ok(())
    }

    /// Resolve an absolute path, following symlinks in every component.
    pub fn resolve(&self, path: &str) -> KernelResult<InodeRef> {
        self.resolve_absolute(path)
    }

    /// Resolve an absolute path without following a final symlink.
    ///
    /// Intermediate symlinks are still followed, so this is the `lstat`
    /// counterpart of [`Self::resolve`].
    pub fn resolve_nofollow(&self, path: &str) -> KernelResult<InodeRef> {
        self.walk_global(path, false).map(|(inode, _)| inode)
    }

    /// Resolve a path relative to `cwd`, following symlinks.
    pub fn resolve_relative(&self, cwd: &str, path: &str) -> KernelResult<InodeRef> {
        let absolute = path::join_raw(cwd, path)?;
        self.resolve_absolute(&absolute)
    }

    /// Resolve a path relative to `cwd` without following a final symlink.
    pub fn resolve_relative_nofollow(&self, cwd: &str, path: &str) -> KernelResult<InodeRef> {
        let absolute = path::join_raw(cwd, path)?;
        self.walk_global(&absolute, false).map(|(inode, _)| inode)
    }

    /// Resolve `path` as seen from inside the logical root `root`.
    ///
    /// The kernel does not keep a per-process mount namespace here, so a
    /// chroot is modelled as a path prefix: absolute paths and absolute
    /// symlink targets are anchored at `root` instead of the global `/`, and
    /// `..` never climbs above `root`. `cwd` is interpreted relative to
    /// `root`; a leading `/` on `cwd` is accepted and ignored.
    ///
    /// Returns the canonical *global* path with every symlink already
    /// resolved. Callers that need the inode as well can use
    /// [`Self::resolve_from_root_with`].
    pub fn resolve_from_root(&self, root: &str, cwd: &str, path: &str) -> KernelResult<String> {
        self.resolve_from_root_with(root, cwd, path, true)
            .map(|(_, canonical)| canonical)
    }

    /// Like [`Self::resolve_from_root`] but keeps a final symlink unresolved.
    pub fn resolve_from_root_nofollow(
        &self,
        root: &str,
        cwd: &str,
        path: &str,
    ) -> KernelResult<String> {
        self.resolve_from_root_with(root, cwd, path, false)
            .map(|(_, canonical)| canonical)
    }

    /// Shared implementation of the logical-root resolvers.
    ///
    /// `root` must be an absolute path inside the mount table. When
    /// `follow_final` is false the last component may resolve to a symlink
    /// inode, which is what `readlink`/`lstat` inside the root need.
    pub fn resolve_from_root_with(
        &self,
        root: &str,
        cwd: &str,
        path: &str,
        follow_final: bool,
    ) -> KernelResult<(InodeRef, String)> {
        let root = self.absolute(root)?;
        let (root_inode, canonical_root) = self.walk_global(&root, true)?;
        if !root_inode.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        let logical = chroot_path(cwd, path)?;
        let mounts = VfsMounts(self);
        walk_logical(&mounts, &canonical_root, root_inode, &logical, follow_final)
    }

    /// Clone the mount that covers `path` so the caller can walk it after
    /// dropping the mount-registry lock.
    ///
    /// This keeps slow filesystem I/O (for example block-device reads on
    /// ext4) outside the global VFS lock. The returned path is normalized and
    /// absolute.
    pub fn mount_snapshot(&self, path: &str) -> KernelResult<(MountPoint, String)> {
        let normalized = self.absolute(path)?;
        let mount = self
            .find_mount(&normalized)
            .ok_or(KernelError::NotFound)?
            .clone();
        Ok((mount, normalized))
    }

    /// Open `path` with the given flags, enforcing the mount's `ro` flag.
    pub fn open(&self, path: &str, flags: OpenFlags) -> KernelResult<InodeFile> {
        let (inode, canonical) = self.walk_global(path, true)?;
        let mount = self.find_mount(&canonical).ok_or(KernelError::NotFound)?;
        if mount.flags().contains(MountFlags::RDONLY) && (flags.bits() & 0o3) != 0 {
            return Err(KernelError::Abi(Errno::EROFS));
        }
        InodeFile::open(inode, flags)
    }

    pub fn create(&self, path: &str, mode: Mode) -> KernelResult<InodeRef> {
        let (parent, name) = self.parent(path)?;
        parent.create(&name, mode)
    }

    pub fn mkdir(&self, path: &str, mode: Mode) -> KernelResult<InodeRef> {
        let (parent, name) = self.parent(path)?;
        parent.mkdir(&name, mode)
    }

    pub fn unlink(&self, path: &str) -> KernelResult<()> {
        let (parent, name) = self.parent(path)?;
        parent.unlink(&name)
    }

    pub fn rmdir(&self, path: &str) -> KernelResult<()> {
        let (parent, name) = self.parent(path)?;
        parent.rmdir(&name)
    }

    fn absolute(&self, path: &str) -> KernelResult<String> {
        let normalized = path::normalize(path)?;
        if !path::is_absolute(&normalized) {
            return Err(KernelError::InvalidArgument);
        }
        Ok(normalized)
    }

    fn resolve_absolute(&self, path: &str) -> KernelResult<InodeRef> {
        self.walk_global(path, true).map(|(inode, _)| inode)
    }

    /// Walk an absolute path from the root mount and return the inode plus its
    /// canonical global path.
    fn walk_global(&self, path: &str, follow_final: bool) -> KernelResult<(InodeRef, String)> {
        let (root_path, root_inode, logical) = self.global_start(path)?;
        let mounts = VfsMounts(self);
        walk_logical(&mounts, &root_path, root_inode, &logical, follow_final)
    }

    /// Choose the starting frame for an absolute path.
    ///
    /// Normally this is the `/` mount. When the table has no root mount (tests
    /// and early boot mount only a subtree), start at the longest mount that
    /// covers the path, preserving the historical `resolve` behavior.
    fn global_start(&self, path: &str) -> KernelResult<(String, InodeRef, String)> {
        if !path::is_absolute(path) {
            return Err(KernelError::InvalidArgument);
        }
        if path.len() > path::MAX_PATH_LEN {
            return Err(KernelError::Abi(Errno::ENAMETOOLONG));
        }
        if path.as_bytes().contains(&0) {
            return Err(KernelError::InvalidArgument);
        }
        if let Some(root) = self.find_mount("/") {
            return Ok((
                String::from("/"),
                Arc::clone(root.root()),
                String::from(path),
            ));
        }
        let mount = self.find_mount(path).ok_or(KernelError::NotFound)?;
        let target = String::from(mount.target());
        let logical = if path == target {
            String::from("/")
        } else {
            String::from(&path[target.len()..])
        };
        Ok((target, Arc::clone(mount.root()), logical))
    }

    pub fn parent(&self, path: &str) -> KernelResult<(InodeRef, String)> {
        let normalized = self.absolute(path)?;
        let (parent_path, name) = path::split_parent(&normalized)?;
        let parent = self.resolve_absolute(parent_path)?;
        Ok((parent, String::from(name)))
    }

    fn find_mount(&self, path: &str) -> Option<&MountPoint> {
        self.mounts
            .iter()
            .filter(|mount| mount.covers(path))
            .max_by_key(|mount| mount.target().len())
    }
}

/// Suffix of `path` below `base`, used to remap recursive bind mounts.
///
/// Returns `""` when both paths are equal, the full `path` when `base` is `/`,
/// or a suffix that starts with `/`. `None` means `path` is not below `base`.
fn bind_suffix<'a>(base: &str, path: &'a str) -> Option<&'a str> {
    if path == base {
        return Some("");
    }
    if !path_covers(base, path) {
        return None;
    }
    if base == "/" {
        return Some(path);
    }
    let rest = path.strip_prefix(base)?;
    rest.starts_with('/').then_some(rest)
}

/// Map a bind suffix below the new target path.
fn bind_target(base: &str, suffix: &str) -> String {
    if suffix.is_empty() {
        return String::from(base);
    }
    if base == "/" {
        return String::from(suffix);
    }
    let mut target = String::with_capacity(base.len() + suffix.len());
    target.push_str(base);
    target.push_str(suffix);
    target
}

/// Walk an absolute `path` inside a mount snapshot returned by
/// [`Vfs::mount_snapshot`], following symlinks in every component.
///
/// Absolute symlink targets are anchored at the mount's target (the logical
/// root of the snapshot); a target that stays outside that root fails with
/// `EXDEV`. Targets that stay inside are walked within the snapshot. No
/// global VFS lock is required: the mount owns its root inode and target.
pub fn walk_mount(mount: &MountPoint, path: &str) -> KernelResult<InodeRef> {
    walk_mount_with(mount, path, true)
}

/// Like [`walk_mount`] but does not follow a symlink in the final component.
///
/// Intermediate symlinks are still followed. This is the snapshot equivalent
/// of `lstat`/`readlink` resolution.
pub fn walk_mount_nofollow(mount: &MountPoint, path: &str) -> KernelResult<InodeRef> {
    walk_mount_with(mount, path, false)
}

fn walk_mount_with(mount: &MountPoint, path: &str, follow_final: bool) -> KernelResult<InodeRef> {
    if !mount.covers(path) {
        return Err(KernelError::Abi(Errno::EXDEV));
    }
    let target = mount.target();
    let logical = if path == target {
        "/"
    } else {
        &path[target.len()..]
    };
    let mounts = SnapshotMounts { mount };
    walk_logical(
        &mounts,
        target,
        Arc::clone(mount.root()),
        logical,
        follow_final,
    )
    .map(|(inode, _)| inode)
}

/// Resolve a path relative to `cwd` inside a logical root.
///
/// Absolute paths are used as-is (relative to the root) and relative ones are
/// joined after the root and then processed by [`chroot_path`].
fn chroot_path(cwd: &str, path: &str) -> KernelResult<String> {
    if path.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    if path.len() > path::MAX_PATH_LEN {
        return Err(KernelError::Abi(Errno::ENAMETOOLONG));
    }
    if path.as_bytes().contains(&0) {
        return Err(KernelError::InvalidArgument);
    }
    if path::is_absolute(path) {
        return Ok(String::from(path));
    }

    let cwd = if cwd.trim_start_matches('/').is_empty() {
        String::from("/")
    } else {
        path::normalize(&format!("/{}", cwd.trim_start_matches('/')))?
    };
    let mut out = String::with_capacity(cwd.len() + path.len() + 1);
    out.push_str(&cwd);
    if cwd != "/" {
        out.push('/');
    }
    out.push_str(path);
    Ok(out)
}

/// A mount table view used by [`walk_logical`].
trait MountLookup {
    /// Return a mount whose target is exactly `path`.
    fn mount_exact(&self, path: &str) -> Option<MountPoint>;
}

struct VfsMounts<'a>(&'a Vfs);

impl MountLookup for VfsMounts<'_> {
    fn mount_exact(&self, path: &str) -> Option<MountPoint> {
        self.0
            .find_mount(path)
            .filter(|mount| mount.target() == path)
            .cloned()
    }
}

struct SnapshotMounts<'a> {
    mount: &'a MountPoint,
}

impl MountLookup for SnapshotMounts<'_> {
    fn mount_exact(&self, path: &str) -> Option<MountPoint> {
        if self.mount.target() == path {
            Some(self.mount.clone())
        } else {
            None
        }
    }
}

struct WalkFrame {
    /// Canonical logical path of the directory, relative to the walk root.
    logical: String,
    node: InodeRef,
}

/// Core symlink-aware path walker.
///
/// `root_path` is the canonical global path of the logical root (either `/`
/// or a chroot prefix) and `root_inode` is its directory inode. `path` is
/// interpreted relative to that root: a leading `/` means the root itself, so
/// for a chroot `root_path = /mnt` and `path = /lib64` walks `/mnt` + `lib64`.
///
/// Symlink targets are expanded in place: relative targets continue from the
/// link's parent directory and absolute targets restart at `root_path`.
/// `..` pops the tracked directory stack and is clamped at the root, so it can
/// never escape it. More than [`path::MAX_SYMLINKS`] links yield `ELOOP`.
///
/// Returns the resolved inode and its canonical global path.
fn walk_logical(
    mounts: &dyn MountLookup,
    root_path: &str,
    root_inode: InodeRef,
    path: &str,
    follow_final: bool,
) -> KernelResult<(InodeRef, String)> {
    if path.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    if path.len() > path::MAX_PATH_LEN {
        return Err(KernelError::Abi(Errno::ENAMETOOLONG));
    }
    if path.as_bytes().contains(&0) {
        return Err(KernelError::InvalidArgument);
    }

    // Stack of pending names: the next component is at the end.
    let mut pending = Vec::new();
    split_components(path, &mut pending)?;
    pending.reverse();

    let mut frames = Vec::new();
    frames.push(WalkFrame {
        logical: String::from("/"),
        node: root_inode,
    });
    let mut links = 0usize;

    while let Some(name) = pending.pop() {
        if name == "." {
            continue;
        }
        if name == ".." {
            if frames.len() > 1 {
                frames.pop();
            }
            continue;
        }

        let current = frames.last().ok_or(KernelError::NotFound)?;
        let current_node = Arc::clone(&current.node);
        let child_logical = join_logical(&current.logical, &name);
        let global = global_path(root_path, &child_logical);
        let last = pending.is_empty();

        // A mount target shadows whatever lives underneath it, and the
        // underlying directory may not even exist (early-boot mounts).
        if let Some(mount) = mounts.mount_exact(&global) {
            let mount_root = Arc::clone(mount.root());
            if last {
                return Ok((mount_root, global));
            }
            frames.push(WalkFrame {
                logical: child_logical,
                node: mount_root,
            });
            continue;
        }

        let child = current_node.lookup(&name)?;

        if child.file_type() == FileType::Symlink && (!last || follow_final) {
            links = links.saturating_add(1);
            if links > path::MAX_SYMLINKS {
                return Err(KernelError::Abi(Errno::ELOOP));
            }
            let target = read_link(&child)?;
            if target.starts_with('/') {
                frames.truncate(1);
            }
            let mut target_components = Vec::new();
            split_components(&target, &mut target_components)?;
            for component in target_components.into_iter().rev() {
                pending.push(component);
            }
            continue;
        }

        if !last {
            if !child.file_type().is_dir() {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
            frames.push(WalkFrame {
                logical: child_logical,
                node: child,
            });
            continue;
        }

        return Ok((child, global));
    }

    let frame = frames.last().ok_or(KernelError::NotFound)?;
    Ok((
        Arc::clone(&frame.node),
        global_path(root_path, &frame.logical),
    ))
}

/// Split `path` into validated components, skipping empty ones.
fn split_components(path: &str, out: &mut Vec<String>) -> KernelResult<()> {
    for component in path.split('/') {
        if component.is_empty() {
            continue;
        }
        if component.len() > path::MAX_NAME_LEN {
            return Err(KernelError::Abi(Errno::ENAMETOOLONG));
        }
        if component.as_bytes().contains(&0) {
            return Err(KernelError::InvalidArgument);
        }
        out.push(String::from(component));
    }
    Ok(())
}

/// Read the payload of a symlink inode as a path string.
fn read_link(inode: &InodeRef) -> KernelResult<String> {
    let size = usize::try_from(inode.size()).map_err(|_| KernelError::Abi(Errno::ENAMETOOLONG))?;
    if size == 0 {
        return Err(KernelError::NotFound);
    }
    if size > path::MAX_PATH_LEN {
        return Err(KernelError::Abi(Errno::ENAMETOOLONG));
    }
    let mut buffer = alloc::vec![0u8; size];
    let read = inode.read(0, &mut buffer)?;
    buffer.truncate(read);
    if buffer.is_empty() {
        return Err(KernelError::NotFound);
    }
    String::from_utf8(buffer).map_err(|_| KernelError::InvalidArgument)
}

fn join_logical(parent: &str, name: &str) -> String {
    if parent == "/" {
        let mut out = String::with_capacity(name.len() + 1);
        out.push('/');
        out.push_str(name);
        out
    } else {
        let mut out = String::with_capacity(parent.len() + name.len() + 1);
        out.push_str(parent);
        out.push('/');
        out.push_str(name);
        out
    }
}

fn global_path(root: &str, logical: &str) -> String {
    if root == "/" {
        return String::from(logical);
    }
    if logical == "/" {
        return String::from(root);
    }
    let mut out = String::with_capacity(root.len() + logical.len());
    out.push_str(root);
    out.push_str(logical);
    out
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmpfs::Tmpfs;

    static HOOK_FS_ID: AtomicU64 = AtomicU64::new(0);
    static HOOK_INO: AtomicU64 = AtomicU64::new(0);

    fn capture_hook(id: CacheId) {
        HOOK_FS_ID.store(id.0, Ordering::Relaxed);
        HOOK_INO.store(id.1, Ordering::Relaxed);
    }

    #[test]
    fn type_bits_roundtrip() {
        assert_eq!(
            FileType::from_mode(Mode::new(S_IFDIR | 0o755)),
            FileType::Dir
        );
        assert_eq!(
            FileType::from_mode(Mode::new(S_IFREG | 0o644)),
            FileType::File
        );
        assert_eq!(FileType::Dir.to_mode(), S_IFDIR);
        assert_eq!(FileType::File.to_mode(), S_IFREG);
    }

    #[test]
    fn vfs_resolves_and_opens() {
        let fs = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &fs, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.mkdir("/etc", Mode::new(0o755)).unwrap();
        vfs.create("/etc/motd", Mode::new(0o644)).unwrap();

        let inode = vfs.resolve("/etc/./motd").unwrap();
        assert_eq!(inode.file_type(), FileType::File);

        let mut file = vfs.open("/etc/motd", OpenFlags::RDWR).unwrap();
        assert_eq!(file.write(b"kernel\n").unwrap(), 7);
        assert_eq!(file.seek(Off::new(0), seek::SET).unwrap(), 0);
        let mut buf = [0u8; 7];
        assert_eq!(file.read(&mut buf).unwrap(), 7);
        assert_eq!(&buf, b"kernel\n");
    }

    #[test]
    fn nested_mount_wins_longest_prefix() {
        let root_fs = Tmpfs::new();
        let mnt_fs = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &root_fs, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.mount_fs("/mnt", &mnt_fs, "tmpfs", MountFlags::empty())
            .unwrap();

        vfs.create("/a", Mode::new(0o644)).unwrap();
        vfs.create("/mnt/b", Mode::new(0o644)).unwrap();

        assert_eq!(vfs.resolve("/a").unwrap().ino(), Ino::new(2));
        assert_eq!(vfs.resolve("/mnt").unwrap().ino(), Ino::new(1));
        assert_eq!(vfs.resolve("/mnt/b").unwrap().ino(), Ino::new(2));
        assert_eq!(
            vfs.resolve("/missing").err().unwrap(),
            KernelError::NotFound
        );
    }

    #[test]
    fn readonly_mount_rejects_writes() {
        let fs = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &fs, "tmpfs", MountFlags::RDONLY).unwrap();
        vfs.create("/f", Mode::new(0o644)).unwrap();

        let err = vfs.open("/f", OpenFlags::RDWR).err().unwrap();
        assert_eq!(err, KernelError::Abi(Errno::EROFS));
        assert!(vfs.open("/f", OpenFlags::RDONLY).is_ok());
    }

    #[test]
    fn umount_root_is_busy() {
        let fs = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &fs, "tmpfs", MountFlags::empty())
            .unwrap();
        assert_eq!(vfs.umount("/").err().unwrap(), KernelError::Busy);
        assert_eq!(vfs.umount("/nope").err().unwrap(), KernelError::NotFound);
    }

    #[test]
    fn overmount_replaces_the_previous_tree() {
        let root = Tmpfs::new();
        let first = Tmpfs::new();
        let second = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.mkdir("/mnt", Mode::new(0o755)).unwrap();
        vfs.mount_fs("/mnt", &first, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.create("/mnt/old", Mode::new(0o644)).unwrap();

        vfs.mount_fs("/mnt", &second, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.create("/mnt/new", Mode::new(0o644)).unwrap();

        assert_eq!(vfs.resolve("/mnt/new").unwrap().ino(), Ino::new(2));
        assert_eq!(
            vfs.resolve("/mnt/old").err().unwrap(),
            KernelError::NotFound
        );
        assert_eq!(
            vfs.mounts()
                .iter()
                .filter(|mount| mount.target() == "/mnt")
                .count(),
            1
        );
    }

    #[test]
    fn bind_mount_directory_shares_the_source_inode() {
        let root = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.mkdir("/src", Mode::new(0o755)).unwrap();
        vfs.mkdir("/dst", Mode::new(0o755)).unwrap();
        vfs.create("/src/file", Mode::new(0o644)).unwrap();
        vfs.mount_fs("/dst", &Tmpfs::new(), "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.create("/dst/old", Mode::new(0o644)).unwrap();

        vfs.bind_mount("/src", "/dst", false, MountFlags::empty())
            .unwrap();

        let source = vfs.resolve("/src/file").unwrap();
        let bound = vfs.resolve("/dst/file").unwrap();
        assert!(Arc::ptr_eq(&source, &bound));
        assert_eq!(
            vfs.resolve("/dst/old").err().unwrap(),
            KernelError::NotFound
        );
        assert_eq!(vfs.resolve("/dst").unwrap().file_type(), FileType::Dir);
        assert_eq!(
            vfs.mounts()
                .iter()
                .find(|mount| mount.target() == "/dst")
                .map(MountPoint::fs_name),
            Some("tmpfs")
        );
    }

    #[test]
    fn bind_mount_file_shares_the_source_inode() {
        let root = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.create("/source", Mode::new(0o644)).unwrap();
        vfs.create("/target", Mode::new(0o644)).unwrap();

        vfs.bind_mount("/source", "/target", false, MountFlags::empty())
            .unwrap();

        assert!(Arc::ptr_eq(
            &vfs.resolve("/source").unwrap(),
            &vfs.resolve("/target").unwrap()
        ));
        assert_eq!(vfs.resolve("/target").unwrap().file_type(), FileType::File);
    }

    #[test]
    fn recursive_bind_clones_submounts() {
        let root = Tmpfs::new();
        let outer = Tmpfs::new();
        let inner = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.mkdir("/mnt", Mode::new(0o755)).unwrap();
        vfs.mount_fs("/mnt", &outer, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.create("/mnt/top", Mode::new(0o644)).unwrap();
        vfs.mkdir("/mnt/sub", Mode::new(0o755)).unwrap();
        vfs.mount_fs("/mnt/sub", &inner, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.create("/mnt/sub/deep", Mode::new(0o644)).unwrap();
        vfs.mkdir("/copy", Mode::new(0o755)).unwrap();

        vfs.bind_mount("/mnt", "/copy", true, MountFlags::empty())
            .unwrap();

        assert!(vfs.mounts().iter().any(|mount| mount.target() == "/copy"));
        assert!(
            vfs.mounts()
                .iter()
                .any(|mount| mount.target() == "/copy/sub")
        );
        assert!(Arc::ptr_eq(
            &vfs.resolve("/mnt/top").unwrap(),
            &vfs.resolve("/copy/top").unwrap()
        ));
        assert!(Arc::ptr_eq(
            &vfs.resolve("/mnt/sub/deep").unwrap(),
            &vfs.resolve("/copy/sub/deep").unwrap()
        ));
    }

    #[test]
    fn remount_applies_or_replaces_mutable_flags() {
        let root = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.mkdir("/tmp", Mode::new(0o755)).unwrap();
        vfs.mount_fs("/tmp", &Tmpfs::new(), "tmpfs", MountFlags::NOEXEC)
            .unwrap();

        // Bind-style remount: only the requested flags are applied.
        vfs.remount("/tmp", MountFlags::RDONLY, true).unwrap();
        let flags = vfs
            .mounts()
            .iter()
            .find(|mount| mount.target() == "/tmp")
            .map(MountPoint::flags)
            .unwrap();
        assert!(flags.contains(MountFlags::RDONLY));
        assert!(flags.contains(MountFlags::NOEXEC));

        // Classic remount: the mutable set is replaced.
        vfs.remount("/tmp", MountFlags::NODEV, false).unwrap();
        let flags = vfs
            .mounts()
            .iter()
            .find(|mount| mount.target() == "/tmp")
            .map(MountPoint::flags)
            .unwrap();
        assert!(flags.contains(MountFlags::NODEV));
        assert!(!flags.contains(MountFlags::RDONLY));
        assert!(!flags.contains(MountFlags::NOEXEC));

        assert_eq!(
            vfs.remount("/missing", MountFlags::empty(), false)
                .err()
                .unwrap(),
            KernelError::NotFound
        );
    }

    #[test]
    fn move_mount_preserves_identity_and_overmounts_target() {
        let root = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.mkdir("/src", Mode::new(0o755)).unwrap();
        vfs.mkdir("/dst", Mode::new(0o755)).unwrap();
        vfs.mount_fs("/src", &Tmpfs::new(), "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.create("/src/file", Mode::new(0o644)).unwrap();
        let id = vfs
            .mounts()
            .iter()
            .find(|mount| mount.target() == "/src")
            .map(MountPoint::id)
            .unwrap();

        vfs.move_mount("/src", "/dst").unwrap();

        let moved = vfs
            .mounts()
            .iter()
            .find(|mount| mount.target() == "/dst")
            .unwrap();
        assert_eq!(moved.id(), id);
        assert_eq!(vfs.resolve("/dst/file").unwrap().ino(), Ino::new(2));
        assert_eq!(
            vfs.resolve("/src/file").err().unwrap(),
            KernelError::NotFound
        );
        assert_eq!(
            vfs.move_mount("/missing", "/dst").err().unwrap(),
            KernelError::InvalidArgument
        );
    }

    #[test]
    fn umount_detach_removes_the_subtree() {
        let root = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.mkdir("/mnt", Mode::new(0o755)).unwrap();
        vfs.mount_fs("/mnt", &Tmpfs::new(), "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.mkdir("/mnt/sub", Mode::new(0o755)).unwrap();
        vfs.mount_fs("/mnt/sub", &Tmpfs::new(), "tmpfs", MountFlags::empty())
            .unwrap();

        assert_eq!(vfs.umount("/mnt").err().unwrap(), KernelError::Busy);
        vfs.umount_detach("/mnt").unwrap();
        assert!(
            !vfs.mounts()
                .iter()
                .any(|mount| mount.target() == "/mnt" || mount.target() == "/mnt/sub")
        );
        assert_eq!(vfs.resolve("/mnt").unwrap().file_type(), FileType::Dir);
        assert_eq!(
            vfs.umount_detach("/mnt/sub").err().unwrap(),
            KernelError::NotFound
        );
    }

    #[test]
    fn fs_ids_are_unique_and_monotonic() {
        let first = next_fs_id();
        let second = next_fs_id();
        assert!(second > first);

        let ids: Vec<u64> = (0..16).map(|_| next_fs_id()).collect();
        for pair in ids.windows(2) {
            assert!(pair[1] > pair[0]);
        }
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), ids.len());
    }

    #[test]
    fn modify_hook_installs_and_fires() {
        let _guard = TEST_HOOK_LOCK.lock();
        let reset = HookReset;

        set_modify_hook(capture_hook);
        notify_modified((u64::MAX, 42));
        assert_eq!(HOOK_FS_ID.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(HOOK_INO.load(Ordering::Relaxed), 42);

        drop(reset);
        notify_modified((7, 9));
        assert_eq!(HOOK_FS_ID.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(HOOK_INO.load(Ordering::Relaxed), 42);
    }

    fn root_vfs() -> Vfs {
        let fs = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &fs, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs
    }

    fn symlink_at(vfs: &Vfs, link: &str, target: &str) {
        let (parent, name) = vfs.parent(link).unwrap();
        parent.symlink(&name, target).unwrap();
    }

    fn assert_same_inode(left: &InodeRef, right: &InodeRef) {
        assert!(
            Arc::ptr_eq(left, right),
            "expected the same inode, got {} and {}",
            left.ino().get(),
            right.ino().get()
        );
    }

    #[test]
    fn relative_symlink_resolves_against_link_directory() {
        let vfs = root_vfs();
        vfs.mkdir("/a", Mode::new(0o755)).unwrap();
        vfs.mkdir("/b", Mode::new(0o755)).unwrap();
        vfs.create("/b/file", Mode::new(0o644)).unwrap();
        symlink_at(&vfs, "/a/link", "../b/file");

        let expected = vfs.resolve("/b/file").unwrap();
        let resolved = vfs.resolve("/a/link").unwrap();
        assert_same_inode(&resolved, &expected);
        assert_eq!(resolved.file_type(), FileType::File);
    }

    #[test]
    fn absolute_symlink_anchors_at_global_root() {
        let vfs = root_vfs();
        vfs.mkdir("/usr", Mode::new(0o755)).unwrap();
        vfs.mkdir("/usr/lib", Mode::new(0o755)).unwrap();
        vfs.create("/usr/lib/os-release", Mode::new(0o644)).unwrap();
        symlink_at(&vfs, "/lib64", "/usr/lib");

        let resolved = vfs.resolve("/lib64/os-release").unwrap();
        assert_same_inode(&resolved, &vfs.resolve("/usr/lib/os-release").unwrap());
        assert_eq!(
            vfs.resolve_from_root("/", "/", "/lib64/os-release")
                .unwrap(),
            "/usr/lib/os-release"
        );
    }

    #[test]
    fn symlink_chain_resolves() {
        let vfs = root_vfs();
        vfs.mkdir("/usr", Mode::new(0o755)).unwrap();
        vfs.mkdir("/usr/bin", Mode::new(0o755)).unwrap();
        vfs.create("/usr/bin/true", Mode::new(0o755)).unwrap();
        symlink_at(&vfs, "/bin", "usr/bin");
        symlink_at(&vfs, "/true", "/bin/true");

        assert_same_inode(
            &vfs.resolve("/true").unwrap(),
            &vfs.resolve("/usr/bin/true").unwrap(),
        );
    }

    #[test]
    fn symlink_loop_returns_eloop() {
        let vfs = root_vfs();
        vfs.mkdir("/a", Mode::new(0o755)).unwrap();
        symlink_at(&vfs, "/a/one", "two");
        symlink_at(&vfs, "/a/two", "one");

        assert_eq!(
            vfs.resolve("/a/one").err().unwrap(),
            KernelError::Abi(Errno::ELOOP)
        );
        assert_eq!(
            vfs.resolve_nofollow("/a/one").unwrap().file_type(),
            FileType::Symlink
        );
    }

    #[test]
    fn symlink_chain_limit_is_forty() {
        let vfs = root_vfs();
        vfs.mkdir("/chain", Mode::new(0o755)).unwrap();
        vfs.create("/chain/end", Mode::new(0o644)).unwrap();
        for index in 0..40 {
            let link = format!("/chain/l{index}");
            let target = if index == 39 {
                String::from("end")
            } else {
                format!("l{}", index + 1)
            };
            symlink_at(&vfs, &link, &target);
        }
        assert_same_inode(
            &vfs.resolve("/chain/l0").unwrap(),
            &vfs.resolve("/chain/end").unwrap(),
        );

        vfs.mkdir("/chain2", Mode::new(0o755)).unwrap();
        vfs.create("/chain2/end", Mode::new(0o644)).unwrap();
        for index in 0..41 {
            let link = format!("/chain2/l{index}");
            let target = if index == 40 {
                String::from("end")
            } else {
                format!("l{}", index + 1)
            };
            symlink_at(&vfs, &link, &target);
        }
        assert_eq!(
            vfs.resolve("/chain2/l0").err().unwrap(),
            KernelError::Abi(Errno::ELOOP)
        );
    }

    #[test]
    fn dotdot_components_clamp_at_root() {
        let vfs = root_vfs();
        vfs.mkdir("/a", Mode::new(0o755)).unwrap();
        vfs.mkdir("/a/b", Mode::new(0o755)).unwrap();
        symlink_at(&vfs, "/a/b/up", "../../..");
        symlink_at(&vfs, "/a/b/abs", "/../../..");

        let root = vfs.resolve("/").unwrap();
        assert_same_inode(&vfs.resolve("/a/b/up").unwrap(), &root);
        assert_same_inode(&vfs.resolve("/a/b/abs").unwrap(), &root);
        assert_same_inode(&vfs.resolve("/../../..").unwrap(), &root);
    }

    #[test]
    fn symlink_to_directory_tracks_dotdot() {
        let vfs = root_vfs();
        vfs.mkdir("/real", Mode::new(0o755)).unwrap();
        vfs.create("/real/x", Mode::new(0o644)).unwrap();
        vfs.create("/x", Mode::new(0o644)).unwrap();
        symlink_at(&vfs, "/p", "real");

        assert_same_inode(
            &vfs.resolve("/p/x").unwrap(),
            &vfs.resolve("/real/x").unwrap(),
        );
        assert_same_inode(
            &vfs.resolve("/p/../x").unwrap(),
            &vfs.resolve("/x").unwrap(),
        );
        assert_same_inode(&vfs.resolve("/p/..").unwrap(), &vfs.resolve("/").unwrap());
    }

    #[test]
    fn nofollow_returns_the_final_symlink() {
        let vfs = root_vfs();
        vfs.create("/target", Mode::new(0o644)).unwrap();
        symlink_at(&vfs, "/link", "target");

        let link = vfs.resolve_nofollow("/link").unwrap();
        assert_eq!(link.file_type(), FileType::Symlink);
        let mut payload = [0u8; 6];
        let read = link.read(0, &mut payload).unwrap();
        assert_eq!(&payload[..read], b"target");
        assert_same_inode(
            &vfs.resolve("/link").unwrap(),
            &vfs.resolve("/target").unwrap(),
        );
        assert_eq!(
            vfs.resolve_relative_nofollow("/", "link")
                .unwrap()
                .file_type(),
            FileType::Symlink
        );
    }

    #[test]
    fn snapshot_walk_follows_and_can_disable_nofollow() {
        let vfs = root_vfs();
        vfs.mkdir("/usr", Mode::new(0o755)).unwrap();
        vfs.mkdir("/usr/lib", Mode::new(0o755)).unwrap();
        vfs.create("/usr/lib/os-release", Mode::new(0o644)).unwrap();
        symlink_at(&vfs, "/lib64", "usr/lib");

        let (mount, path) = vfs.mount_snapshot("/lib64/os-release").unwrap();
        assert_same_inode(
            &walk_mount(&mount, &path).unwrap(),
            &vfs.resolve("/usr/lib/os-release").unwrap(),
        );

        let (mount, path) = vfs.mount_snapshot("/lib64").unwrap();
        assert_eq!(
            walk_mount_nofollow(&mount, &path).unwrap().file_type(),
            FileType::Symlink
        );
        assert_same_inode(
            &walk_mount(&mount, &path).unwrap(),
            &vfs.resolve("/usr/lib").unwrap(),
        );
    }

    #[test]
    fn snapshot_walk_anchors_absolute_links_at_mount_target() {
        let base = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &base, "tmpfs", MountFlags::empty())
            .unwrap();
        let rootfs = Tmpfs::new();
        vfs.mount_fs("/mnt", &rootfs, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.mkdir("/mnt/usr", Mode::new(0o755)).unwrap();
        vfs.create("/mnt/usr/lib", Mode::new(0o644)).unwrap();
        symlink_at(&vfs, "/mnt/lib64", "/usr/lib");

        let (mount, path) = vfs.mount_snapshot("/mnt/lib64").unwrap();
        assert_same_inode(
            &walk_mount(&mount, &path).unwrap(),
            &vfs.resolve("/mnt/usr/lib").unwrap(),
        );
        assert_eq!(
            walk_mount(&mount, "/usr/lib").err().unwrap(),
            KernelError::Abi(Errno::EXDEV)
        );
    }

    fn arch_rootfs(vfs: &mut Vfs) {
        vfs.mkdir("/mnt", Mode::new(0o755)).ok();
        let rootfs = Tmpfs::new();
        vfs.mount_fs("/mnt", &rootfs, "tmpfs", MountFlags::empty())
            .unwrap();
        for directory in ["usr", "usr/lib", "lib", "lib/systemd", "sbin", "etc"] {
            vfs.mkdir(&format!("/mnt/{directory}"), Mode::new(0o755))
                .unwrap();
        }
        vfs.create("/mnt/usr/lib/os-release", Mode::new(0o644))
            .unwrap();
        vfs.create("/mnt/lib/systemd/systemd", Mode::new(0o755))
            .unwrap();
        vfs.create("/mnt/etc/passwd", Mode::new(0o644)).unwrap();
        symlink_at(vfs, "/mnt/lib64", "usr/lib");
        symlink_at(vfs, "/mnt/sbin/init", "../lib/systemd/systemd");
    }

    #[test]
    fn chroot_resolves_arch_rootfs_links() {
        let mut vfs = root_vfs();
        arch_rootfs(&mut vfs);
        vfs.mkdir("/etc", Mode::new(0o755)).unwrap();
        vfs.create("/etc/passwd", Mode::new(0o644)).unwrap();

        assert_eq!(
            vfs.resolve_from_root("/mnt", "/", "/sbin/init").unwrap(),
            "/mnt/lib/systemd/systemd"
        );
        assert_eq!(
            vfs.resolve_from_root("/mnt", "/", "/lib64/os-release")
                .unwrap(),
            "/mnt/usr/lib/os-release"
        );
        assert_same_inode(
            &vfs.resolve_from_root_with("/mnt", "/", "/sbin/init", true)
                .unwrap()
                .0,
            &vfs.resolve("/mnt/lib/systemd/systemd").unwrap(),
        );
        assert_eq!(
            vfs.resolve("/sbin/init").err().unwrap(),
            KernelError::NotFound
        );
    }

    #[test]
    fn chroot_relative_cwd_and_dotdot_clamp() {
        let mut vfs = root_vfs();
        arch_rootfs(&mut vfs);

        assert_eq!(
            vfs.resolve_from_root("/mnt", "/sbin", "init").unwrap(),
            "/mnt/lib/systemd/systemd"
        );
        assert_eq!(
            vfs.resolve_from_root("/mnt", "sbin", "../lib").unwrap(),
            "/mnt/lib"
        );
        assert_eq!(
            vfs.resolve_from_root("/mnt", "/sbin", "../..").unwrap(),
            "/mnt"
        );
        assert_eq!(
            vfs.resolve_from_root("/mnt", "/sbin", "/../..").unwrap(),
            "/mnt"
        );
    }

    #[test]
    fn chroot_never_escapes_the_logical_root() {
        let mut vfs = root_vfs();
        arch_rootfs(&mut vfs);
        vfs.mkdir("/etc", Mode::new(0o755)).unwrap();
        vfs.create("/etc/passwd", Mode::new(0o644)).unwrap();
        symlink_at(&vfs, "/mnt/escape", "../../../etc/passwd");
        symlink_at(&vfs, "/mnt/abs", "/etc/passwd");
        symlink_at(&vfs, "/mnt/climb", "/../../etc/passwd");

        let inside = vfs.resolve("/mnt/etc/passwd").unwrap();
        let outside = vfs.resolve("/etc/passwd").unwrap();
        for path in ["/escape", "/abs", "/climb"] {
            let canonical = vfs.resolve_from_root("/mnt", "/", path).unwrap();
            assert_eq!(canonical, "/mnt/etc/passwd");
            assert_same_inode(
                &vfs.resolve_from_root_with("/mnt", "/", path, true)
                    .unwrap()
                    .0,
                &inside,
            );
        }
        assert!(!Arc::ptr_eq(&inside, &outside));
    }

    #[test]
    fn chroot_nofollow_keeps_the_final_link() {
        let mut vfs = root_vfs();
        arch_rootfs(&mut vfs);

        assert_eq!(
            vfs.resolve_from_root_nofollow("/mnt", "/", "/sbin/init")
                .unwrap(),
            "/mnt/sbin/init"
        );
        let (inode, canonical) = vfs
            .resolve_from_root_with("/mnt", "/", "/sbin/init", false)
            .unwrap();
        assert_eq!(canonical, "/mnt/sbin/init");
        assert_eq!(inode.file_type(), FileType::Symlink);
    }

    #[test]
    fn vfs_crosses_nested_mounts_through_symlinks() {
        let base = Tmpfs::new();
        let srv = Tmpfs::new();
        let inner = Tmpfs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/", &base, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.mount_fs("/srv", &srv, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.mount_fs("/srv/inner", &inner, "tmpfs", MountFlags::empty())
            .unwrap();
        vfs.create("/srv/data", Mode::new(0o644)).unwrap();
        vfs.create("/srv/inner/x", Mode::new(0o644)).unwrap();
        symlink_at(&vfs, "/jump", "/srv/data");
        symlink_at(&vfs, "/deep", "/srv/inner/x");

        assert_same_inode(
            &vfs.resolve("/jump").unwrap(),
            &vfs.resolve("/srv/data").unwrap(),
        );
        assert_same_inode(
            &vfs.resolve("/deep").unwrap(),
            &vfs.resolve("/srv/inner/x").unwrap(),
        );
        assert_eq!(
            vfs.resolve_from_root("/", "/", "/jump").unwrap(),
            "/srv/data"
        );
        assert_eq!(
            vfs.resolve_from_root("/", "/", "/deep").unwrap(),
            "/srv/inner/x"
        );
    }

    #[test]
    fn file_symlink_traversal_is_enotdir() {
        let vfs = root_vfs();
        vfs.create("/file", Mode::new(0o644)).unwrap();
        symlink_at(&vfs, "/link", "file");

        assert_eq!(
            vfs.resolve("/link/..").err().unwrap(),
            KernelError::Abi(Errno::ENOTDIR)
        );
        assert_eq!(
            vfs.resolve("/file/.").err().unwrap(),
            KernelError::Abi(Errno::ENOTDIR)
        );
    }
}
