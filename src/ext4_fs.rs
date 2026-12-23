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
//! Two caches are attached to each mount:
//!
//! - [`Ext4Device`] owns a direct-mapped cache of 4 KiB device blocks shared
//!   by the whole mount (inode tables, extent trees, directories and file
//!   data), with read-ahead of physically contiguous blocks and invalidation
//!   of the affected entries on `write_blocks` (`ext4_fs/block_cache.rs`).
//! - Every [`Ext4Inode`] shares a per-inode slot with the last parsed
//!   `ext4_ro::Inode` and an atomic cached size, so `read` skips the inode
//!   table lookup and all live handles of one inode see `write`/`truncate`
//!   updates (`ext4_fs/inode_cache.rs`).
//!
//! The library write API is path-based and owns file data via whole-file
//! primitives. Offset writes therefore read the current contents, splice the
//! new bytes and rewrite the file through `set_len(0)` plus
//! `write_file_data`. This keeps the adapter small at the cost of O(size)
//! rewrites; a block-mapped write primitive is the documented next step.
//!
//! Metadata mutations (`set_mode`, `set_owner`, `set_times`) are kept in an
//! in-memory per-mount override table shared by all [`Ext4Inode`] handles.
//! They are not persisted to the block device because `ext4-ro` has no inode
//! metadata write primitive; see [`meta`].

use alloc::string::String;
use alloc::sync::Arc;

use kernel_abi::Errno;
use kernel_core::sync::{SpinLock, SpinLockGuard};
use kernel_core::{KernelError, KernelResult};

use crate::block::BlockDevice;
use crate::mount::MountFlags;
use crate::vfs::{FileSystem, InodeRef, StatFs, next_fs_id};
use ext4_ro::{EXT4_ROOT_INO, Ext4 as Ext4Reader, MAX_NAME_LEN};

mod block_cache;
mod device;
mod dir_cache;
mod error;
mod inode;
mod inode_cache;
mod meta;
pub use device::Ext4Device;
pub(crate) use error::{map_device_error, map_error, map_write_error};
use inode::Ext4Inode;
#[cfg(test)]
use inode::child_path;

/// A mounted ext4 filesystem.
pub struct Ext4Fs {
    fs_id: u64,
    root: InodeRef,
    state: Arc<Ext4State>,
    block_size: u32,
    blocks: u64,
    inodes: u64,
    writable: bool,
}

/// Shared mounted ext4 state with last-reference writeback.
///
/// A mount point keeps only its root inode, so the shared state can outlive
/// the temporary [`Ext4Fs`] driver value. Flushing dirty deferred blocks when
/// the last inode reference drops makes unmount/remount persistent even when
/// the filesystem was modified through cached inode handles.
pub(super) struct Ext4State {
    inner: SpinLock<Ext4Reader<Ext4Device>>,
    writable: bool,
}

impl Ext4State {
    pub(super) fn lock(&self) -> SpinLockGuard<'_, Ext4Reader<Ext4Device>> {
        self.inner.lock()
    }
}

impl Drop for Ext4State {
    fn drop(&mut self) {
        if self.writable {
            let mut filesystem = self.inner.lock();
            let _ = filesystem.release_all_append_reservations();
            let _ = filesystem.device_mut().sync_now();
        }
    }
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
        Self::new_with_device(device, false)
    }

    /// Mount with deferred internal metadata barriers for the kernel VFS.
    ///
    /// Coherency within the mount is preserved by the block cache; explicit
    /// `sync`/`fsync` flushes every dirty block and the device cache.
    pub fn new_deferred(device: Arc<dyn BlockDevice>) -> KernelResult<Self> {
        Self::new_with_device(device, true)
    }

    fn new_with_device(device: Arc<dyn BlockDevice>, defer_barriers: bool) -> KernelResult<Self> {
        let writable = device.is_writable();
        let fs_id = next_fs_id();
        let ext4_device = if defer_barriers {
            Ext4Device::new_deferred(device)
        } else {
            Ext4Device::new(device)
        };
        let mut filesystem = Ext4Reader::mount(ext4_device).map_err(map_error)?;
        let root_inode = filesystem.inode(EXT4_ROOT_INO).map_err(map_error)?;
        if !root_inode.is_dir() {
            return Err(KernelError::Corrupted);
        }
        let block_size = filesystem.block_size();
        let blocks = filesystem.superblock().blocks_count();
        let inodes = u64::from(filesystem.superblock().inodes_count);
        let state = Arc::new(Ext4State {
            inner: SpinLock::new(filesystem),
            writable,
        });
        let context = inode::MountContext {
            state: Arc::clone(&state),
            inodes: inode_cache::new_cache(),
            dirs: dir_cache::DirCache::new(),
            fs_id,
            writable,
        };
        let root = Arc::new(Ext4Inode::from_inode(
            context,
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

    fn sync(&self) -> KernelResult<()> {
        let mut filesystem = self.state.lock();
        filesystem.device_mut().sync_now().map_err(map_error)
    }
}

#[cfg(test)]
mod tests;
