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
fn lru_keeps_recently_used_blocks_and_counts_evictions() {
    let inner = Arc::new(CountingDevice::new(patterned_blocks(16)));
    let device: Arc<dyn BlockDevice> = inner.clone();
    let mut cache = BlockCache::with_tuning(2, 1);
    let mut buffer = [0u8; 4096];
    cache_read(&mut cache, &device, 0, &mut buffer).unwrap();
    cache_read(&mut cache, &device, 8, &mut buffer).unwrap();
    // Touch block 0 so block 1 becomes the eviction victim.
    cache_read(&mut cache, &device, 0, &mut buffer).unwrap();
    cache_read(&mut cache, &device, 16, &mut buffer).unwrap();
    assert_eq!(cache.stats().evictions, 1);
    let reads = inner.read_count();
    cache_read(&mut cache, &device, 0, &mut buffer).unwrap();
    assert_eq!(inner.read_count(), reads);
    cache_read(&mut cache, &device, 8, &mut buffer).unwrap();
    assert_eq!(inner.read_count(), reads + 1);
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

#[test]
fn dirty_entries_survive_reads_and_flush_on_eviction() {
    let inner = Arc::new(CountingDevice::new(patterned_blocks(16)));
    let device: Arc<dyn BlockDevice> = inner.clone();
    let mut cache = BlockCache::with_tuning(2, 1);

    // Fill block 0 partially (loads it once) and block 1 completely.
    cache
        .buffer_write(&device, 512, 0, &[0x11u8; 512])
        .unwrap()
        .unwrap();
    cache
        .buffer_write(&device, 512, 8, &[0x22u8; 4096])
        .unwrap()
        .unwrap();
    assert_eq!(inner.read_count(), 1);
    assert_eq!(inner.write_count(), 0);

    // A read miss for block 2 evicts dirty block 0 and writes it back.
    let mut block2 = [0u8; 4096];
    cache_read(&mut cache, &device, 16, &mut block2).unwrap();
    assert_eq!(inner.write_count(), 1);
    assert_eq!(inner.inner.snapshot(0, 512), [0x11u8; 512]);

    // Flushing writes the remaining dirty block exactly once.
    cache.flush_dirty(&device, 512).unwrap();
    assert_eq!(inner.write_count(), 2);
    assert_eq!(inner.inner.snapshot(4096, 4096), [0x22u8; 4096]);
    cache.flush_dirty(&device, 512).unwrap();
    assert_eq!(inner.write_count(), 2);
}

#[test]
fn prefetch_flushes_dirty_blocks_before_caching_the_device_snapshot() {
    let inner = Arc::new(CountingDevice::new(patterned_blocks(8)));
    let device: Arc<dyn BlockDevice> = inner.clone();
    let mut cache = BlockCache::with_tuning(2, 3);

    // Cache block 2 (device sector 16) is dirty with a partial write.
    cache
        .buffer_write(&device, 512, 16, &[0xAAu8; 512])
        .unwrap()
        .unwrap();
    assert_eq!(inner.write_count(), 0);

    // A miss on block 0 prefetches blocks 0..3; cache block 2 is evicted
    // while the prefetched blocks are installed. Its dirty data must be
    // written back before the device snapshot is inserted for block 2.
    let mut first = [0u8; 4096];
    cache_read(&mut cache, &device, 0, &mut first).unwrap();
    let mut refreshed = [0u8; 4096];
    cache_read(&mut cache, &device, 16, &mut refreshed).unwrap();
    assert_eq!(&refreshed[..512], &[0xAAu8; 512][..]);
    assert_eq!(&refreshed[512..], &[2u8; 4096 - 512][..]);
}
