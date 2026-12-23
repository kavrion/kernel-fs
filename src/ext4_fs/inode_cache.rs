//! Per-mount cache of parsed `ext4-ro` inodes.
//!
//! Every live [`super::Ext4Inode`] shares an [`InodeSlot`] selected by inode
//! number from a mount-wide table. The slot owns the last parsed
//! `ext4_ro::Inode` plus a lock-free copy of its size, so `read` never has to
//! re-read and re-parse the inode table block, and all handles of one inode
//! observe `write`/`truncate` updates (extents, size and timestamps) through
//! the same slot. Slots are removed when the last `Ext4Inode` handle of that
//! inode is dropped, keeping the cache bounded by the number of live handles;
//! a later lookup reads the inode from disk again and refreshes the slot from
//! that authoritative copy.

use alloc::collections::BTreeMap;
use alloc::sync::{Arc, Weak};
use core::sync::atomic::{AtomicU64, Ordering};

use ext4_ro::Inode;
use kernel_core::sync::SpinLock;

/// Shared parsed state of one inode number.
pub(crate) struct InodeSlot {
    inode: SpinLock<Inode>,
    size: AtomicU64,
    cache_key: u64,
}

impl InodeSlot {
    fn new(inode: &Inode) -> Self {
        Self {
            inode: SpinLock::new(inode.clone()),
            size: AtomicU64::new(inode.size),
            cache_key: (u64::from(inode.generation) << 32) | u64::from(inode.ino),
        }
    }

    /// Snapshot the current inode for one `read_at` call.
    pub(crate) fn snapshot(&self) -> Inode {
        self.inode.lock().clone()
    }

    /// On-disk inode number of this slot.
    pub(crate) fn ino(&self) -> u32 {
        self.inode.lock().ino
    }

    /// Stable page-cache and identity key for this inode instance.
    pub(crate) fn cache_key(&self) -> u64 {
        self.cache_key
    }

    /// Size cached separately so `Inode::size()` stays lock-free.
    pub(crate) fn size(&self) -> u64 {
        self.size.load(Ordering::Relaxed)
    }

    pub(crate) fn mode(&self) -> u32 {
        u32::from(self.inode.lock().mode)
    }

    pub(crate) fn uid(&self) -> u32 {
        self.inode.lock().uid
    }

    pub(crate) fn gid(&self) -> u32 {
        self.inode.lock().gid
    }

    pub(crate) fn atime(&self) -> u32 {
        self.inode.lock().atime
    }

    pub(crate) fn mtime(&self) -> u32 {
        self.inode.lock().mtime
    }

    pub(crate) fn ctime(&self) -> u32 {
        self.inode.lock().ctime
    }

    pub(crate) fn links_count(&self) -> u32 {
        u32::from(self.inode.lock().links_count)
    }

    pub(crate) fn blocks(&self) -> u64 {
        self.inode.lock().blocks
    }

    pub(crate) fn device_number(&self) -> u64 {
        self.inode.lock().device_number()
    }

    /// Replace the cached copy after a lookup or a mutation.
    pub(crate) fn update(&self, inode: &Inode) {
        let mut guard = self.inode.lock();
        *guard = inode.clone();
        self.size.store(inode.size, Ordering::Relaxed);
    }
}

/// Per-mount table of live inode slots, keyed by on-disk inode number.
///
/// The table keeps weak references so the directory cache and open handles
/// own the slots; entries are pruned when the last owner drops or replaced on
/// the next lookup.
pub(crate) type InodeCache = Arc<SpinLock<BTreeMap<u32, Weak<InodeSlot>>>>;

/// Create the empty inode table of a new mount.
pub(crate) fn new_cache() -> InodeCache {
    Arc::new(SpinLock::new(BTreeMap::new()))
}

/// Return the shared slot for `inode`, refreshing it from the parsed copy.
///
/// A fresh lookup is authoritative on disk, so an existing slot is updated
/// instead of keeping older metadata that may have changed through another
/// handle (link counts, timestamps or namespace operations).
pub(crate) fn acquire(cache: &InodeCache, inode: &Inode) -> Arc<InodeSlot> {
    let mut map = cache.lock();
    if let Some(slot) = map.get(&inode.ino).and_then(Weak::upgrade) {
        slot.update(inode);
        return slot;
    }
    let slot = Arc::new(InodeSlot::new(inode));
    map.insert(inode.ino, Arc::downgrade(&slot));
    slot
}

/// Drop the table entry when the last handle of one inode goes away.
pub(crate) fn release(cache: &InodeCache, ino: u32, slot: &Arc<InodeSlot>) {
    let mut map = cache.lock();
    let matches = map
        .get(&ino)
        .and_then(Weak::upgrade)
        .is_some_and(|entry| Arc::ptr_eq(&entry, slot));
    // Only the dropping handle owns the slot: no directory cache or other
    // handle keeps it alive, so the weak entry can be dropped now.
    if matches && Arc::strong_count(slot) == 1 {
        map.remove(&ino);
    }
}

/// Drop the table entry of one inode after it was freed.
pub(crate) fn remove(cache: &InodeCache, ino: u32, slot: Option<&Arc<InodeSlot>>) {
    let mut map = cache.lock();
    if let Some(slot) = slot {
        let matches = map
            .get(&ino)
            .and_then(Weak::upgrade)
            .is_some_and(|entry| Arc::ptr_eq(&entry, slot));
        if matches {
            map.remove(&ino);
        }
        return;
    }
    map.remove(&ino);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inode(ino: u32, size: u64) -> Inode {
        Inode {
            ino,
            mode: 0o100644,
            uid: 1000,
            gid: 1000,
            size,
            atime: 10,
            ctime: 11,
            mtime: 12,
            dtime: 0,
            links_count: 1,
            blocks: 0,
            flags: 0,
            generation: 0,
            file_acl: 0,
            block: [0u8; 60],
            extra_isize: 32,
            projid: 0,
        }
    }

    #[test]
    fn slots_are_shared_and_refreshed_per_inode() {
        let cache = new_cache();
        let first = acquire(&cache, &inode(13, 0));
        let second = acquire(&cache, &inode(13, 4096));
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.size(), 4096);
        assert_eq!(second.snapshot().size, 4096);
        assert_eq!(cache.lock().len(), 1);

        let other = acquire(&cache, &inode(14, 7));
        assert!(!Arc::ptr_eq(&first, &other));
        assert_eq!(cache.lock().len(), 2);
    }

    #[test]
    fn updates_are_visible_to_every_handle_and_keep_size_in_sync() {
        let cache = new_cache();
        let first = acquire(&cache, &inode(13, 0));
        let second = acquire(&cache, &inode(13, 0));
        let mut updated = inode(13, 1234);
        updated.mtime = 99;
        updated.ctime = 100;
        first.update(&updated);

        assert_eq!(second.size(), 1234);
        assert_eq!(second.mtime(), 99);
        assert_eq!(second.ctime(), 100);
        assert_eq!(second.snapshot().size, 1234);
    }

    #[test]
    fn release_drops_the_entry_only_for_the_last_handle() {
        let cache = new_cache();
        let slot = acquire(&cache, &inode(13, 0));
        let handle = Arc::clone(&slot);
        // map + slot + handle: another handle still owns the slot.
        release(&cache, 13, &slot);
        assert!(cache.lock().contains_key(&13));
        drop(handle);
        // map + slot: the handle being dropped is the last one.
        release(&cache, 13, &slot);
        assert!(!cache.lock().contains_key(&13));
        let fresh = acquire(&cache, &inode(13, 5));
        assert_eq!(fresh.size(), 5);
        assert_eq!(cache.lock().len(), 1);
    }
}
