//! Per-mount 4 KiB block cache for the ext4 adapter.
//!
//! The cache sits between the `ext4-ro` parser and the kernel
//! [`BlockDevice`]. It is an LRU-bounded map of 4 KiB entries keyed by the
//! byte offset divided by 4096, shared by every inode of one mount because
//! the single [`super::Ext4Device`] lives inside the mount's `SpinLock`.
//!
//! A miss fills the requested 4 KiB block together with a run of physically
//! contiguous blocks in one device request (read-ahead). The requested data is
//! copied from the scratch buffer before inserting the prefetched blocks, so a
//! small budget can never lose the requested block to a later eviction. When
//! the larger read fails near the end of the device the cache falls back to a
//! single 4 KiB request. Writes served through the cache are buffered in the
//! affected entries and marked dirty: reads inside the same filesystem
//! operation observe the updated bytes directly, repeated updates to one block
//! merge, and [`BlockCache::flush_dirty`] (called from the device barrier at
//! the end of every mutation) writes contiguous dirty runs in one request.
//! Large bulk writes and direct writes mirror their bytes into cached entries
//! with [`BlockCache::update_range`] so the cache never serves stale data.
//!
//! The cache is best-effort: if the geometry is not a divisor of 4 KiB (for
//! example a device with 8 KiB logical blocks) or an allocation fails, the
//! adapter bypasses the cache and forwards the request unchanged.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_core::{KernelError, KernelResult};

use crate::block::BlockDevice;

/// Size of one cached block.
pub(crate) const CACHE_BLOCK_SIZE: usize = 4096;
/// Default number of entries: 2048 * 4 KiB = 8 MiB per mount.
pub(crate) const DEFAULT_CACHE_ENTRIES: usize = 512;
/// Number of 4 KiB blocks fetched in one read-ahead request (128 KiB).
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
    /// Entries dropped to stay within the LRU capacity.
    pub(crate) evictions: u64,
}

struct CacheEntry {
    data: Vec<u8>,
    last_used: u64,
    dirty: bool,
}

/// LRU-bounded cache of 4 KiB device blocks.
pub(crate) struct BlockCache {
    entries: BTreeMap<u64, CacheEntry>,
    evictable: BTreeSet<(u64, u64)>,
    dirty: BTreeSet<u64>,
    capacity: usize,
    prefetch: usize,
    scratch: Vec<u8>,
    clock: u64,
    stats: BlockCacheStats,
}

impl BlockCache {
    pub(crate) fn new() -> Self {
        Self::with_tuning(DEFAULT_CACHE_ENTRIES, DEFAULT_PREFETCH_BLOCKS)
    }

    pub(crate) fn with_tuning(capacity: usize, prefetch: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            evictable: BTreeSet::new(),
            dirty: BTreeSet::new(),
            capacity: capacity.max(1),
            prefetch: prefetch.max(1),
            scratch: Vec::new(),
            clock: 0,
            stats: BlockCacheStats::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> BlockCacheStats {
        self.stats
    }

    fn next_clock(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    /// A 4 KiB cache block can be assembled from whole device blocks only when
    /// the device block size divides 4096.
    fn geometry_supported(device_block_size: u32) -> bool {
        let size = device_block_size as usize;
        size != 0 && size <= CACHE_BLOCK_SIZE && CACHE_BLOCK_SIZE.is_multiple_of(size)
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
        let stamp = self.next_clock();
        let mut previous = None;
        if let Some(entry) = self.entries.get_mut(&block_index) {
            let source = entry
                .data
                .get(within..within + out.len())
                .ok_or(KernelError::Corrupted)?;
            out.copy_from_slice(source);
            previous = Some(entry.last_used);
            entry.last_used = stamp;
        }
        if let Some(previous) = previous {
            self.evictable.remove(&(previous, block_index));
            self.evictable.insert((stamp, block_index));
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
            .min(self.capacity)
            .min(usize::MAX / CACHE_BLOCK_SIZE);
        let prefetch_bytes = prefetch * CACHE_BLOCK_SIZE;
        if !self.ensure_scratch(prefetch_bytes) {
            return Err(KernelError::NoMemory);
        }

        if prefetch > 1
            && let Some(end) = block_index.checked_add(prefetch as u64)
            && self.dirty.range(block_index..end).next().is_some()
        {
            self.flush_dirty(inner, device_block_size)?;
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

        let source = self
            .scratch
            .get(within..within + out.len())
            .ok_or(KernelError::Corrupted)?;
        out.copy_from_slice(source);

        let mut entry_buffer = [0u8; CACHE_BLOCK_SIZE];
        for index in 0..loaded_count {
            let block = match block_index.checked_add(index as u64) {
                Some(block) => block,
                None => break,
            };
            let start = index * CACHE_BLOCK_SIZE;
            let Some(bytes) = self.scratch.get(start..start + CACHE_BLOCK_SIZE) else {
                break;
            };
            entry_buffer.copy_from_slice(bytes);
            let _ = self.insert_entry(inner, device_block_size, block, &entry_buffer)?;
        }
        Ok(())
    }

    fn insert_entry(
        &mut self,
        inner: &Arc<dyn BlockDevice>,
        device_block_size: u32,
        block: u64,
        bytes: &[u8],
    ) -> KernelResult<bool> {
        if bytes.len() != CACHE_BLOCK_SIZE {
            return Ok(false);
        }
        let stamp = self.next_clock();
        if let Some(entry) = self.entries.get_mut(&block) {
            if entry.data.len() != CACHE_BLOCK_SIZE {
                return Ok(false);
            }
            if entry.dirty {
                // A dirty entry holds newer bytes than the device; keep it.
                return Ok(true);
            }
            entry.data.copy_from_slice(bytes);
            let previous = entry.last_used;
            entry.last_used = stamp;
            self.evictable.remove(&(previous, block));
            self.evictable.insert((stamp, block));
            return Ok(true);
        }
        let mut data = Vec::new();
        if data.try_reserve_exact(CACHE_BLOCK_SIZE).is_err() {
            return Ok(false);
        }
        data.extend_from_slice(bytes);
        while self.entries.len() >= self.capacity {
            let Some((_, victim)) = self.evictable.pop_first() else {
                break;
            };
            let Some(entry) = self.entries.remove(&victim) else {
                continue;
            };
            if entry.dirty {
                let first = match Self::first_device_block(victim, device_block_size) {
                    Some(first) => first,
                    None => return Err(KernelError::InvalidArgument),
                };
                inner
                    .write_blocks(first, &entry.data)
                    .map_err(|_| KernelError::Io)?;
                self.dirty.remove(&victim);
            }
            self.stats.evictions = self.stats.evictions.saturating_add(1);
        }
        self.entries.insert(
            block,
            CacheEntry {
                data,
                last_used: stamp,
                dirty: false,
            },
        );
        self.evictable.insert((stamp, block));
        Ok(true)
    }

    /// First device block backing cache block `block_index`.
    fn first_device_block(block_index: u64, device_block_size: u32) -> Option<u64> {
        if !Self::geometry_supported(device_block_size) {
            return None;
        }
        let blocks_per_cache = (CACHE_BLOCK_SIZE / device_block_size as usize) as u64;
        block_index.checked_mul(blocks_per_cache)
    }

    /// Buffer a small device write in the 4 KiB cache and mark the affected
    /// entries dirty. Returns `None` when the geometry is unsupported so the
    /// adapter can forward the request to the device.
    pub(crate) fn buffer_write(
        &mut self,
        inner: &Arc<dyn BlockDevice>,
        device_block_size: u32,
        first: u64,
        buf: &[u8],
    ) -> Option<KernelResult<()>> {
        if !Self::geometry_supported(device_block_size) {
            return None;
        }
        if buf.is_empty() {
            return Some(Ok(()));
        }
        let byte_offset = match first.checked_mul(u64::from(device_block_size)) {
            Some(offset) => offset,
            None => return Some(Err(KernelError::InvalidArgument)),
        };
        let Some(end) = byte_offset.checked_add(buf.len() as u64) else {
            return Some(Err(KernelError::InvalidArgument));
        };
        let mut cursor = byte_offset;
        while cursor < end {
            let block_index = cursor / CACHE_BLOCK_SIZE as u64;
            let within = (cursor % CACHE_BLOCK_SIZE as u64) as usize;
            let remaining = usize::try_from(end - cursor).unwrap_or(usize::MAX);
            let take = core::cmp::min(CACHE_BLOCK_SIZE - within, remaining);
            let src_start = usize::try_from(cursor - byte_offset).unwrap_or(usize::MAX);
            let Some(src_end) = src_start.checked_add(take) else {
                return Some(Err(KernelError::InvalidArgument));
            };
            let Some(source) = buf.get(src_start..src_end) else {
                return Some(Err(KernelError::InvalidArgument));
            };
            if !self.entries.contains_key(&block_index) {
                let mut data = Vec::new();
                if data.try_reserve_exact(CACHE_BLOCK_SIZE).is_err() {
                    return Some(Err(KernelError::NoMemory));
                }
                data.resize(CACHE_BLOCK_SIZE, 0);
                if within != 0 || take != CACHE_BLOCK_SIZE {
                    let Some(first_device) =
                        Self::first_device_block(block_index, device_block_size)
                    else {
                        return Some(Err(KernelError::InvalidArgument));
                    };
                    if inner.read_blocks(first_device, &mut data).is_err() {
                        return Some(Err(KernelError::Io));
                    }
                }
                let stamp = self.next_clock();
                while self.entries.len() >= self.capacity {
                    let Some((_, victim)) = self.evictable.pop_first() else {
                        break;
                    };
                    let Some(entry) = self.entries.remove(&victim) else {
                        continue;
                    };
                    if entry.dirty {
                        let Some(victim_first) =
                            Self::first_device_block(victim, device_block_size)
                        else {
                            return Some(Err(KernelError::InvalidArgument));
                        };
                        if inner.write_blocks(victim_first, &entry.data).is_err() {
                            let previous = entry.last_used;
                            self.entries.insert(victim, entry);
                            self.evictable.insert((previous, victim));
                            return Some(Err(KernelError::Io));
                        }
                        self.dirty.remove(&victim);
                    }
                    self.stats.evictions = self.stats.evictions.saturating_add(1);
                }
                self.entries.insert(
                    block_index,
                    CacheEntry {
                        data,
                        last_used: stamp,
                        dirty: false,
                    },
                );
                self.evictable.insert((stamp, block_index));
            }
            let stamp = self.next_clock();
            let Some(entry) = self.entries.get_mut(&block_index) else {
                return Some(Err(KernelError::Corrupted));
            };
            let Some(destination) = entry.data.get_mut(within..within + take) else {
                return Some(Err(KernelError::Corrupted));
            };
            destination.copy_from_slice(source);
            entry.dirty = true;
            let previous = entry.last_used;
            entry.last_used = stamp;
            self.evictable.remove(&(previous, block_index));
            self.evictable.insert((stamp, block_index));
            self.dirty.insert(block_index);
            cursor += take as u64;
        }
        Some(Ok(()))
    }

    /// Flush every dirty entry to the device, merging contiguous blocks into
    /// one request. Dirty flags are cleared only after a successful write.
    pub(crate) fn flush_dirty(
        &mut self,
        inner: &Arc<dyn BlockDevice>,
        device_block_size: u32,
    ) -> KernelResult<()> {
        if self.dirty.is_empty() {
            return Ok(());
        }
        if !Self::geometry_supported(device_block_size) {
            return Err(KernelError::InvalidArgument);
        }
        const MAX_RUN_BLOCKS: usize = 64;
        let keys: Vec<u64> = self.dirty.iter().copied().collect();
        let mut index = 0usize;
        while index < keys.len() {
            let start = keys[index];
            let mut run = 1usize;
            while run < MAX_RUN_BLOCKS
                && index + run < keys.len()
                && keys[index + run] == start + run as u64
            {
                run += 1;
            }
            let bytes = run.saturating_mul(CACHE_BLOCK_SIZE);
            let mut buffer = Vec::new();
            buffer
                .try_reserve_exact(bytes)
                .map_err(|_| KernelError::NoMemory)?;
            buffer.resize(bytes, 0);
            for offset in 0..run {
                let key = start + offset as u64;
                let entry = self.entries.get(&key).ok_or(KernelError::Corrupted)?;
                let slice = buffer
                    .get_mut(offset * CACHE_BLOCK_SIZE..(offset + 1) * CACHE_BLOCK_SIZE)
                    .ok_or(KernelError::Corrupted)?;
                slice.copy_from_slice(&entry.data);
            }
            let first = Self::first_device_block(start, device_block_size)
                .ok_or(KernelError::InvalidArgument)?;
            inner
                .write_blocks(first, &buffer)
                .map_err(|_| KernelError::Io)?;
            for offset in 0..run {
                let key = start + offset as u64;
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.dirty = false;
                }
                self.dirty.remove(&key);
            }
            index += run;
        }
        Ok(())
    }

    /// Number of cache blocks with pending writeback.
    pub(crate) fn dirty_count(&self) -> usize {
        self.dirty.len()
    }

    /// Whether any dirty entry overlaps `[byte_offset, byte_offset + len)`.
    pub(crate) fn has_dirty_in_range(&self, byte_offset: u64, len: usize) -> bool {
        if len == 0 || self.dirty.is_empty() {
            return false;
        }
        let Some(end) = byte_offset.checked_add(len as u64) else {
            return true;
        };
        let first = byte_offset / CACHE_BLOCK_SIZE as u64;
        let last = (end - 1) / CACHE_BLOCK_SIZE as u64;
        self.dirty.range(first..=last).next().is_some()
    }

    /// Patch every cached block overlapping `[byte_offset, byte_offset + len)`
    /// with the bytes that were just written through to the device.
    ///
    /// Blocks that are not cached stay absent; the next read fetches the
    /// updated contents from the device. Updating cached entries instead of
    /// dropping them keeps metadata blocks resident across the read-modify-
    /// write cycles of one filesystem operation.
    pub(crate) fn update_range(&mut self, byte_offset: u64, data: &[u8]) {
        if data.is_empty() || self.entries.is_empty() {
            return;
        }
        let Some(end) = byte_offset.checked_add(data.len() as u64) else {
            self.invalidate_all();
            return;
        };
        let first = byte_offset / CACHE_BLOCK_SIZE as u64;
        let last = (end - 1) / CACHE_BLOCK_SIZE as u64;
        let mut cursor = byte_offset;
        for block in first..=last {
            let block_start = block.saturating_mul(CACHE_BLOCK_SIZE as u64);
            let block_end = block_start.saturating_add(CACHE_BLOCK_SIZE as u64);
            let copy_start = cursor.max(block_start);
            let copy_end = end.min(block_end);
            if copy_start >= copy_end {
                continue;
            }
            let src_start = (copy_start - byte_offset) as usize;
            let dst_start = (copy_start - block_start) as usize;
            let count = (copy_end - copy_start) as usize;
            let stamp = self.next_clock();
            if let Some(entry) = self.entries.get_mut(&block) {
                let Some(src) = data.get(src_start..src_start + count) else {
                    continue;
                };
                let Some(dst) = entry.data.get_mut(dst_start..dst_start + count) else {
                    continue;
                };
                dst.copy_from_slice(src);
                let previous = entry.last_used;
                entry.last_used = stamp;
                self.evictable.remove(&(previous, block));
                self.evictable.insert((stamp, block));
            }
            cursor = copy_end;
        }
    }

    /// Invalidate every cached block overlapping `[byte_offset, byte_offset + len)`.
    #[cfg(test)]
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
        let keys: Vec<u64> = self
            .entries
            .range(first..=last)
            .map(|(block, _)| *block)
            .collect();
        let mut removed = 0u64;
        for block in keys {
            if let Some(entry) = self.entries.remove(&block) {
                self.evictable.remove(&(entry.last_used, block));
                self.dirty.remove(&block);
                removed = removed.saturating_add(1);
            }
        }
        self.stats.invalidations = self.stats.invalidations.saturating_add(removed);
    }

    pub(crate) fn invalidate_all(&mut self) {
        for (block, entry) in self.entries.iter() {
            let _ = self.evictable.remove(&(entry.last_used, *block));
        }
        self.entries.clear();
        self.evictable.clear();
        self.dirty.clear();
    }
}

impl Default for BlockCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
