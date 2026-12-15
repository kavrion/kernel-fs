//! Per-mount 4 KiB block cache for the ext4 adapter.
//!
//! The cache sits between the `ext4-ro` parser and the kernel
//! [`BlockDevice`]. It is a direct-mapped table of 4 KiB entries keyed by the
//! byte offset divided by 4096, shared by every inode of one mount because
//! the single [`super::Ext4Device`] lives inside the mount's `SpinLock`.
//!
//! A miss fills the requested 4 KiB block together with a short run of
//! physically contiguous blocks in one device request (read-ahead). The
//! requested block is installed first; when the larger read fails near the end
//! of the device the cache falls back to a single 4 KiB request. Writes
//! invalidate every cached block that overlaps the written byte range, so
//! ext4 metadata and file data stay coherent with the device.
//!
//! The cache is best-effort: if the geometry is not a divisor of 4 KiB (for
//! example a device with 8 KiB logical blocks) or an allocation fails, the
//! adapter bypasses the cache and forwards the request unchanged.

use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_core::{KernelError, KernelResult};

use crate::block::BlockDevice;

/// Size of one cached block.
pub(crate) const CACHE_BLOCK_SIZE: usize = 4096;
/// Default number of entries: 512 * 4 KiB = 2 MiB per mount.
pub(crate) const DEFAULT_CACHE_ENTRIES: usize = 512;
/// Number of 4 KiB blocks fetched in one read-ahead request (32 KiB).
pub(crate) const DEFAULT_PREFETCH_BLOCKS: usize = 8;

/// Cumulative block-cache counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BlockCacheStats {
    pub(crate) hits: u64,
    pub(crate) misses: u64,
    /// Requests actually issued to the underlying block device.
    pub(crate) inner_reads: u64,
    /// Read-ahead requests that failed and were retried as single blocks.
    pub(crate) prefetch_fallbacks: u64,
    /// Entries dropped by write invalidation.
    pub(crate) invalidations: u64,
}

struct CacheEntry {
    block: u64,
    data: Vec<u8>,
}

/// Direct-mapped bounded cache of 4 KiB device blocks.
pub(crate) struct BlockCache {
    entries: Vec<Option<CacheEntry>>,
    capacity: usize,
    prefetch: usize,
    scratch: Vec<u8>,
    stats: BlockCacheStats,
}

impl BlockCache {
    pub(crate) fn new() -> Self {
        Self::with_tuning(DEFAULT_CACHE_ENTRIES, DEFAULT_PREFETCH_BLOCKS)
    }

    pub(crate) fn with_tuning(capacity: usize, prefetch: usize) -> Self {
        Self {
            entries: Vec::new(),
            capacity: capacity.max(1),
            prefetch: prefetch.max(1),
            scratch: Vec::new(),
            stats: BlockCacheStats::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> BlockCacheStats {
        self.stats
    }

    /// A 4 KiB cache block can be assembled from whole device blocks only when
    /// the device block size divides 4096.
    fn geometry_supported(device_block_size: u32) -> bool {
        let size = device_block_size as usize;
        size != 0 && size <= CACHE_BLOCK_SIZE && CACHE_BLOCK_SIZE.is_multiple_of(size)
    }

    fn ensure_slots(&mut self) -> bool {
        if self.entries.len() == self.capacity {
            return true;
        }
        let missing = self.capacity - self.entries.len();
        if self.entries.try_reserve_exact(missing).is_err() {
            return false;
        }
        self.entries.resize_with(self.capacity, || None);
        true
    }

    fn ensure_scratch(&mut self, len: usize) -> bool {
        if self.scratch.len() >= len {
            return true;
        }
        let extra = len - self.scratch.len();
        if self.scratch.try_reserve_exact(extra).is_err() {
            return false;
        }
        self.scratch.resize(len, 0);
        true
    }

    /// Serve `buf` (a whole number of device blocks starting at `first`)
    /// through the cache. Returns `None` when the geometry is unsupported so
    /// the caller can forward the request directly.
    pub(crate) fn read_blocks(
        &mut self,
        inner: &Arc<dyn BlockDevice>,
        device_block_size: u32,
        first: u64,
        buf: &mut [u8],
    ) -> Option<KernelResult<()>> {
        if !Self::geometry_supported(device_block_size) {
            return None;
        }
        let byte_offset = match first.checked_mul(u64::from(device_block_size)) {
            Some(offset) => offset,
            None => return Some(Err(KernelError::InvalidArgument)),
        };
        if buf.is_empty() {
            return Some(Ok(()));
        }
        if !self.ensure_slots() {
            return None;
        }
        let mut done = 0usize;
        let mut offset = byte_offset;
        while done < buf.len() {
            let block_index = offset / CACHE_BLOCK_SIZE as u64;
            let within = (offset % CACHE_BLOCK_SIZE as u64) as usize;
            let remaining = buf.len() - done;
            let take = core::cmp::min(CACHE_BLOCK_SIZE - within, remaining);
            let Some(destination) = buf.get_mut(done..done + take) else {
                return Some(Err(KernelError::InvalidArgument));
            };
            if let Err(error) =
                self.read_block(inner, device_block_size, block_index, within, destination)
            {
                return Some(Err(error));
            }
            done += take;
            offset = match offset.checked_add(take as u64) {
                Some(next) => next,
                None => return Some(Err(KernelError::InvalidArgument)),
            };
        }
        Some(Ok(()))
    }

    fn read_block(
        &mut self,
        inner: &Arc<dyn BlockDevice>,
        device_block_size: u32,
        block_index: u64,
        within: usize,
        out: &mut [u8],
    ) -> KernelResult<()> {
        let slot_index = self.slot_index(block_index);
        if let Some(entry) = self.entries.get(slot_index).and_then(Option::as_ref)
            && entry.block == block_index
        {
            let source = entry
                .data
                .get(within..within + out.len())
                .ok_or(KernelError::Corrupted)?;
            out.copy_from_slice(source);
            self.stats.hits = self.stats.hits.saturating_add(1);
            return Ok(());
        }
        self.stats.misses = self.stats.misses.saturating_add(1);

        let blocks_per_cache = CACHE_BLOCK_SIZE / device_block_size as usize;
        let first_device_block = block_index
            .checked_mul(blocks_per_cache as u64)
            .ok_or(KernelError::InvalidArgument)?;
        let prefetch = self
            .prefetch
            .min(self.entries.len().max(1))
            .min(usize::MAX / CACHE_BLOCK_SIZE);
        let prefetch_bytes = prefetch * CACHE_BLOCK_SIZE;
        if !self.ensure_scratch(prefetch_bytes) {
            return Err(KernelError::NoMemory);
        }

        let mut loaded_count = prefetch;
        if prefetch > 1 {
            match inner.read_blocks(first_device_block, &mut self.scratch[..prefetch_bytes]) {
                Ok(()) => self.stats.inner_reads = self.stats.inner_reads.saturating_add(1),
                Err(_) => {
                    self.stats.prefetch_fallbacks = self.stats.prefetch_fallbacks.saturating_add(1);
                    inner
                        .read_blocks(first_device_block, &mut self.scratch[..CACHE_BLOCK_SIZE])
                        .map_err(|_| KernelError::Io)?;
                    self.stats.inner_reads = self.stats.inner_reads.saturating_add(1);
                    loaded_count = 1;
                }
            }
        } else {
            inner
                .read_blocks(first_device_block, &mut self.scratch[..CACHE_BLOCK_SIZE])
                .map_err(|_| KernelError::Io)?;
            self.stats.inner_reads = self.stats.inner_reads.saturating_add(1);
        }

        let mut requested_cached = false;
        for index in 0..loaded_count {
            let block = match block_index.checked_add(index as u64) {
                Some(block) => block,
                None => break,
            };
            let start = index * CACHE_BLOCK_SIZE;
            let Some(bytes) = self.scratch.get(start..start + CACHE_BLOCK_SIZE) else {
                break;
            };
            let inserted = insert_entry(&mut self.entries, block, bytes);
            if index == 0 {
                requested_cached = inserted;
            }
        }

        if requested_cached {
            let slot_index = self.slot_index(block_index);
            let entry = self
                .entries
                .get(slot_index)
                .and_then(Option::as_ref)
                .filter(|entry| entry.block == block_index)
                .ok_or(KernelError::Corrupted)?;
            let source = entry
                .data
                .get(within..within + out.len())
                .ok_or(KernelError::Corrupted)?;
            out.copy_from_slice(source);
        } else {
            let source = self
                .scratch
                .get(within..within + out.len())
                .ok_or(KernelError::Corrupted)?;
            out.copy_from_slice(source);
        }
        Ok(())
    }

    fn slot_index(&self, block_index: u64) -> usize {
        (block_index % self.entries.len().max(1) as u64) as usize
    }

    /// Invalidate every cached block overlapping `[byte_offset, byte_offset + len)`.
    pub(crate) fn invalidate_range(&mut self, byte_offset: u64, len: usize) {
        if len == 0 || self.entries.is_empty() {
            return;
        }
        let Some(end) = byte_offset.checked_add(len as u64) else {
            self.invalidate_all();
            return;
        };
        let first = byte_offset / CACHE_BLOCK_SIZE as u64;
        let last = (end - 1) / CACHE_BLOCK_SIZE as u64;
        let mut removed = 0u64;
        if last.saturating_sub(first) >= self.entries.len() as u64 {
            for slot in &mut self.entries {
                if let Some(entry) = slot
                    && entry.block >= first
                    && entry.block <= last
                {
                    *slot = None;
                    removed = removed.saturating_add(1);
                }
            }
        } else {
            for block in first..=last {
                let index = (block % self.entries.len() as u64) as usize;
                if let Some(slot) = self.entries.get_mut(index)
                    && slot.as_ref().is_some_and(|entry| entry.block == block)
                {
                    *slot = None;
                    removed = removed.saturating_add(1);
                }
            }
        }
        self.stats.invalidations = self.stats.invalidations.saturating_add(removed);
    }

    pub(crate) fn invalidate_all(&mut self) {
        for slot in &mut self.entries {
            *slot = None;
        }
    }
}

impl Default for BlockCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Insert or replace the direct-mapped slot for `block` without allocating on
/// an existing slot. Returns `false` when the slot is empty and its buffer
/// cannot be allocated.
fn insert_entry(entries: &mut [Option<CacheEntry>], block: u64, bytes: &[u8]) -> bool {
    if entries.is_empty() || bytes.len() != CACHE_BLOCK_SIZE {
        return false;
    }
    let index = (block % entries.len() as u64) as usize;
    let Some(slot) = entries.get_mut(index) else {
        return false;
    };
    if let Some(entry) = slot.as_mut()
        && entry.data.len() == CACHE_BLOCK_SIZE
    {
        entry.data.copy_from_slice(bytes);
        entry.block = block;
        return true;
    }
    let mut data = Vec::new();
    if data.try_reserve_exact(CACHE_BLOCK_SIZE).is_err() {
        return false;
    }
    data.extend_from_slice(bytes);
    *slot = Some(CacheEntry { block, data });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use core::sync::atomic::{AtomicUsize, Ordering};

    use crate::block::test_support::VecBlockDevice;

    struct CountingDevice {
        inner: VecBlockDevice,
        reads: AtomicUsize,
        writes: AtomicUsize,
    }

    impl CountingDevice {
        fn new(bytes: Vec<u8>) -> Self {
            Self {
                inner: VecBlockDevice::from_bytes(512, bytes),
                reads: AtomicUsize::new(0),
                writes: AtomicUsize::new(0),
            }
        }

        fn read_count(&self) -> usize {
            self.reads.load(Ordering::Relaxed)
        }

        fn write_count(&self) -> usize {
            self.writes.load(Ordering::Relaxed)
        }
    }

    impl BlockDevice for CountingDevice {
        fn block_size(&self) -> u32 {
            512
        }

        fn read_blocks(&self, first: u64, buf: &mut [u8]) -> KernelResult<()> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.read_blocks(first, buf)
        }

        fn is_writable(&self) -> bool {
            true
        }

        fn write_blocks(&self, first: u64, buf: &[u8]) -> KernelResult<()> {
            self.writes.fetch_add(1, Ordering::Relaxed);
            self.inner.write_blocks(first, buf)
        }
    }

    fn patterned_blocks(count: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; count * CACHE_BLOCK_SIZE];
        for (index, block) in bytes.chunks_mut(CACHE_BLOCK_SIZE).enumerate() {
            block.fill(index as u8);
        }
        bytes
    }

    fn cache_read(
        cache: &mut BlockCache,
        device: &Arc<dyn BlockDevice>,
        first_block: u64,
        out: &mut [u8],
    ) -> KernelResult<()> {
        cache
            .read_blocks(device, 512, first_block, out)
            .expect("geometry supported")
    }

    #[test]
    fn aligned_reads_hit_and_prefetch_adjacent_blocks() {
        let inner = Arc::new(CountingDevice::new(patterned_blocks(32)));
        let device: Arc<dyn BlockDevice> = inner.clone();
        let mut cache = BlockCache::with_tuning(16, 8);

        // Device block 8 is byte offset 4096 (cache block 1).
        let mut first = [0u8; 4096];
        cache_read(&mut cache, &device, 8, &mut first).unwrap();
        assert_eq!(first, [1u8; 4096]);
        assert_eq!(inner.read_count(), 1);
        assert_eq!(cache.stats().inner_reads, 1);

        // The same block and the next prefetched blocks are served locally.
        let mut again = [0u8; 4096];
        cache_read(&mut cache, &device, 8, &mut again).unwrap();
        let mut adjacent = [0u8; 4096];
        cache_read(&mut cache, &device, 16, &mut adjacent).unwrap();
        assert_eq!(adjacent, [2u8; 4096]);
        assert_eq!(inner.read_count(), 1);
        assert_eq!(cache.stats().hits, 2);
    }

    #[test]
    fn sub_block_reads_share_a_cached_4k_block() {
        let inner = Arc::new(CountingDevice::new(patterned_blocks(8)));
        let device: Arc<dyn BlockDevice> = inner.clone();
        let mut cache = BlockCache::with_tuning(8, 4);

        // 512-byte device blocks 2..=3 map inside cache block 0.
        let mut sector = [0u8; 1024];
        cache_read(&mut cache, &device, 2, &mut sector).unwrap();
        assert_eq!(sector, [0u8; 1024]);
        assert_eq!(inner.read_count(), 1);

        let mut other = [0u8; 512];
        cache_read(&mut cache, &device, 4, &mut other).unwrap();
        assert_eq!(other, [0u8; 512]);
        assert_eq!(inner.read_count(), 1);
    }

    #[test]
    fn prefetch_falls_back_to_a_single_block_at_the_device_end() {
        // Eight cache blocks total; requesting the last one prefetches past
        // the end and must retry the single block.
        let inner = Arc::new(CountingDevice::new(patterned_blocks(8)));
        let device: Arc<dyn BlockDevice> = inner.clone();
        let mut cache = BlockCache::with_tuning(8, 8);

        let mut last = [0u8; 4096];
        cache_read(&mut cache, &device, 7 * 8, &mut last).unwrap();
        assert_eq!(last, [7u8; 4096]);
        assert_eq!(cache.stats().prefetch_fallbacks, 1);
        // One failed prefetch plus one successful single read.
        assert_eq!(inner.read_count(), 2);
    }

    #[test]
    fn write_invalidation_only_drops_overlapping_blocks() {
        let inner = Arc::new(CountingDevice::new(patterned_blocks(16)));
        let device: Arc<dyn BlockDevice> = inner.clone();
        let mut cache = BlockCache::with_tuning(16, 1);

        let mut block0 = [0u8; 4096];
        cache_read(&mut cache, &device, 0, &mut block0).unwrap();
        let mut block1 = [0u8; 4096];
        cache_read(&mut cache, &device, 8, &mut block1).unwrap();
        assert_eq!(inner.read_count(), 2);

        // Overwrite device block 3 (512 bytes inside cache block 0).
        let payload = [0xAAu8; 512];
        device.write_blocks(3, &payload).unwrap();
        cache.invalidate_range(3 * 512, payload.len());

        let mut refreshed = [0u8; 4096];
        cache_read(&mut cache, &device, 0, &mut refreshed).unwrap();
        assert_eq!(&refreshed[3 * 512..4 * 512], &payload[..]);
        assert_eq!(inner.read_count(), 3);
        // The unrelated second block stays cached.
        let mut untouched = [0u8; 4096];
        cache_read(&mut cache, &device, 8, &mut untouched).unwrap();
        assert_eq!(untouched, [1u8; 4096]);
        assert_eq!(inner.read_count(), 3);
    }

    #[test]
    fn write_invalidation_across_many_blocks_is_bounded_and_exact() {
        let inner = Arc::new(CountingDevice::new(patterned_blocks(32)));
        let device: Arc<dyn BlockDevice> = inner.clone();
        let mut cache = BlockCache::with_tuning(8, 1);

        for index in 0..8u64 {
            let mut buffer = [0u8; 4096];
            cache_read(&mut cache, &device, index * 8, &mut buffer).unwrap();
        }
        // Invalidate a byte range longer than the cache capacity.
        cache.invalidate_range(0, 8 * 4096);
        let reads_before = inner.read_count();
        let mut buffer = [0u8; 4096];
        cache_read(&mut cache, &device, 3 * 8, &mut buffer).unwrap();
        assert_eq!(inner.read_count(), reads_before + 1);
    }

    #[test]
    fn larger_requests_are_split_into_cache_blocks() {
        let inner = Arc::new(CountingDevice::new(patterned_blocks(16)));
        let device: Arc<dyn BlockDevice> = inner.clone();
        let mut cache = BlockCache::with_tuning(16, 4);

        let mut range = [0u8; 3 * 4096];
        cache_read(&mut cache, &device, 0, &mut range).unwrap();
        assert_eq!(&range[..4096], &[0u8; 4096][..]);
        assert_eq!(&range[4096..8192], &[1u8; 4096][..]);
        assert_eq!(&range[8192..], &[2u8; 4096][..]);
        // One prefetch covered all three cache blocks.
        assert_eq!(inner.read_count(), 1);
        assert_eq!(inner.write_count(), 0);
    }
}
