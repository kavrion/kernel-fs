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
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::path;
use crate::vfs::{
    CacheId, DirEntry, FileSystem, FileType, Inode, InodeRef, S_IFDIR, StatFs, next_fs_id,
    notify_modified,
};

/// Page/block size reported by `statfs`.
pub const TMPFS_BLOCK_SIZE: u32 = 4096;
/// Hard per-file cap for the current in-memory implementation (64 MiB).
pub const TMPFS_MAX_FILE_SIZE: u64 = 64 * 1024 * 1024;
/// Initial inode number; inode 0 is reserved, inode 1 is the root.
const ROOT_INO: u64 = 1;
const FIRST_FREE_INO: u64 = 2;

enum NodeData {
    File(Vec<u8>),
    Dir(BTreeMap<String, Arc<TmpInode>>),
}

struct TmpInode {
    fs_id: u64,
    ino: Ino,
    parent: Ino,
    mode: Mode,
    ino_seq: Arc<AtomicU64>,
    data: SpinLock<NodeData>,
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
            parent,
            mode,
            ino_seq,
            data: SpinLock::new(data),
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
}

impl Inode for TmpInode {
    fn ino(&self) -> Ino {
        self.ino
    }

    fn mode(&self) -> Mode {
        self.mode
    }

    fn size(&self) -> u64 {
        match &*self.data.lock() {
            NodeData::File(bytes) => bytes.len() as u64,
            NodeData::Dir(_) => 0,
        }
    }

    fn cache_id(&self) -> Option<CacheId> {
        Some((self.fs_id, self.ino.get()))
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        if name.is_empty() || name == "." || name == ".." {
            return Err(KernelError::InvalidArgument);
        }
        let data = self.data.lock();
        let NodeData::Dir(children) = &*data else {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        };
        children
            .get(name)
            .map(|node| Arc::clone(node) as InodeRef)
            .ok_or(KernelError::NotFound)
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
            self.parent,
            FileType::Dir,
        ));
        for (name, node) in children {
            entries.push(DirEntry::new(
                name.clone(),
                node.ino,
                FileType::from_mode(node.mode),
            ));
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
        children.insert(String::from(name), Arc::clone(&child));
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
        children.insert(String::from(name), Arc::clone(&child));
        Ok(child)
    }

    fn unlink(&self, name: &str) -> KernelResult<()> {
        path::validate_name(name)?;
        let child_id = {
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
            let node = children.remove(name).ok_or(KernelError::NotFound)?;
            (node.fs_id, node.ino.get())
        };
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
            let id = {
                let node = children.get(name).ok_or(KernelError::NotFound)?;
                if !node.file_type().is_dir() {
                    return Err(KernelError::Abi(Errno::ENOTDIR));
                }
                let empty = match &*node.data.lock() {
                    NodeData::Dir(grandchildren) => grandchildren.is_empty(),
                    NodeData::File(_) => false,
                };
                if !empty {
                    return Err(KernelError::Abi(Errno::ENOTEMPTY));
                }
                (node.fs_id, node.ino.get())
            };
            children.remove(name);
            id
        };
        notify_modified(child_id);
        Ok(())
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        let data = self.data.lock();
        let NodeData::File(bytes) = &*data else {
            return Err(KernelError::Abi(Errno::EISDIR));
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
            let NodeData::File(bytes) = &mut *node else {
                return Err(KernelError::Abi(Errno::EISDIR));
            };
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
                return Err(KernelError::Abi(Errno::EISDIR));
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
        File, HookReset, InodeFile, S_IFMT, S_IFREG, TEST_HOOK_LOCK, set_modify_hook,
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
}
