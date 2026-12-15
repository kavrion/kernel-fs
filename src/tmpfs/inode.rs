//! `Inode` implementation for tmpfs nodes.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use kernel_abi::Errno;
use kernel_abi::flags::xattr;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};

use crate::path;
use crate::vfs::{
    CacheId, DirEntry, FileType, Inode, InodeRef, S_IFBLK, S_IFCHR, S_IFIFO, S_IFMT, S_IFREG,
    S_IFSOCK, notify_modified,
};

use super::node::{NodeData, TmpInode};
use super::{TMPFS_MAX_FILE_SIZE, TMPFS_XATTR_BUDGET};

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

/// Decode a Linux `dev_t` into `(major, minor)`.
fn decode_dev(dev: u64) -> (u32, u32) {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    (major as u32, minor as u32)
}

/// Deterministic xorshift fill for `/dev/random` and `/dev/urandom` nodes
/// created in tmpfs namespaces (same non-blocking software fallback used by
/// devtmpfs fixed nodes).
fn fill_pseudo_random(buf: &mut [u8]) {
    use core::sync::atomic::{AtomicU64, Ordering};
    static STATE: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);
    let mut state = STATE.load(Ordering::Relaxed);
    for chunk in buf.chunks_mut(8) {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let bytes = state.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
    STATE.store(state, Ordering::Relaxed);
}

fn device_read(mode: u32, dev: u64, buf: &mut [u8]) -> KernelResult<usize> {
    if mode & S_IFMT != S_IFCHR {
        return Err(KernelError::Abi(Errno::ENXIO));
    }
    match decode_dev(dev) {
        (1, 3) => Ok(0),
        (1, 5) | (1, 7) => {
            buf.fill(0);
            Ok(buf.len())
        }
        (1, 8) | (1, 9) => {
            fill_pseudo_random(buf);
            Ok(buf.len())
        }
        _ => Err(KernelError::Abi(Errno::ENXIO)),
    }
}

fn device_write(mode: u32, dev: u64, data: &[u8]) -> KernelResult<usize> {
    if mode & S_IFMT != S_IFCHR {
        return Err(KernelError::Abi(Errno::ENXIO));
    }
    match decode_dev(dev) {
        (1, 3) | (1, 5) | (1, 8) | (1, 9) => Ok(data.len()),
        (1, 7) => Err(KernelError::Abi(Errno::ENOSPC)),
        _ => Err(KernelError::Abi(Errno::ENXIO)),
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
            NodeData::Dir(_) | NodeData::Fifo | NodeData::Socket | NodeData::Device(_) => 0,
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
        !matches!(&*self.data.lock(), NodeData::Device(_))
    }

    fn rdev(&self) -> u64 {
        match &*self.data.lock() {
            NodeData::Device(dev) => *dev,
            _ => 0,
        }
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
        let child = self.make_child(FileType::File, mode.get(), NodeData::File(Vec::new()))?;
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
        let child =
            self.make_child(FileType::Dir, mode.get(), NodeData::Dir(Default::default()))?;
        let inode: InodeRef = child.clone();
        children.insert(String::from(name), inode);
        Ok(child)
    }

    fn mknod(&self, name: &str, mode: Mode, dev: u64) -> KernelResult<InodeRef> {
        path::validate_name(name)?;
        // The type selects the payload; permissions are kept alongside the
        // type bits already carried by `mode`.
        let (kind, data) = match mode.get() & S_IFMT {
            S_IFREG => (FileType::File, NodeData::File(Vec::new())),
            S_IFIFO => (FileType::Fifo, NodeData::Fifo),
            S_IFSOCK => (FileType::Socket, NodeData::Socket),
            S_IFCHR => (FileType::CharDevice, NodeData::Device(dev)),
            S_IFBLK => (FileType::BlockDevice, NodeData::Device(dev)),
            _ => return Err(KernelError::InvalidArgument),
        };
        let mut data_lock = self.data.lock();
        let NodeData::Dir(children) = &mut *data_lock else {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        };
        if children.contains_key(name) {
            return Err(KernelError::AlreadyExists);
        }
        let child = self.make_child(kind, mode.get(), data)?;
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
        let (child_id, removed) = {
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
            let removed = children.remove(name);
            (id, removed)
        };
        drop(removed);
        notify_modified(child_id);
        Ok(())
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        if let NodeData::Device(dev) = *self.data.lock() {
            return device_read(self.mode().get(), dev, buf);
        }
        let data = self.data.lock();
        let bytes = match &*data {
            NodeData::File(bytes) => bytes.as_slice(),
            NodeData::Symlink(target) => target.as_bytes(),
            NodeData::Dir(_) => return Err(KernelError::Abi(Errno::EISDIR)),
            // A FIFO is only read through the descriptor layer, which keeps
            // the Pipe shared between opens of the same inode.
            NodeData::Fifo => return Err(KernelError::Abi(Errno::ENXIO)),
            NodeData::Socket => return Err(KernelError::Abi(Errno::ENXIO)),
            NodeData::Device(_) => return Err(KernelError::Abi(Errno::ENXIO)),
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
        if let NodeData::Device(dev) = *self.data.lock() {
            return device_write(self.mode().get(), dev, data);
        }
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
                    let end_len =
                        usize::try_from(end).map_err(|_| KernelError::Abi(Errno::EFBIG))?;
                    let start =
                        usize::try_from(offset).map_err(|_| KernelError::Abi(Errno::EFBIG))?;
                    let old_len = bytes.len();
                    if end_len > old_len {
                        let growth = (end_len - old_len) as u64;
                        self.account.reserve(growth)?;
                        if bytes.try_reserve(end_len - old_len).is_err() {
                            self.account.release(growth);
                            return Err(KernelError::NoMemory);
                        }
                        bytes.resize(end_len, 0);
                    }
                    bytes[start..end_len].copy_from_slice(data);
                }
                // FIFO I/O is resolved in the descriptor Pipe; a direct write
                // to the inode has no endpoint to write to.
                NodeData::Fifo | NodeData::Socket => {
                    return Err(KernelError::Abi(Errno::ENXIO));
                }
                NodeData::Dir(_) | NodeData::Symlink(_) => {
                    return Err(KernelError::Abi(Errno::EINVAL));
                }
                NodeData::Device(_) => return Err(KernelError::Abi(Errno::ENXIO)),
            }
        }
        notify_modified((self.fs_id, self.ino.get()));
        Ok(data.len())
    }

    fn truncate(&self, size: u64) -> KernelResult<()> {
        if size > TMPFS_MAX_FILE_SIZE {
            return Err(KernelError::Abi(Errno::EFBIG));
        }
        let new_len = usize::try_from(size).map_err(|_| KernelError::Abi(Errno::EFBIG))?;
        {
            let mut node = self.data.lock();
            let NodeData::File(bytes) = &mut *node else {
                return Err(KernelError::Abi(Errno::EINVAL));
            };
            let old_len = bytes.len();
            if new_len > old_len {
                let growth = (new_len - old_len) as u64;
                self.account.reserve(growth)?;
                if bytes.try_reserve(new_len - old_len).is_err() {
                    self.account.release(growth);
                    return Err(KernelError::NoMemory);
                }
                bytes.resize(new_len, 0);
            } else if new_len < old_len {
                bytes.truncate(new_len);
                self.account.release((old_len - new_len) as u64);
            }
        }
        notify_modified((self.fs_id, self.ino.get()));
        Ok(())
    }

    fn fallocate(&self, offset: u64, len: u64) -> KernelResult<()> {
        if self.mode().get() & S_IFMT != S_IFREG {
            return Err(KernelError::Abi(Errno::EINVAL));
        }
        let end = offset
            .checked_add(len)
            .ok_or(KernelError::Abi(Errno::EFBIG))?;
        if end > i64::MAX as u64 || end > TMPFS_MAX_FILE_SIZE {
            return Err(KernelError::Abi(Errno::EFBIG));
        }
        if end > self.size() {
            self.truncate(end)?;
        }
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
        )?;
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
