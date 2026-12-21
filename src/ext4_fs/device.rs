//! `Ext4Device`: kernel block-device adapter with the per-mount block cache.

use alloc::sync::Arc;

use crate::block::BlockDevice;
use ext4_ro::{Error as Ext4Error, WritableBlockDevice};

use super::block_cache::BlockCache;
use super::map_device_error;

/// Reads at least this large skip the metadata block cache and go straight to
/// the device in one request. File data is already cached by the page cache;
/// bypassing the small metadata block cache avoids copying every 4 KiB block
/// through it and lets the block driver issue one large DMA transfer.
const LARGE_READ_BYPASS_BYTES: usize = 64 * 1024;

/// Writes smaller than this are buffered in the 4 KiB cache until the next
/// device barrier, which coalesces metadata updates and repeated writes to one
/// block. Larger bulk writes go straight to the device and mirror their bytes
/// into cached entries.
const BUFFERED_WRITE_LIMIT: usize = LARGE_READ_BYPASS_BYTES;

/// Adapter that lets [`ext4_ro::Ext4`] read through a kernel block device.
///
/// One device instance owns one [`BlockCache`], so all inodes of a mount share
/// the same cached metadata and data blocks (inode tables, extent trees,
/// directories and file data). Reads with a device block size that divides
/// 4 KiB are served in 4 KiB entries; unsupported geometries and allocation
/// failures fall back to direct forwarding. Small `write_blocks` calls are
/// buffered in dirty cache entries and written back as contiguous runs by
/// `barrier`; large writes go straight to the device and mirror their bytes
/// into cached entries.
pub struct Ext4Device {
    inner: Arc<dyn BlockDevice>,
    cache: BlockCache,
    defer_barriers: bool,
}

/// Dirty cache entries at which a deferred device still flushes to bound the
/// amount of unwritten metadata kept in memory.
const DEFERRED_FLUSH_THRESHOLD: usize = 384;

impl Ext4Device {
    pub fn new(inner: Arc<dyn BlockDevice>) -> Self {
        Self {
            inner,
            cache: BlockCache::new(),
            defer_barriers: false,
        }
    }

    /// Build an adapter whose internal ext4 mutation barriers are deferred
    /// until the cache fills or an explicit filesystem sync. Used by the
    /// mounted kernel VFS, where thousands of small tar writes would otherwise
    /// turn every write into a writeback of the same metadata blocks.
    pub fn new_deferred(inner: Arc<dyn BlockDevice>) -> Self {
        Self {
            inner,
            cache: BlockCache::new(),
            defer_barriers: true,
        }
    }

    /// Flush the underlying block device after cache writeback has committed.
    ///
    /// The internal ext4 mutation barriers write dirty metadata blocks through
    /// the block cache but defer the expensive device FLUSH command until an
    /// explicit `fsync`/`sync` or filesystem sync. Block-cache eviction and
    /// direct-read bypasses still write through to the device, so data stays
    /// coherent within the mount without issuing a device flush per syscall.
    pub fn sync_device(&mut self) -> Result<(), Ext4Error> {
        self.inner.flush().map_err(map_device_error)
    }

    /// Write back dirty metadata blocks without issuing a device FLUSH.
    ///
    /// Used by per-file `fsync`/`sync_all`; the expensive virtio-blk FLUSH is
    /// issued by filesystem-level `sync` and unmount teardown instead.
    pub fn sync_cache(&mut self) -> Result<(), Ext4Error> {
        let block_size = self.inner.block_size();
        self.cache
            .flush_dirty(&self.inner, block_size)
            .map_err(map_device_error)
    }

    /// Flush every dirty metadata block and the underlying device write cache.
    pub fn sync_now(&mut self) -> Result<(), Ext4Error> {
        self.sync_cache()?;
        self.inner.flush().map_err(map_device_error)
    }

    #[cfg(test)]
    pub(crate) fn with_cache(
        inner: Arc<dyn BlockDevice>,
        capacity: usize,
        prefetch: usize,
    ) -> Self {
        Self {
            inner,
            cache: BlockCache::with_tuning(capacity, prefetch),
            defer_barriers: false,
        }
    }
}

impl ext4_ro::BlockDevice for Ext4Device {
    fn block_size(&self) -> u32 {
        self.inner.block_size()
    }

    fn read_blocks(&mut self, first: u64, buf: &mut [u8]) -> Result<(), Ext4Error> {
        let block_size = self.inner.block_size();
        let aligned =
            block_size != 0 && !buf.is_empty() && buf.len().is_multiple_of(block_size as usize);
        if aligned && buf.len() >= LARGE_READ_BYPASS_BYTES {
            if let Some(offset) = first.checked_mul(u64::from(block_size))
                && self.cache.has_dirty_in_range(offset, buf.len())
            {
                self.cache
                    .flush_dirty(&self.inner, block_size)
                    .map_err(map_device_error)?;
            }
            return self
                .inner
                .read_blocks(first, buf)
                .map_err(|_| Ext4Error::Io);
        }
        if aligned && let Some(result) = self.cache.read_blocks(&self.inner, block_size, first, buf)
        {
            return result.map_err(|_| Ext4Error::Io);
        }
        self.inner
            .read_blocks(first, buf)
            .map_err(|_| Ext4Error::Io)
    }
}

impl WritableBlockDevice for Ext4Device {
    fn write_blocks(&mut self, first: u64, buf: &[u8]) -> Result<(), Ext4Error> {
        let block_size = self.inner.block_size();
        if !self.inner.is_writable() {
            return self
                .inner
                .write_blocks(first, buf)
                .map_err(map_device_error);
        }
        let aligned =
            block_size != 0 && !buf.is_empty() && buf.len().is_multiple_of(block_size as usize);
        if aligned && buf.len() >= BUFFERED_WRITE_LIMIT {
            let result = self
                .inner
                .write_blocks(first, buf)
                .map_err(map_device_error);
            if result.is_ok() {
                if let Some(offset) = first.checked_mul(u64::from(block_size)) {
                    self.cache.update_range(offset, buf);
                } else {
                    self.cache.invalidate_all();
                }
            }
            return result;
        }
        if let Some(result) = self.cache.buffer_write(&self.inner, block_size, first, buf) {
            return result.map_err(map_device_error);
        }
        self.inner
            .write_blocks(first, buf)
            .map_err(map_device_error)
    }

    fn barrier(&mut self) -> Result<(), Ext4Error> {
        if self.defer_barriers && self.cache.dirty_count() < DEFERRED_FLUSH_THRESHOLD {
            return Ok(());
        }
        let block_size = self.inner.block_size();
        self.cache
            .flush_dirty(&self.inner, block_size)
            .map_err(map_device_error)
    }
}
