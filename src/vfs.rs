//! Virtual filesystem objects and the mount registry.
//!
//! This phase is synchronous and allocation-based: a path is normalized,
//! matched against the longest mount-point prefix and walked one component at
//! a time. Page cache, dentry cache and locking are deliberately out of scope
//! here.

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

use crate::mount::{MountFlags, MountPoint};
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

    /// Attach a mount point. Targets are normalized and must be unique.
    pub fn mount(&mut self, mount: MountPoint) -> KernelResult<()> {
        if self
            .mounts
            .iter()
            .any(|existing| existing.target() == mount.target())
        {
            return Err(KernelError::AlreadyExists);
        }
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
        self.mounts.remove(index);
        Ok(())
    }

    /// Resolve an absolute path.
    pub fn resolve(&self, path: &str) -> KernelResult<InodeRef> {
        let normalized = self.absolute(path)?;
        self.resolve_absolute(&normalized)
    }

    /// Resolve a path relative to `cwd`.
    pub fn resolve_relative(&self, cwd: &str, path: &str) -> KernelResult<InodeRef> {
        let absolute = path::resolve_at(cwd, path)?;
        self.resolve_absolute(&absolute)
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
        let normalized = self.absolute(path)?;
        let mount = self.find_mount(&normalized).ok_or(KernelError::NotFound)?;
        if mount.flags().contains(MountFlags::RDONLY) && (flags.bits() & 0o3) != 0 {
            return Err(KernelError::Abi(Errno::EROFS));
        }
        let inode = walk(mount, &normalized)?;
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
        let mount = self.find_mount(path).ok_or(KernelError::NotFound)?;
        walk(mount, path)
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

/// Walk `path` inside a mount snapshot returned by [`Vfs::mount_snapshot`].
///
/// No global VFS lock is required: the mount owns its root inode and target.
pub fn walk_mount(mount: &MountPoint, path: &str) -> KernelResult<InodeRef> {
    walk(mount, path)
}

fn walk(mount: &MountPoint, path: &str) -> KernelResult<InodeRef> {
    let target = mount.target();
    let relative = if path == target {
        ""
    } else if let Some(rest) = path.strip_prefix(target) {
        rest
    } else {
        return Err(KernelError::Abi(Errno::EXDEV));
    };

    let mut node = Arc::clone(mount.root());
    for component in relative.split('/') {
        if component.is_empty() {
            continue;
        }
        node = node.lookup(component)?;
    }
    Ok(node)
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
}
