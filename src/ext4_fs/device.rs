//! `Ext4Device`: kernel block-device adapter with the per-mount block cache.

use alloc::sync::Arc;

use crate::block::BlockDevice;
use ext4_ro::{Error as Ext4Error, WritableBlockDevice};

use super::block_cache::BlockCache;
use super::map_device_error;

/// Adapter that lets [`ext4_ro::Ext4`] read through a kernel block device.
///
/// One device instance owns one [`BlockCache`], so all inodes of a mount share
/// the same cached metadata and data blocks (inode tables, extent trees,
/// directories and file data). Reads with a device block size that divides
/// 4 KiB are served in 4 KiB entries; unsupported geometries and allocation
/// failures fall back to direct forwarding. `write_blocks` invalidates every
/// cached entry overlapping the written byte range after a successful write.
pub struct Ext4Device {
    inner: Arc<dyn BlockDevice>,
    cache: BlockCache,
}

impl Ext4Device {
    pub fn new(inner: Arc<dyn BlockDevice>) -> Self {
        Self {
            inner,
            cache: BlockCache::new(),
        }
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
        let result = self
            .inner
            .write_blocks(first, buf)
            .map_err(map_device_error);
        if result.is_ok() {
            let block_size = u64::from(self.inner.block_size());
            if let Some(offset) = first.checked_mul(block_size) {
                self.cache.invalidate_range(offset, buf.len());
            } else {
                self.cache.invalidate_all();
            }
        }
        result
    }

    fn barrier(&mut self) -> Result<(), Ext4Error> {
        self.inner.flush().map_err(map_device_error)
    }
}
