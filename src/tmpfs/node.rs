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

use crate::vfs::{FileType, InodeRef};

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

pub(super) enum NodeData {
    File(Vec<u8>),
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

impl FileMeta {
    pub(super) fn new(mode: Mode) -> Self {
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

pub(super) struct TmpInode {
    pub(super) fs_id: u64,
    pub(super) ino: Ino,
    pub(super) parent: AtomicU64,
    pub(super) meta: SpinLock<FileMeta>,
    pub(super) ino_seq: Arc<AtomicU64>,
    pub(super) data: SpinLock<NodeData>,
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
}

impl Drop for TmpInode {
    fn drop(&mut self) {
        let bytes = match &*self.data.lock() {
            NodeData::File(bytes) => bytes.len() as u64,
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
