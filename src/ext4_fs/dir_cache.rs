//! Per-mount directory entry cache for the ext4 adapter.
//!
//! Directory lookups in `ext4-ro` read and scan the whole directory data for
//! every component. The cache maps each cached directory inode to its
//! `name -> InodeSlot` table so repeated path walks (stat, open, chmod,
//! symlink resolution) become bounded map lookups. Entries hold the shared
//! [`super::inode_cache::InodeSlot`] so metadata updates through a live handle
//! stay coherent with cached directory entries.
//!
//! Memory is bounded by a global entry budget with least-recently-used
//! directory eviction. Mutations invalidate the affected parent directory.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;

use kernel_core::sync::SpinLock;

use super::inode_cache::InodeSlot;

/// Default number of cached directory entries (name -> inode slot).
pub(crate) const DEFAULT_DIR_CACHE_ENTRIES: usize = 16_384;

/// Map of child name to shared inode slot for one directory.
pub(crate) type DirEntries = BTreeMap<String, Arc<InodeSlot>>;

struct CachedDir {
    entries: DirEntries,
    tick: u64,
}

struct DirCacheState {
    dirs: BTreeMap<u32, CachedDir>,
    total: usize,
    tick: u64,
    max_entries: usize,
}

/// Per-mount bounded directory entry cache.
#[derive(Clone)]
pub(crate) struct DirCache {
    state: Arc<SpinLock<DirCacheState>>,
}

/// Result of consulting the cache for one `(dir_ino, name)` pair.
pub(crate) enum DirLookup {
    /// The directory is cached and contains `name`.
    Hit(Arc<InodeSlot>),
    /// The directory is cached and does not contain `name`.
    Absent,
}

impl DirCache {
    pub(crate) fn new() -> Self {
        Self::with_capacity(DEFAULT_DIR_CACHE_ENTRIES)
    }

    pub(crate) fn with_capacity(max_entries: usize) -> Self {
        Self {
            state: Arc::new(SpinLock::new(DirCacheState {
                dirs: BTreeMap::new(),
                total: 0,
                tick: 0,
                max_entries: max_entries.max(1),
            })),
        }
    }

    /// Look up `name` in a cached directory; `None` means the directory is not
    /// cached yet.
    pub(crate) fn lookup(&self, dir_ino: u32, name: &str) -> Option<DirLookup> {
        let mut state = self.state.lock();
        let tick = state.tick.wrapping_add(1);
        state.tick = tick;
        let dir = state.dirs.get_mut(&dir_ino)?;
        dir.tick = tick;
        match dir.entries.get(name) {
            Some(slot) => Some(DirLookup::Hit(Arc::clone(slot))),
            None => Some(DirLookup::Absent),
        }
    }

    /// Insert a complete directory listing, evicting least-recently-used
    /// directories when the entry budget is exceeded.
    ///
    /// A directory larger than the whole budget is not cached.
    pub(crate) fn insert(&self, dir_ino: u32, entries: DirEntries) {
        let mut state = self.state.lock();
        let max = state.max_entries;
        if entries.len() > max {
            return;
        }
        let tick = state.tick.wrapping_add(1);
        state.tick = tick;
        if let Some(previous) = state.dirs.remove(&dir_ino) {
            state.total = state.total.saturating_sub(previous.entries.len());
        }
        while state.total.saturating_add(entries.len()) > max && !state.dirs.is_empty() {
            let victim = state
                .dirs
                .iter()
                .min_by_key(|(ino, dir)| (dir.tick, **ino))
                .map(|(ino, _)| *ino);
            let Some(victim) = victim else {
                break;
            };
            if let Some(removed) = state.dirs.remove(&victim) {
                state.total = state.total.saturating_sub(removed.entries.len());
            }
        }
        state.total = state.total.saturating_add(entries.len());
        state.dirs.insert(dir_ino, CachedDir { entries, tick });
    }

    /// Drop the cached listing of one directory after a mutation.
    pub(crate) fn invalidate(&self, dir_ino: u32) {
        let mut state = self.state.lock();
        if let Some(removed) = state.dirs.remove(&dir_ino) {
            state.total = state.total.saturating_sub(removed.entries.len());
        }
    }

    #[cfg(test)]
    pub(crate) fn cached_entries(&self) -> usize {
        self.state.lock().total
    }

    #[cfg(test)]
    pub(crate) fn cached_dirs(&self) -> usize {
        self.state.lock().dirs.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ext4_ro::Inode;

    fn slot(ino: u32) -> Arc<InodeSlot> {
        let inode = Inode {
            ino,
            mode: 0o100644,
            uid: 0,
            gid: 0,
            size: 0,
            atime: 0,
            ctime: 0,
            mtime: 0,
            dtime: 0,
            links_count: 1,
            blocks: 0,
            flags: 0,
            generation: 0,
            file_acl: 0,
            block: [0u8; 60],
            extra_isize: 32,
            projid: 0,
        };
        // Tests construct a slot directly through the cache's inode helper.
        // `InodeSlot::new` is private to the parent module; use `acquire`.
        super::super::inode_cache::acquire(&super::super::inode_cache::new_cache(), &inode)
    }

    fn entries(names: &[(&str, u32)]) -> DirEntries {
        let mut map = DirEntries::new();
        for (name, ino) in names {
            map.insert(String::from(*name), slot(*ino));
        }
        map
    }

    #[test]
    fn hit_absent_and_uncached_are_distinguished() {
        let cache = DirCache::new();
        assert!(cache.lookup(10, "a").is_none());
        cache.insert(10, entries(&[("a", 11)]));
        assert!(matches!(cache.lookup(10, "a"), Some(DirLookup::Hit(_))));
        assert!(matches!(cache.lookup(10, "b"), Some(DirLookup::Absent)));
        assert!(cache.lookup(11, "a").is_none());
    }

    #[test]
    fn invalidation_removes_the_directory_and_its_budget() {
        let cache = DirCache::with_capacity(4);
        cache.insert(10, entries(&[("a", 11), ("b", 12)]));
        assert_eq!(cache.cached_entries(), 2);
        cache.invalidate(10);
        assert_eq!(cache.cached_entries(), 0);
        assert!(cache.lookup(10, "a").is_none());
    }

    #[test]
    fn eviction_respects_the_global_budget_with_lru_order() {
        let cache = DirCache::with_capacity(4);
        cache.insert(10, entries(&[("a", 11), ("b", 12)]));
        cache.insert(20, entries(&[("c", 21), ("d", 22)]));
        assert_eq!(cache.cached_entries(), 4);
        // Touch directory 10 so directory 20 becomes the oldest.
        let _ = cache.lookup(10, "a");
        cache.insert(30, entries(&[("e", 31), ("f", 32)]));
        assert_eq!(cache.cached_entries(), 4);
        assert!(cache.lookup(10, "a").is_some());
        assert!(cache.lookup(20, "c").is_none());
        assert!(cache.lookup(30, "e").is_some());
    }

    #[test]
    fn a_directory_larger_than_the_budget_is_not_cached() {
        let cache = DirCache::with_capacity(2);
        cache.insert(10, entries(&[("a", 11), ("b", 12), ("c", 13)]));
        assert_eq!(cache.cached_dirs(), 0);
        assert!(cache.lookup(10, "a").is_none());
    }
}
