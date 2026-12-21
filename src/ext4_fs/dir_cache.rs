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
use alloc::vec::Vec;

use kernel_core::sync::SpinLock;

use crate::vfs::DirEntry;

use super::inode_cache::InodeSlot;

/// Default number of cached directory entries (name -> inode slot).
///
/// Large enough for package-extraction workloads (tens of thousands of
/// entries) so the active parent directory stays cached while files are
/// created; with a smaller budget every create evicted the directory and the
/// next lookup rescanned it from disk.
pub(crate) const DEFAULT_DIR_CACHE_ENTRIES: usize = 65_536;

/// Map of child name to shared inode slot for one directory (tests and
/// complete ready listings).
#[cfg(test)]
pub(crate) type DirEntries = BTreeMap<String, Arc<InodeSlot>>;

/// Cached reference to a directory child.
///
/// A complete listing produced by `readdir` only needs the on-disk inode
/// number for each name; the `InodeSlot` and its parsed `ext4-ro::Inode` are
/// materialized lazily on the first `lookup` of that name. Entries created by
/// lookup-created handles or mutations are stored ready.
pub(crate) enum DirSlot {
    Ready(Arc<InodeSlot>),
    Pending { ino: u32 },
}

struct CachedDir {
    entries: BTreeMap<String, DirSlot>,
    tick: u64,
    /// Whether `entries` covers every on-disk name, allowing negative hits.
    complete: bool,
    /// Immutable readdir snapshot; cleared on every namespace mutation.
    listing: Option<Arc<Vec<DirEntry>>>,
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
    /// The directory contains `name` and its inode slot is ready.
    Hit(Arc<InodeSlot>),
    /// The directory contains `name` at on-disk inode `ino`; the slot must be
    /// resolved and stored with [`DirCache::resolve`].
    Pending(u32),
    /// The directory is completely cached and does not contain `name`.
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
    /// cached yet or is only partially cached and does not know `name`.
    pub(crate) fn lookup(&self, dir_ino: u32, name: &str) -> Option<DirLookup> {
        let mut state = self.state.lock();
        let tick = state.tick.wrapping_add(1);
        state.tick = tick;
        let dir = state.dirs.get_mut(&dir_ino)?;
        dir.tick = tick;
        match dir.entries.get(name) {
            Some(DirSlot::Ready(slot)) => Some(DirLookup::Hit(Arc::clone(slot))),
            Some(DirSlot::Pending { ino }) => Some(DirLookup::Pending(*ino)),
            None if dir.complete => Some(DirLookup::Absent),
            None => None,
        }
    }

    /// Return the cached readdir snapshot of a directory, if present.
    pub(crate) fn listing(&self, dir_ino: u32) -> Option<Arc<Vec<DirEntry>>> {
        let mut state = self.state.lock();
        let tick = state.tick.wrapping_add(1);
        state.tick = tick;
        let dir = state.dirs.get_mut(&dir_ino)?;
        dir.tick = tick;
        dir.listing.clone()
    }

    /// Store a complete readdir snapshot together with its name table.
    ///
    /// Ready slots already cached for names present in the snapshot are
    /// preserved; every other name becomes pending until first lookup.
    pub(crate) fn store_listing(&self, dir_ino: u32, listing: Arc<Vec<DirEntry>>) {
        let mut state = self.state.lock();
        if listing.len() > state.max_entries {
            return;
        }
        let tick = state.tick.wrapping_add(1);
        state.tick = tick;
        let mut old = state
            .dirs
            .remove(&dir_ino)
            .map(|dir| {
                state.total = state.total.saturating_sub(dir.entries.len());
                dir.entries
            })
            .unwrap_or_default();
        let mut entries = BTreeMap::new();
        for entry in listing.iter() {
            let Ok(ino) = u32::try_from(entry.ino.get()) else {
                continue;
            };
            let slot = old.remove(&entry.name).unwrap_or(DirSlot::Pending { ino });
            entries.insert(entry.name.clone(), slot);
        }
        self.install(
            &mut state,
            dir_ino,
            CachedDir {
                entries,
                tick,
                complete: true,
                listing: Some(listing),
            },
        );
    }

    /// Store the resolved inode slot for a previously pending entry.
    pub(crate) fn resolve(&self, dir_ino: u32, name: &str, slot: Arc<InodeSlot>) {
        let mut state = self.state.lock();
        let Some(dir) = state.dirs.get_mut(&dir_ino) else {
            return;
        };
        if let Some(entry) = dir.entries.get_mut(name) {
            *entry = DirSlot::Ready(slot);
        }
    }

    fn install(&self, state: &mut DirCacheState, dir_ino: u32, dir: CachedDir) {
        if let Some(previous) = state.dirs.remove(&dir_ino) {
            state.total = state.total.saturating_sub(previous.entries.len());
        }
        while state.total.saturating_add(dir.entries.len()) > state.max_entries
            && !state.dirs.is_empty()
        {
            let victim = state
                .dirs
                .iter()
                .min_by_key(|(ino, candidate)| (candidate.tick, **ino))
                .map(|(ino, _)| *ino);
            let Some(victim) = victim else {
                break;
            };
            if let Some(removed) = state.dirs.remove(&victim) {
                state.total = state.total.saturating_sub(removed.entries.len());
            }
        }
        state.total = state.total.saturating_add(dir.entries.len());
        state.dirs.insert(dir_ino, dir);
    }

    /// Insert a complete directory listing with ready inode slots, evicting
    /// least-recently-used directories when the entry budget is exceeded.
    ///
    /// A directory larger than the whole budget is not cached.
    #[cfg(test)]
    pub(crate) fn insert(&self, dir_ino: u32, entries: DirEntries) {
        let mut state = self.state.lock();
        if entries.len() > state.max_entries {
            return;
        }
        let tick = state.tick.wrapping_add(1);
        state.tick = tick;
        let entries = entries
            .into_iter()
            .map(|(name, slot)| (name, DirSlot::Ready(slot)))
            .collect();
        self.install(
            &mut state,
            dir_ino,
            CachedDir {
                entries,
                tick,
                complete: true,
                listing: None,
            },
        );
    }

    /// Insert a complete directory listing with on-disk inode numbers only.
    ///
    /// Inode slots are created lazily when each name is looked up.
    #[cfg(test)]
    pub(crate) fn insert_pending(&self, dir_ino: u32, entries: BTreeMap<String, u32>) {
        let mut state = self.state.lock();
        if entries.len() > state.max_entries {
            return;
        }
        let tick = state.tick.wrapping_add(1);
        state.tick = tick;
        let entries = entries
            .into_iter()
            .map(|(name, ino)| (name, DirSlot::Pending { ino }))
            .collect();
        self.install(
            &mut state,
            dir_ino,
            CachedDir {
                entries,
                tick,
                complete: true,
                listing: None,
            },
        );
    }

    /// Update one cached directory entry after a create/link operation.
    ///
    /// If the directory is not cached this is a no-op; if inserting would
    /// exceed the entry budget the directory is invalidated so a later lookup
    /// reloads a consistent listing instead of returning a false absence.
    pub(crate) fn insert_entry(&self, dir_ino: u32, name: &str, slot: Arc<InodeSlot>) {
        let mut state = self.state.lock();
        let max = state.max_entries;
        let Some(existing) = state.dirs.get(&dir_ino) else {
            return;
        };
        let replacing = existing.entries.contains_key(name);
        if !replacing && state.total >= max {
            // Evict least-recently-used *other* directories instead of
            // dropping the directory currently being populated. Dropping it
            // forced every following create to rescan the whole directory.
            while state.total >= max {
                let victim = state
                    .dirs
                    .iter()
                    .filter(|(ino, _)| **ino != dir_ino)
                    .min_by_key(|(ino, candidate)| (candidate.tick, **ino))
                    .map(|(ino, _)| *ino);
                let Some(victim) = victim else {
                    break;
                };
                if let Some(removed) = state.dirs.remove(&victim) {
                    state.total = state.total.saturating_sub(removed.entries.len());
                }
            }
            if state.total >= max {
                if let Some(removed) = state.dirs.remove(&dir_ino) {
                    state.total = state.total.saturating_sub(removed.entries.len());
                }
                return;
            }
        }
        let tick = state.tick.wrapping_add(1);
        state.tick = tick;
        let Some(dir) = state.dirs.get_mut(&dir_ino) else {
            return;
        };
        let added = dir
            .entries
            .insert(String::from(name), DirSlot::Ready(slot))
            .is_none();
        dir.listing = None;
        dir.tick = tick;
        if added {
            state.total = state.total.saturating_add(1);
        }
    }

    /// Insert one ready entry into a partial cache for a directory that did
    /// not have a cached listing yet.
    pub(crate) fn insert_partial_entry(&self, dir_ino: u32, name: &str, slot: Arc<InodeSlot>) {
        let mut state = self.state.lock();
        let max = state.max_entries;
        if state.dirs.contains_key(&dir_ino) {
            drop(state);
            self.insert_entry(dir_ino, name, slot);
            return;
        }
        if max == 0 {
            return;
        }
        let tick = state.tick.wrapping_add(1);
        state.tick = tick;
        let mut entries = BTreeMap::new();
        entries.insert(String::from(name), DirSlot::Ready(slot));
        self.install(
            &mut state,
            dir_ino,
            CachedDir {
                entries,
                tick,
                complete: false,
                listing: None,
            },
        );
    }

    /// Remove one cached directory entry after an unlink/rmdir operation.
    pub(crate) fn remove_entry(&self, dir_ino: u32, name: &str) {
        let mut state = self.state.lock();
        let tick = state.tick.wrapping_add(1);
        let Some(dir) = state.dirs.get_mut(&dir_ino) else {
            return;
        };
        let removed = dir.entries.remove(name).is_some();
        if removed {
            dir.listing = None;
            dir.tick = tick;
        }
        if removed {
            state.tick = tick;
            state.total = state.total.saturating_sub(1);
        }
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
    #[test]
    fn single_entry_updates_keep_cache_coherent() {
        let cache = DirCache::with_capacity(4);
        cache.insert(10, entries(&[("a", 11)]));
        cache.insert_entry(10, "b", slot(12));
        assert!(matches!(cache.lookup(10, "a"), Some(DirLookup::Hit(_))));
        assert!(matches!(cache.lookup(10, "b"), Some(DirLookup::Hit(_))));
        assert_eq!(cache.cached_entries(), 2);
        cache.remove_entry(10, "a");
        assert!(matches!(cache.lookup(10, "a"), Some(DirLookup::Absent)));
        assert_eq!(cache.cached_entries(), 1);
        // Full budget invalidates instead of caching a partial view.
        cache.insert_entry(10, "c", slot(13));
        cache.insert_entry(10, "d", slot(14));
        cache.insert_entry(10, "e", slot(15));
        assert_eq!(cache.cached_entries(), 4);
        cache.insert_entry(10, "overflow", slot(16));
        assert_eq!(cache.cached_entries(), 0);
        assert!(cache.lookup(10, "a").is_none());
    }

    #[test]
    fn pending_entries_resolve_lazily_and_partial_cache_has_no_absences() {
        let cache = DirCache::with_capacity(4);
        let mut pending = BTreeMap::new();
        pending.insert(String::from("a"), 11u32);
        pending.insert(String::from("b"), 12u32);
        cache.insert_pending(10, pending);
        assert!(matches!(
            cache.lookup(10, "a"),
            Some(DirLookup::Pending(11))
        ));
        cache.resolve(10, "b", slot(12));
        assert!(matches!(cache.lookup(10, "b"), Some(DirLookup::Hit(_))));
        assert!(matches!(
            cache.lookup(10, "missing"),
            Some(DirLookup::Absent)
        ));

        let partial = DirCache::with_capacity(4);
        partial.insert_partial_entry(20, "only", slot(21));
        assert!(matches!(
            partial.lookup(20, "only"),
            Some(DirLookup::Hit(_))
        ));
        // A partial listing must not report names it never saw as absent.
        assert!(partial.lookup(20, "other").is_none());
        partial.insert_entry(20, "added", slot(22));
        assert!(matches!(
            partial.lookup(20, "added"),
            Some(DirLookup::Hit(_))
        ));
    }
}
