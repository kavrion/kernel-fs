//! In-memory tmpfs.
//!
//! Each node owns a small [`SpinLock`] over its payload, so concurrent readers
//! and writers of different nodes do not contend. Directory children are kept
//! in a `BTreeMap`, which also gives deterministic `readdir` order.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::Errno;
use kernel_abi::flags::xattr;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::path;
use crate::vfs::{
    CacheId, DirEntry, FileSystem, FileType, Inode, InodeRef, S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO,
    S_IFMT, S_IFREG, S_IFSOCK, StatFs, next_fs_id, notify_modified,
};

/// Page/block size reported by `statfs`.
pub const TMPFS_BLOCK_SIZE: u32 = 4096;
/// Hard per-file cap for the current in-memory implementation (64 MiB).
pub const TMPFS_MAX_FILE_SIZE: u64 = 64 * 1024 * 1024;
/// Per-inode budget shared by the values of all extended attributes (64 KiB).
pub const TMPFS_XATTR_BUDGET: usize = 64 * 1024;
/// Initial inode number; inode 0 is reserved, inode 1 is the root.
const ROOT_INO: u64 = 1;
const FIRST_FREE_INO: u64 = 2;

/// Validate an extended-attribute name.
///
/// Only the `user.*` namespace is stored. The reserved `trusted.*`,
/// `security.*` and `system.*` namespaces (and unknown prefixes) are rejected
/// with `EOPNOTSUPP`, as is a driver that does not implement xattrs at all.
fn validate_xattr_name(name: &str) -> KernelResult<()> {
    if name.is_empty() || name.as_bytes().contains(&0) {
        return Err(KernelError::InvalidArgument);
    }
    if name.len() > xattr::NAME_MAX {
        return Err(KernelError::Abi(Errno::ERANGE));
    }
    match name.strip_prefix("user.") {
        Some(suffix) if !suffix.is_empty() => Ok(()),
        Some(_) => Err(KernelError::InvalidArgument),
        None => Err(KernelError::Abi(Errno::EOPNOTSUPP)),
    }
}

enum NodeData {
    File(Vec<u8>),
    Dir(BTreeMap<String, InodeRef>),
    Symlink(String),
    /// FIFO con nombre. El buffer y los extremos viven en la capa de
    /// descriptores (`kernel/src/fd/fifo.rs`), no en el inodo.
    Fifo,
}

#[derive(Clone, Copy)]
struct FileMeta {
    mode: Mode,
    uid: u32,
    gid: u32,
    nlink: u32,
    atime: Timespec,
    mtime: Timespec,
    ctime: Timespec,
}

impl FileMeta {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            uid: 0,
            gid: 0,
            nlink: 1,
            atime: Timespec::ZERO,
            mtime: Timespec::ZERO,
            ctime: Timespec::ZERO,
        }
    }
}

struct TmpInode {
    fs_id: u64,
    ino: Ino,
    parent: AtomicU64,
    meta: SpinLock<FileMeta>,
    ino_seq: Arc<AtomicU64>,
    data: SpinLock<NodeData>,
    /// Extended attributes live outside [`NodeData`] so truncating, writing or
    /// chmod-ing a node never touches them, and hard links share them because
    /// every link points at the same `Arc<TmpInode>`.
    xattrs: SpinLock<BTreeMap<String, Arc<[u8]>>>,
}

impl TmpInode {
    fn new(
        fs_id: u64,
        ino: Ino,
        parent: Ino,
        mode: Mode,
        data: NodeData,
        ino_seq: Arc<AtomicU64>,
    ) -> Self {
        Self {
            fs_id,
            ino,
            parent: AtomicU64::new(parent.get()),
            meta: SpinLock::new(FileMeta::new(mode)),
            ino_seq,
            data: SpinLock::new(data),
            xattrs: SpinLock::new(BTreeMap::new()),
        }
    }

    fn allocate_ino(&self) -> Ino {
        Ino::new(self.ino_seq.fetch_add(1, Ordering::Relaxed))
    }

    fn make_child(&self, kind: FileType, permissions: u32, data: NodeData) -> Arc<Self> {
        let mode = Mode::new(kind.to_mode() | (permissions & 0o7777));
        Arc::new(Self::new(
            self.fs_id,
            self.allocate_ino(),
            self.ino,
            mode,
            data,
            Arc::clone(&self.ino_seq),
        ))
    }

    fn meta(&self) -> FileMeta {
        *self.meta.lock()
    }
}

impl Inode for TmpInode {
    fn ino(&self) -> Ino {
        self.ino
    }

    fn mode(&self) -> Mode {
        self.meta().mode
    }

    fn size(&self) -> u64 {
        match &*self.data.lock() {
            NodeData::File(bytes) => bytes.len() as u64,
            NodeData::Dir(_) | NodeData::Fifo => 0,
            NodeData::Symlink(target) => target.len() as u64,
        }
    }

    fn uid(&self) -> u32 {
        self.meta().uid
    }

    fn gid(&self) -> u32 {
        self.meta().gid
    }

    fn nlink(&self) -> u32 {
        self.meta().nlink
    }

    fn atime(&self) -> Timespec {
        self.meta().atime
    }

    fn mtime(&self) -> Timespec {
        self.meta().mtime
    }

    fn ctime(&self) -> Timespec {
        self.meta().ctime
    }

    fn cache_id(&self) -> Option<CacheId> {
        Some((self.fs_id, self.ino.get()))
    }

    fn shared_writable(&self) -> bool {
        true
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        if name.is_empty() || name == "." || name == ".." {
            return Err(KernelError::InvalidArgument);
        }
        let data = self.data.lock();
        let NodeData::Dir(children) = &*data else {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        };
        children.get(name).cloned().ok_or(KernelError::NotFound)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        let data = self.data.lock();
        let NodeData::Dir(children) = &*data else {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        };
        let mut entries = Vec::with_capacity(children.len() + 2);
        entries.push(DirEntry::new(String::from("."), self.ino, FileType::Dir));
        entries.push(DirEntry::new(
            String::from(".."),
            Ino::new(self.parent.load(Ordering::Relaxed)),
            FileType::Dir,
        ));
        for (name, node) in children {
            entries.push(DirEntry::new(name.clone(), node.ino(), node.file_type()));
        }
        Ok(entries)
    }

    fn create(&self, name: &str, mode: Mode) -> KernelResult<InodeRef> {
        path::validate_name(name)?;
        let mut data = self.data.lock();
        let NodeData::Dir(children) = &mut *data else {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        };
        if children.contains_key(name) {
            return Err(KernelError::AlreadyExists);
        }
        let child = self.make_child(FileType::File, mode.get(), NodeData::File(Vec::new()));
        let inode: InodeRef = child.clone();
        children.insert(String::from(name), inode);
        Ok(child)
    }

    fn mkdir(&self, name: &str, mode: Mode) -> KernelResult<InodeRef> {
        path::validate_name(name)?;
        let mut data = self.data.lock();
        let NodeData::Dir(children) = &mut *data else {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        };
        if children.contains_key(name) {
            return Err(KernelError::AlreadyExists);
        }
        let child = self.make_child(FileType::Dir, mode.get(), NodeData::Dir(BTreeMap::new()));
        let inode: InodeRef = child.clone();
        children.insert(String::from(name), inode);
        Ok(child)
    }

    fn mknod(&self, name: &str, mode: Mode, _dev: u64) -> KernelResult<InodeRef> {
        path::validate_name(name)?;
        // El tipo decide el payload; los permisos se conservan junto a los
        // bits de tipo que ya llevaba `mode`.
        let (kind, data) = match mode.get() & S_IFMT {
            S_IFREG => (FileType::File, NodeData::File(Vec::new())),
            S_IFIFO => (FileType::Fifo, NodeData::Fifo),
            // Los nodos de dispositivo y los sockets quedan para una fase
            // posterior; no se crean nodos a medias.
            S_IFCHR | S_IFBLK | S_IFSOCK => return Err(KernelError::Abi(Errno::EOPNOTSUPP)),
            _ => return Err(KernelError::InvalidArgument),
        };
        let mut data_lock = self.data.lock();
        let NodeData::Dir(children) = &mut *data_lock else {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        };
        if children.contains_key(name) {
            return Err(KernelError::AlreadyExists);
        }
        let child = self.make_child(kind, mode.get(), data);
        let inode: InodeRef = child.clone();
        children.insert(String::from(name), inode);
        Ok(child)
    }

    fn unlink(&self, name: &str) -> KernelResult<()> {
        path::validate_name(name)?;
        let node = {
            let mut data = self.data.lock();
            let NodeData::Dir(children) = &mut *data else {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            };
            let is_dir = match children.get(name) {
                Some(node) => node.file_type().is_dir(),
                None => return Err(KernelError::NotFound),
            };
            if is_dir {
                return Err(KernelError::Abi(Errno::EISDIR));
            }
            children.remove(name).ok_or(KernelError::NotFound)?
        };
        let child_id = node.cache_id().unwrap_or((0, 0));
        node.drop_link()?;
        notify_modified(child_id);
        Ok(())
    }

    fn rmdir(&self, name: &str) -> KernelResult<()> {
        path::validate_name(name)?;
        let child_id = {
            let mut data = self.data.lock();
            let NodeData::Dir(children) = &mut *data else {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            };
            let node = children.get(name).ok_or(KernelError::NotFound)?;
            if !node.file_type().is_dir() {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
            if node.readdir()?.len() > 2 {
                return Err(KernelError::Abi(Errno::ENOTEMPTY));
            }
            let id = node.cache_id().unwrap_or((0, 0));
            children.remove(name);
            id
        };
        notify_modified(child_id);
        Ok(())
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        let data = self.data.lock();
        let bytes = match &*data {
            NodeData::File(bytes) => bytes.as_slice(),
            NodeData::Symlink(target) => target.as_bytes(),
            NodeData::Dir(_) => return Err(KernelError::Abi(Errno::EISDIR)),
            // Una FIFO solo se lee a través de la capa de descriptores, que
            // mantiene el Pipe compartido entre las aperturas del mismo inodo.
            NodeData::Fifo => return Err(KernelError::Abi(Errno::ENXIO)),
        };
        if offset >= bytes.len() as u64 {
            return Ok(0);
        }
        let start = offset as usize;
        let count = core::cmp::min(buf.len(), bytes.len() - start);
        buf[..count].copy_from_slice(&bytes[start..start + count]);
        Ok(count)
    }

    fn write(&self, offset: u64, data: &[u8]) -> KernelResult<usize> {
        {
            let mut node = self.data.lock();
            match &mut *node {
                NodeData::File(bytes) => {
                    let end = offset
                        .checked_add(data.len() as u64)
                        .ok_or(KernelError::InvalidArgument)?;
                    if end > TMPFS_MAX_FILE_SIZE {
                        return Err(KernelError::Abi(Errno::EFBIG));
                    }
                    let end = end as usize;
                    if end > bytes.len() {
                        bytes
                            .try_reserve(end - bytes.len())
                            .map_err(|_| KernelError::NoMemory)?;
                        bytes.resize(end, 0);
                    }
                    bytes[offset as usize..end].copy_from_slice(data);
                }
                // El I/O de una FIFO se resuelve en el Pipe del descriptor;
                // un write directo al inodo no tiene extremo al que escribir.
                NodeData::Fifo => return Err(KernelError::Abi(Errno::ENXIO)),
                NodeData::Dir(_) | NodeData::Symlink(_) => {
                    return Err(KernelError::Abi(Errno::EINVAL));
                }
            }
        }
        notify_modified((self.fs_id, self.ino.get()));
        Ok(data.len())
    }

    fn truncate(&self, size: u64) -> KernelResult<()> {
        if size > TMPFS_MAX_FILE_SIZE {
            return Err(KernelError::Abi(Errno::EFBIG));
        }
        {
            let mut node = self.data.lock();
            let NodeData::File(bytes) = &mut *node else {
                return Err(KernelError::Abi(Errno::EINVAL));
            };
            let size = size as usize;
            if size > bytes.len() {
                bytes
                    .try_reserve(size - bytes.len())
                    .map_err(|_| KernelError::NoMemory)?;
            }
            bytes.resize(size, 0);
        }
        notify_modified((self.fs_id, self.ino.get()));
        Ok(())
    }

    fn symlink(&self, name: &str, target: &str) -> KernelResult<InodeRef> {
        path::validate_name(name)?;
        if target.is_empty() || target.len() > path::MAX_PATH_LEN || target.as_bytes().contains(&0)
        {
            return Err(KernelError::InvalidArgument);
        }
        let mut data = self.data.lock();
        let NodeData::Dir(children) = &mut *data else {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        };
        if children.contains_key(name) {
            return Err(KernelError::AlreadyExists);
        }
        let child = self.make_child(
            FileType::Symlink,
            0o777,
            NodeData::Symlink(String::from(target)),
        );
        let inode: InodeRef = child.clone();
        children.insert(String::from(name), inode);
        Ok(child)
    }

    fn hard_link(&self, name: &str, target: &InodeRef) -> KernelResult<()> {
        path::validate_name(name)?;
        if target.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::EPERM));
        }
        {
            let mut data = self.data.lock();
            let NodeData::Dir(children) = &mut *data else {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            };
            if children.contains_key(name) {
                return Err(KernelError::AlreadyExists);
            }
            children.insert(String::from(name), Arc::clone(target));
        }
        if let Err(error) = target.add_link() {
            let mut data = self.data.lock();
            if let NodeData::Dir(children) = &mut *data {
                children.remove(name);
            }
            return Err(error);
        }
        Ok(())
    }

    fn take_child(&self, name: &str) -> KernelResult<InodeRef> {
        path::validate_name(name)?;
        let mut data = self.data.lock();
        let NodeData::Dir(children) = &mut *data else {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        };
        children.remove(name).ok_or(KernelError::NotFound)
    }

    fn put_child(&self, name: &str, inode: InodeRef) -> KernelResult<()> {
        path::validate_name(name)?;
        let mut data = self.data.lock();
        let NodeData::Dir(children) = &mut *data else {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        };
        if children.contains_key(name) {
            return Err(KernelError::AlreadyExists);
        }
        children.insert(String::from(name), inode);
        Ok(())
    }

    fn set_parent(&self, parent: Ino) -> KernelResult<()> {
        self.parent.store(parent.get(), Ordering::Relaxed);
        Ok(())
    }

    fn add_link(&self) -> KernelResult<()> {
        let mut meta = self.meta.lock();
        meta.nlink = meta.nlink.checked_add(1).ok_or(KernelError::NoMemory)?;
        Ok(())
    }

    fn drop_link(&self) -> KernelResult<()> {
        let mut meta = self.meta.lock();
        if meta.nlink > 0 {
            meta.nlink -= 1;
        }
        Ok(())
    }

    fn set_mode(&self, mode: Mode) -> KernelResult<()> {
        let mut meta = self.meta.lock();
        meta.mode = Mode::new((meta.mode.get() & S_IFMT) | (mode.get() & 0o7777));
        meta.ctime = meta.mtime;
        Ok(())
    }

    fn set_owner(&self, uid: u32, gid: u32) -> KernelResult<()> {
        let mut meta = self.meta.lock();
        meta.uid = uid;
        meta.gid = gid;
        meta.ctime = meta.mtime;
        Ok(())
    }

    fn set_times(&self, atime: Option<Timespec>, mtime: Option<Timespec>) -> KernelResult<()> {
        let mut meta = self.meta.lock();
        if let Some(atime) = atime {
            meta.atime = atime;
        }
        if let Some(mtime) = mtime {
            meta.mtime = mtime;
            meta.ctime = mtime;
        }
        Ok(())
    }

    fn get_xattr(&self, name: &str) -> KernelResult<Arc<[u8]>> {
        validate_xattr_name(name)?;
        let xattrs = self.xattrs.lock();
        xattrs
            .get(name)
            .cloned()
            .ok_or(KernelError::Abi(Errno::ENODATA))
    }

    fn set_xattr(&self, name: &str, value: &[u8], flags: u32) -> KernelResult<()> {
        validate_xattr_name(name)?;
        let known = xattr::CREATE | xattr::REPLACE;
        if flags & !known != 0 || flags == known {
            return Err(KernelError::InvalidArgument);
        }
        if value.len() > xattr::SIZE_MAX {
            return Err(KernelError::Abi(Errno::E2BIG));
        }

        let mut xattrs = self.xattrs.lock();
        let exists = xattrs.contains_key(name);
        if exists && flags & xattr::CREATE != 0 {
            return Err(KernelError::AlreadyExists);
        }
        if !exists && flags & xattr::REPLACE != 0 {
            return Err(KernelError::Abi(Errno::ENODATA));
        }

        // Keep one inode from pinning unbounded memory: the sum of all stored
        // values (the replaced one excluded) must fit the per-inode budget.
        let mut total = value.len();
        for (key, stored) in xattrs.iter() {
            if key.as_str() != name {
                total = total
                    .checked_add(stored.len())
                    .ok_or(KernelError::Abi(Errno::E2BIG))?;
            }
        }
        if total > TMPFS_XATTR_BUDGET {
            return Err(KernelError::Abi(Errno::ENOSPC));
        }

        xattrs.insert(String::from(name), Arc::from(value));
        Ok(())
    }

    fn list_xattrs(&self) -> KernelResult<Vec<String>> {
        let xattrs = self.xattrs.lock();
        let mut names = Vec::with_capacity(xattrs.len());
        for name in xattrs.keys() {
            names.push(name.clone());
        }
        Ok(names)
    }

    fn remove_xattr(&self, name: &str) -> KernelResult<()> {
        validate_xattr_name(name)?;
        let mut xattrs = self.xattrs.lock();
        xattrs
            .remove(name)
            .map(|_| ())
            .ok_or(KernelError::Abi(Errno::ENODATA))
    }
}

/// A tmpfs instance. Cloning shares the same tree.
#[derive(Clone)]
pub struct Tmpfs {
    fs_id: u64,
    root: Arc<TmpInode>,
    ino_seq: Arc<AtomicU64>,
}

impl Tmpfs {
    pub fn new() -> Self {
        let fs_id = next_fs_id();
        let ino_seq = Arc::new(AtomicU64::new(FIRST_FREE_INO));
        let root = Arc::new(TmpInode::new(
            fs_id,
            Ino::new(ROOT_INO),
            Ino::new(ROOT_INO),
            Mode::new(S_IFDIR | 0o755),
            NodeData::Dir(BTreeMap::new()),
            Arc::clone(&ino_seq),
        ));
        Self {
            fs_id,
            root,
            ino_seq,
        }
    }

    /// Root inode of this instance.
    pub fn root(&self) -> InodeRef {
        self.root.clone()
    }

    /// Filesystem instance identifier used in inode cache keys.
    pub fn fs_id(&self) -> u64 {
        self.fs_id
    }

    /// Number of inodes allocated so far, including the root.
    pub fn inode_count(&self) -> u64 {
        self.ino_seq.load(Ordering::Relaxed) - ROOT_INO
    }
}

impl Default for Tmpfs {
    fn default() -> Self {
        Self::new()
    }
}

impl FileSystem for Tmpfs {
    fn name(&self) -> &'static str {
        "tmpfs"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Ok(self.root())
    }

    fn statfs(&self) -> KernelResult<StatFs> {
        let files = self.inode_count();
        Ok(StatFs {
            block_size: TMPFS_BLOCK_SIZE,
            blocks: 0,
            blocks_free: 0,
            blocks_available: 0,
            files,
            files_free: 0,
            name_len: path::MAX_NAME_LEN as u32,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::{
        File, HookReset, InodeFile, S_IFBLK, S_IFCHR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK,
        TEST_HOOK_LOCK, set_modify_hook,
    };
    use kernel_abi::flags::OpenFlags;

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

        // El I/O directo al inodo FIFO pertenece a la capa de descriptores.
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

        for kind in [S_IFCHR, S_IFBLK, S_IFSOCK] {
            assert_eq!(
                root.mknod("device", Mode::new(kind | 0o600), 0)
                    .err()
                    .unwrap(),
                KernelError::Abi(Errno::EOPNOTSUPP),
                "type {kind:o}"
            );
        }
        for kind in [0, S_IFDIR, S_IFLNK] {
            assert_eq!(
                root.mknod("bad", Mode::new(kind | 0o600), 0).err().unwrap(),
                KernelError::InvalidArgument,
                "type {kind:o}"
            );
        }
        assert_eq!(root.lookup("device").err(), Some(KernelError::NotFound));
        assert_eq!(root.lookup("bad").err(), Some(KernelError::NotFound));

        // Sólo se puede crear dentro de un directorio.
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

        // An empty value is a valid attribute.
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

        // CREATE succeeds for a missing attribute and REPLACE for an existing
        // one.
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

        // chmod, write and truncate must not drop attributes.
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

        // Replacing the only attribute with a smaller value fits again.
        values
            .set_xattr("user.big", b"tiny", xattr::REPLACE)
            .unwrap();
        values.set_xattr("user.extra", b"x", 0).unwrap();
    }
}
