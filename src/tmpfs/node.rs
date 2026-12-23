//! tmpfs node storage, metadata and shared size accounting.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::Errno;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::vfs::{DirEntry, FileType, InodeRef};

/// Initial inode number; inode 0 is reserved, inode 1 is the root.
pub(super) const ROOT_INO: u64 = 1;
pub(super) const FIRST_FREE_INO: u64 = 2;
/// Sentinel meaning "no total-size limit".
pub(super) const TMPFS_UNLIMITED: u64 = u64::MAX;

/// Shared byte and inode accounting for one tmpfs instance.
pub(super) struct TmpAccounting {
    used: AtomicU64,
    limit: AtomicU64,
    live_inodes: AtomicU64,
    inode_limit: AtomicU64,
}

impl TmpAccounting {
    pub(super) fn new(limit: u64, inode_limit: u64) -> Self {
        Self {
            used: AtomicU64::new(0),
            limit: AtomicU64::new(limit),
            // The root inode is created immediately after this accounting.
            live_inodes: AtomicU64::new(1),
            inode_limit: AtomicU64::new(inode_limit),
        }
    }

    /// Reserve one live inode, failing with `ENOSPC` at `nr_inodes=`.
    pub(super) fn reserve_inode(&self) -> KernelResult<()> {
        let limit = self.inode_limit.load(Ordering::Acquire);
        let mut live = self.live_inodes.load(Ordering::Relaxed);
        loop {
            let next = live.checked_add(1).ok_or(KernelError::Abi(Errno::ENOSPC))?;
            if limit != TMPFS_UNLIMITED && next > limit {
                return Err(KernelError::Abi(Errno::ENOSPC));
            }
            match self.live_inodes.compare_exchange_weak(
                live,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(()),
                Err(actual) => live = actual,
            }
        }
    }

    /// Release one live inode when its last reference drops.
    pub(super) fn release_inode(&self) {
        let mut live = self.live_inodes.load(Ordering::Relaxed);
        loop {
            let next = live.saturating_sub(1);
            match self.live_inodes.compare_exchange_weak(
                live,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(actual) => live = actual,
            }
        }
    }

    pub(super) fn set_inode_limit(&self, limit: u64) {
        self.inode_limit.store(limit, Ordering::Release);
    }

    pub(super) fn inode_limit(&self) -> Option<u64> {
        let limit = self.inode_limit.load(Ordering::Acquire);
        if limit == TMPFS_UNLIMITED {
            None
        } else {
            Some(limit)
        }
    }

    pub(super) fn live_inodes(&self) -> u64 {
        self.live_inodes.load(Ordering::Acquire)
    }

    /// Reserve `bytes` of growth, failing with `ENOSPC` when the `size=`
    /// limit would be exceeded.
    pub(super) fn reserve(&self, bytes: u64) -> KernelResult<()> {
        if bytes == 0 {
            return Ok(());
        }
        let limit = self.limit.load(Ordering::Acquire);
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let next = used
                .checked_add(bytes)
                .ok_or(KernelError::Abi(Errno::ENOSPC))?;
            if limit != TMPFS_UNLIMITED && next > limit {
                return Err(KernelError::Abi(Errno::ENOSPC));
            }
            match self
                .used
                .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => return Ok(()),
                Err(actual) => used = actual,
            }
        }
    }

    /// Release `bytes` after a shrink, failed write or inode drop.
    pub(super) fn release(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let next = used.saturating_sub(bytes);
            match self
                .used
                .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => return,
                Err(actual) => used = actual,
            }
        }
    }

    pub(super) fn set_limit(&self, limit: u64) {
        self.limit.store(limit, Ordering::Release);
    }

    pub(super) fn limit(&self) -> Option<u64> {
        let limit = self.limit.load(Ordering::Acquire);
        if limit == TMPFS_UNLIMITED {
            None
        } else {
            Some(limit)
        }
    }

    pub(super) fn used(&self) -> u64 {
        self.used.load(Ordering::Acquire)
    }
}

/// Regular-file payload: logical length plus page-sized chunks grown on
/// demand. Large writes never require one huge contiguous heap allocation.
pub(super) struct TmpFile {
    pages: BTreeMap<usize, Vec<u8>>,
    len: usize,
}

pub(super) const TMPFS_PAGE_SIZE: usize = 4096;

impl TmpFile {
    pub(super) const fn new() -> Self {
        Self {
            pages: BTreeMap::new(),
            len: 0,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn read_at(&self, offset: usize, buf: &mut [u8]) -> usize {
        if offset >= self.len || buf.is_empty() {
            return 0;
        }
        let count = buf.len().min(self.len - offset);
        let mut done = 0;
        while done < count {
            let position = offset + done;
            let index = position / TMPFS_PAGE_SIZE;
            let within = position % TMPFS_PAGE_SIZE;
            let chunk = (count - done).min(TMPFS_PAGE_SIZE - within);
            let dst = &mut buf[done..done + chunk];
            if let Some(page) = self.pages.get(&index) {
                dst.copy_from_slice(&page[within..within + chunk]);
            } else {
                dst.fill(0);
            }
            done += chunk;
        }
        count
    }

    pub(super) fn write_at(&mut self, offset: usize, data: &[u8]) -> KernelResult<()> {
        if data.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(data.len())
            .ok_or(KernelError::InvalidArgument)?;
        let first_page = offset / TMPFS_PAGE_SIZE;
        let last_page = (end - 1) / TMPFS_PAGE_SIZE;
        let mut missing: Vec<(usize, Vec<u8>)> = Vec::new();
        for index in first_page..=last_page {
            if self.pages.contains_key(&index) {
                continue;
            }
            missing.try_reserve(1).map_err(|_| KernelError::NoMemory)?;
            let mut page = Vec::new();
            page.try_reserve_exact(TMPFS_PAGE_SIZE)
                .map_err(|_| KernelError::NoMemory)?;
            page.resize(TMPFS_PAGE_SIZE, 0);
            missing.push((index, page));
        }
        for (index, page) in missing {
            self.pages.insert(index, page);
        }
        let mut done = 0;
        while done < data.len() {
            let position = offset + done;
            let index = position / TMPFS_PAGE_SIZE;
            let within = position % TMPFS_PAGE_SIZE;
            let chunk = (data.len() - done).min(TMPFS_PAGE_SIZE - within);
            let page = self.pages.get_mut(&index).ok_or(KernelError::NoMemory)?;
            page[within..within + chunk].copy_from_slice(&data[done..done + chunk]);
            done += chunk;
        }
        Ok(())
    }

    pub(super) fn set_len(&mut self, len: usize) {
        self.len = len;
    }

    /// Truncate the materialized backing to `len` bytes.
    pub(super) fn truncate_backing(&mut self, len: usize) {
        let boundary = len / TMPFS_PAGE_SIZE;
        let inside = len % TMPFS_PAGE_SIZE;
        if inside != 0
            && let Some(page) = self.pages.get_mut(&boundary)
        {
            page[inside..].fill(0);
        }
        let remove_from = if inside == 0 { boundary } else { boundary + 1 };
        self.pages.retain(|&index, _| index < remove_from);
    }
}

impl Default for TmpFile {
    fn default() -> Self {
        Self::new()
    }
}

pub(super) enum NodeData {
    File(TmpFile),
    Dir(BTreeMap<String, InodeRef>),
    Symlink(String),
    /// Named FIFO. The buffer and endpoints live in the descriptor layer
    /// (`kernel/src/fd/fifo.rs`), not in the inode.
    Fifo,
    /// Filesystem socket node created by `AF_UNIX` pathname `bind(2)`.
    ///
    /// The socket state lives in the `kernel-net` registry keyed by the bound
    /// address; the inode only materialises `S_IFSOCK` for `stat`/`chmod`/
    /// `unlink`.
    Socket,
    /// Character or block device node created by `mknod(2)`; the mode type
    /// bits say which kind and the payload carries the encoded `dev_t`.
    Device(u64),
}

#[derive(Clone, Copy)]
pub(super) struct FileMeta {
    pub(super) mode: Mode,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) nlink: u32,
    pub(super) atime: Timespec,
    pub(super) mtime: Timespec,
    pub(super) ctime: Timespec,
}

/// Convert a boot wall-clock epoch plus monotonic uptime to a `Timespec`.
///
/// Seconds saturate at zero (a corrupt/pre-RTC epoch never surfaces a
/// negative timestamp) and nanoseconds stay in `0..1_000_000_000`.
pub(super) fn wall_clock_timespec(epoch: i64, monotonic_nanos: u64) -> Timespec {
    let seconds = monotonic_nanos / 1_000_000_000;
    let nanos = (monotonic_nanos % 1_000_000_000) as i64;
    let secs = kernel_core::time::realtime_seconds(epoch, seconds).max(0);
    Timespec::new(secs, nanos)
}

/// Current wall-clock time from the kernel-core clock: boot epoch plus
/// monotonic uptime, with nanosecond resolution from the monotonic counter.
pub(super) fn now_timespec() -> Timespec {
    wall_clock_timespec(
        kernel_core::time::realtime_epoch(),
        kernel_core::arch::monotonic_nanos(),
    )
}

impl FileMeta {
    pub(super) fn new(mode: Mode) -> Self {
        let now = now_timespec();
        Self {
            mode,
            uid: 0,
            gid: 0,
            nlink: 1,
            atime: now,
            mtime: now,
            ctime: now,
        }
    }
}

pub(super) struct TmpInode {
    pub(super) fs_id: u64,
    pub(super) ino: Ino,
    pub(super) parent: AtomicU64,
    pub(super) meta: SpinLock<FileMeta>,
    pub(super) ino_seq: Arc<AtomicU64>,
    pub(super) data: SpinLock<NodeData>,
    /// Monotonic namespace version used to keep the readdir snapshot coherent.
    pub(super) generation: AtomicU64,
    /// Cached directory listing; cleared by [`Self::touch_modified`].
    pub(super) listing: SpinLock<Option<Arc<Vec<DirEntry>>>>,
    /// Extended attributes live outside [`NodeData`] so truncating, writing or
    /// chmod-ing a node never touches them, and hard links share them because
    /// every link points at the same `Arc<TmpInode>`.
    pub(super) xattrs: SpinLock<BTreeMap<String, Arc<[u8]>>>,
    pub(super) account: Arc<TmpAccounting>,
}

impl TmpInode {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        fs_id: u64,
        ino: Ino,
        parent: Ino,
        mode: Mode,
        data: NodeData,
        ino_seq: Arc<AtomicU64>,
        account: Arc<TmpAccounting>,
    ) -> Self {
        Self {
            fs_id,
            ino,
            parent: AtomicU64::new(parent.get()),
            meta: SpinLock::new(FileMeta::new(mode)),
            ino_seq,
            data: SpinLock::new(data),
            generation: AtomicU64::new(0),
            listing: SpinLock::new(None),
            xattrs: SpinLock::new(BTreeMap::new()),
            account,
        }
    }

    pub(super) fn allocate_ino(&self) -> Ino {
        Ino::new(self.ino_seq.fetch_add(1, Ordering::Relaxed))
    }

    pub(super) fn make_child(
        &self,
        kind: FileType,
        permissions: u32,
        data: NodeData,
    ) -> KernelResult<Arc<Self>> {
        self.account.reserve_inode()?;
        let mode = Mode::new(kind.to_mode() | (permissions & 0o7777));
        Ok(Arc::new(Self::new(
            self.fs_id,
            self.allocate_ino(),
            self.ino,
            mode,
            data,
            Arc::clone(&self.ino_seq),
            Arc::clone(&self.account),
        )))
    }

    pub(super) fn meta(&self) -> FileMeta {
        *self.meta.lock()
    }

    /// Build or reuse the immutable readdir snapshot of this directory.
    ///
    /// The snapshot is stored with the namespace generation captured before
    /// the children map is read, so a concurrent mutation cannot leave a stale
    /// listing cached. Non-directories report `ENOTDIR`.
    pub(super) fn readdir_snapshot(&self) -> KernelResult<Arc<Vec<DirEntry>>> {
        if let Some(listing) = self.listing.lock().clone() {
            return Ok(listing);
        }
        let generation = self.generation.load(Ordering::Acquire);
        let entries = {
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
            entries
        };
        let listing = Arc::new(entries);
        if self.generation.load(Ordering::Acquire) == generation {
            let mut cache = self.listing.lock();
            if self.generation.load(Ordering::Acquire) == generation {
                if let Some(existing) = cache.as_ref() {
                    return Ok(Arc::clone(existing));
                }
                *cache = Some(Arc::clone(&listing));
                return Ok(listing);
            }
        }
        Ok(listing)
    }

    /// Update `mtime`/`ctime` after modifying this inode or its entries.
    ///
    /// Directory namespace changes also bump the cached listing version so
    /// stale snapshots are never handed out after create/unlink/rename.
    pub(super) fn touch_modified(&self) {
        let now = now_timespec();
        {
            let mut meta = self.meta.lock();
            meta.mtime = now;
            meta.ctime = now;
        }
        self.generation.fetch_add(1, Ordering::AcqRel);
        *self.listing.lock() = None;
    }
}

impl Drop for TmpInode {
    fn drop(&mut self) {
        let bytes = match &*self.data.lock() {
            NodeData::File(file) => file.len() as u64,
            NodeData::Dir(_)
            | NodeData::Symlink(_)
            | NodeData::Fifo
            | NodeData::Socket
            | NodeData::Device(_) => 0,
        };
        if bytes > 0 {
            self.account.release(bytes);
        }
        self.account.release_inode();
    }
}

#[cfg(test)]
mod tests {
    use super::{TMPFS_PAGE_SIZE, TmpFile};

    #[test]
    fn large_writes_are_split_into_bounded_pages() {
        let mut file = TmpFile::new();
        let len = 2 * 1024 * 1024 + 123;
        file.set_len(len);
        let mut data = vec![0; len];
        for (index, byte) in data.iter_mut().enumerate() {
            *byte = (index % 251) as u8;
        }
        file.write_at(0, &data).unwrap();
        assert_eq!(file.pages.len(), len.div_ceil(TMPFS_PAGE_SIZE));
        assert!(
            file.pages
                .values()
                .all(|page| page.len() == TMPFS_PAGE_SIZE)
        );
        let mut readback = vec![0; len];
        assert_eq!(file.read_at(0, &mut readback), len);
        assert_eq!(readback, data);
    }

    #[test]
    fn sparse_file_materializes_only_written_ranges() {
        let mut file = TmpFile::new();
        file.set_len(64 * 1024 * 1024);
        assert_eq!(file.len(), 64 * 1024 * 1024);
        assert!(file.pages.is_empty());

        file.write_at(0, b"hi").unwrap();
        let mut head = [0xffu8; 4];
        assert_eq!(file.read_at(0, &mut head), 4);
        assert_eq!(&head, b"hi\0\0");
        assert_eq!(file.pages.len(), 1);

        let far = 3 * TMPFS_PAGE_SIZE + 5;
        file.write_at(far, b"xy").unwrap();
        assert_eq!(file.pages.len(), 2);
        let mut tail = [0u8; 2];
        assert_eq!(file.read_at(far, &mut tail), 2);
        assert_eq!(&tail, b"xy");

        file.truncate_backing(far + 1);
        assert_eq!(file.pages.len(), 2);
        assert_eq!(file.pages[&3][6], 0);
        file.truncate_backing(2);
        assert_eq!(file.pages.len(), 1);
        let mut reduced = [0xffu8; 4];
        assert_eq!(file.read_at(0, &mut reduced), 4);
        assert_eq!(&reduced, b"hi\0\0");
    }
}
