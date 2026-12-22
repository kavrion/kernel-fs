//! In-memory tmpfs.
//!
//! Each node owns a small [`SpinLock`](kernel_core::sync::SpinLock) over its
//! payload, so concurrent readers and writers of different nodes do not
//! contend. Directory children are kept in a `BTreeMap`, which also gives
//! deterministic `readdir` order.
//!
//! Mount data supports `mode=` (octal root permissions), `uid=`, `gid=`
//! (decimal root owner IDs), `size=` (total filesystem bytes with optional
//! `K`/`M`/`G` suffix) and `nr_inodes=` (positive live-inode cap). Writes,
//! truncates and fallocates that would exceed the configured size fail with
//! `ENOSPC`; create/mkdir/mknod/symlink fail with `ENOSPC` at the inode cap.
//! The default mount has no total-size or inode cap; per-file length is
//! bounded only by the signed 64-bit offset range and sparse writes allocate
//! backing memory fallibly.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::types::{Ino, Mode};
use kernel_core::KernelResult;

use crate::mount::MountFlags;
use crate::path;
use crate::vfs::{FileSystem, Inode, InodeRef, S_IFDIR, StatFs, next_fs_id};

mod inode;
mod node;
mod options;

#[cfg(test)]
mod tests;

pub use options::{
    TMPFS_DEFAULT_ROOT_MODE, TmpfsMountOptions, parse_decimal_u32, parse_mount_options,
    parse_octal_mode, parse_positive_u64, parse_size, set_total_memory_bytes, total_memory_bytes,
};

use node::{FIRST_FREE_INO, NodeData, ROOT_INO, TMPFS_UNLIMITED, TmpAccounting, TmpInode};

/// Page/block size reported by `statfs`.
pub const TMPFS_BLOCK_SIZE: u32 = 4096;
/// Hard per-file cap for the current in-memory implementation.
///
/// File lengths are tracked sparsely as a logical size (`ftruncate` only
/// reserves accounting, not backing memory), so the old 64 MiB cap that broke
/// browsers, PulseAudio shared rings and `memfd` regions is gone. The limit is
/// now the largest signed 64-bit offset (`i64::MAX`); actual backing memory
/// still grows fallibly on write and is bounded by the mount `size=` option
/// and available heap.
pub const TMPFS_MAX_FILE_SIZE: u64 = i64::MAX as u64;
/// Per-inode budget shared by the values of all extended attributes (64 KiB).
pub const TMPFS_XATTR_BUDGET: usize = 64 * 1024;

/// A tmpfs instance. Cloning shares the same tree, accounting and size limit.
#[derive(Clone)]
pub struct Tmpfs {
    fs_id: u64,
    root: Arc<TmpInode>,
    ino_seq: Arc<AtomicU64>,
    account: Arc<TmpAccounting>,
}

impl Tmpfs {
    fn build(root_mode: Mode, size_limit: u64, inode_limit: u64, owner: (u32, u32)) -> Self {
        let fs_id = next_fs_id();
        let ino_seq = Arc::new(AtomicU64::new(FIRST_FREE_INO));
        let account = Arc::new(TmpAccounting::new(size_limit, inode_limit));
        let root = Arc::new(TmpInode::new(
            fs_id,
            Ino::new(ROOT_INO),
            Ino::new(ROOT_INO),
            root_mode,
            NodeData::Dir(BTreeMap::new()),
            Arc::clone(&ino_seq),
            Arc::clone(&account),
        ));
        {
            let mut meta = root.meta.lock();
            meta.uid = owner.0;
            meta.gid = owner.1;
        }
        Self {
            fs_id,
            root,
            ino_seq,
            account,
        }
    }

    pub fn new() -> Self {
        Self::build(
            Mode::new(S_IFDIR | TMPFS_DEFAULT_ROOT_MODE),
            TMPFS_UNLIMITED,
            TMPFS_UNLIMITED,
            (0, 0),
        )
    }

    /// Build a fresh instance with parsed mount options applied to the root.
    pub fn with_options(options: TmpfsMountOptions) -> Self {
        let root_mode = Mode::new(S_IFDIR | options.root_permissions());
        Self::build(
            root_mode,
            options.resolved_size().unwrap_or(TMPFS_UNLIMITED),
            options.nr_inodes.unwrap_or(TMPFS_UNLIMITED),
            (options.uid.unwrap_or(0), options.gid.unwrap_or(0)),
        )
    }

    /// Parse mount `data` and build a fresh instance with the options applied.
    pub fn with_mount_data(data: &str) -> KernelResult<Self> {
        let options = TmpfsMountOptions::parse(data)?;
        Ok(Self::with_options(options))
    }

    /// Apply parsed options to this instance's root inode and limits.
    pub fn apply_mount_options(&self, options: TmpfsMountOptions) -> KernelResult<()> {
        if let Some(mode) = options.mode {
            self.root
                .set_mode(Mode::new(S_IFDIR | (mode.get() & 0o7777)))?;
        }
        if let Some(size) = options.resolved_size() {
            self.account.set_limit(size);
        }
        if let Some(nr_inodes) = options.nr_inodes {
            self.account.set_inode_limit(nr_inodes);
        }
        if options.uid.is_some() || options.gid.is_some() {
            let current = self.root.meta();
            self.root.set_owner(
                options.uid.unwrap_or(current.uid),
                options.gid.unwrap_or(current.gid),
            )?;
        }
        Ok(())
    }

    /// Parse mount `data` and apply it to this instance.
    pub fn apply_mount_data(&self, data: &str) -> KernelResult<()> {
        let options = TmpfsMountOptions::parse(data)?;
        self.apply_mount_options(options)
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

    /// Configured total size limit in bytes, or `None` when unlimited.
    pub fn size_limit(&self) -> Option<u64> {
        self.account.limit()
    }

    /// Configured live inode limit, or `None` when unlimited.
    pub fn inode_limit(&self) -> Option<u64> {
        self.account.inode_limit()
    }

    /// Live inode count including the root.
    pub fn live_inodes(&self) -> u64 {
        self.account.live_inodes()
    }

    /// Bytes currently stored in regular files of this instance.
    pub fn used_bytes(&self) -> u64 {
        self.account.used()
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

    fn mount_with_data(
        &self,
        _source: &str,
        _flags: MountFlags,
        data: &str,
    ) -> KernelResult<InodeRef> {
        self.apply_mount_data(data)?;
        Ok(self.root())
    }

    fn statfs(&self) -> KernelResult<StatFs> {
        let files = self.live_inodes();
        let files_free = self
            .inode_limit()
            .map_or(0, |limit| limit.saturating_sub(files));
        Ok(StatFs {
            block_size: TMPFS_BLOCK_SIZE,
            blocks: 0,
            blocks_free: 0,
            blocks_available: 0,
            files,
            files_free,
            name_len: path::MAX_NAME_LEN as u32,
        })
    }
}
