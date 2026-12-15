//! In-memory metadata overrides for mounted ext4 inodes.
//!
//! `ext4-ro` does not expose an inode metadata mutation primitive, so
//! `set_mode`/`set_owner`/`set_times` on a writable mount are recorded in a
//! per-mount table keyed by inode number. Every [`super::Ext4Inode`] created
//! by that mount shares the table, which keeps the overrides visible across
//! new lookups and hard links of the same inode. The table is owned by
//! [`super::Ext4Fs`] and disappears when the filesystem instance is dropped;
//! nothing is written to the underlying block device.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;

use kernel_abi::structs::Timespec;
use kernel_core::sync::SpinLock;

use crate::vfs::S_IFMT;

/// Shared override table for one ext4 mount, keyed by on-disk inode number.
pub(crate) type MetaOverrides = Arc<SpinLock<BTreeMap<u32, MetaOverride>>>;

/// Metadata fields changed in memory for one inode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MetaOverride {
    pub(crate) mode: Option<u32>,
    pub(crate) uid: Option<u32>,
    pub(crate) gid: Option<u32>,
    pub(crate) atime: Option<Timespec>,
    pub(crate) mtime: Option<Timespec>,
}

/// Create the empty override table of a new mount.
pub(crate) fn new_table() -> MetaOverrides {
    Arc::new(SpinLock::new(BTreeMap::new()))
}

/// Combine the current type bits with the requested permission bits.
///
/// `chmod(2)` never changes the file type, so the `S_IFMT` bits come from the
/// current effective mode and only `requested & 0o7777` is applied.
pub(crate) fn merge_mode(current: u32, requested: u32) -> u32 {
    (current & S_IFMT) | (requested & 0o7777)
}

fn entry_for(table: &MetaOverrides, ino: u32) -> Option<MetaOverride> {
    table.lock().get(&ino).copied()
}

/// Effective mode for `ino`, falling back to the on-disk mode.
pub(crate) fn effective_mode(table: &MetaOverrides, ino: u32, base: u32) -> u32 {
    match entry_for(table, ino) {
        Some(entry) => entry.mode.unwrap_or(base),
        None => base,
    }
}

/// Effective user ID for `ino`, falling back to the on-disk user ID.
pub(crate) fn effective_uid(table: &MetaOverrides, ino: u32, base: u32) -> u32 {
    match entry_for(table, ino) {
        Some(entry) => entry.uid.unwrap_or(base),
        None => base,
    }
}

/// Effective group ID for `ino`, falling back to the on-disk group ID.
pub(crate) fn effective_gid(table: &MetaOverrides, ino: u32, base: u32) -> u32 {
    match entry_for(table, ino) {
        Some(entry) => entry.gid.unwrap_or(base),
        None => base,
    }
}

/// Effective access time for `ino`, falling back to the on-disk timestamp.
pub(crate) fn effective_atime(table: &MetaOverrides, ino: u32, base: Timespec) -> Timespec {
    match entry_for(table, ino) {
        Some(entry) => entry.atime.unwrap_or(base),
        None => base,
    }
}

/// Effective modification time for `ino`, falling back to the on-disk
/// timestamp.
pub(crate) fn effective_mtime(table: &MetaOverrides, ino: u32, base: Timespec) -> Timespec {
    match entry_for(table, ino) {
        Some(entry) => entry.mtime.unwrap_or(base),
        None => base,
    }
}

/// Record a mode change for `ino` and return the resulting full mode.
pub(crate) fn set_mode(table: &MetaOverrides, ino: u32, base_mode: u32, requested: u32) -> u32 {
    let mut map = table.lock();
    let entry = map.entry(ino).or_default();
    let current = entry.mode.unwrap_or(base_mode);
    let updated = merge_mode(current, requested);
    entry.mode = Some(updated);
    updated
}

/// Record an owner change for `ino`.
pub(crate) fn set_owner(table: &MetaOverrides, ino: u32, uid: u32, gid: u32) {
    let mut map = table.lock();
    let entry = map.entry(ino).or_default();
    entry.uid = Some(uid);
    entry.gid = Some(gid);
}

/// Record timestamp changes for `ino`.
///
/// `None` means `UTIME_OMIT`: that timestamp keeps its current effective
/// value. When both are `None` no table entry is allocated.
pub(crate) fn set_times(
    table: &MetaOverrides,
    ino: u32,
    atime: Option<Timespec>,
    mtime: Option<Timespec>,
) {
    if atime.is_none() && mtime.is_none() {
        return;
    }
    let mut map = table.lock();
    let entry = map.entry(ino).or_default();
    if let Some(atime) = atime {
        entry.atime = Some(atime);
    }
    if let Some(mtime) = mtime {
        entry.mtime = Some(mtime);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_mode_keeps_type_bits_and_masks_permissions() {
        assert_eq!(merge_mode(0o100644, 0o4755), 0o100000 | 0o4755,);
        assert_eq!(merge_mode(0o040755, 0o100_00700), 0o040000 | 0o0700,);
        assert_eq!(merge_mode(0o100644, 0o7777), 0o100000 | 0o7777);
    }

    #[test]
    fn table_merges_partial_metadata_updates() {
        let table = new_table();
        assert_eq!(effective_mode(&table, 13, 0o100644), 0o100644);
        assert_eq!(effective_uid(&table, 13, 1000), 1000);
        assert_eq!(effective_gid(&table, 13, 1000), 1000);
        let base_time = Timespec::new(10, 0);
        assert_eq!(effective_atime(&table, 13, base_time), base_time);
        assert_eq!(effective_mtime(&table, 13, base_time), base_time);

        assert_eq!(set_mode(&table, 13, 0o100644, 0o600), 0o100600);
        assert_eq!(effective_uid(&table, 13, 1000), 1000);

        set_owner(&table, 13, 7, 8);
        assert_eq!(effective_mode(&table, 13, 0o100644), 0o100600);
        assert_eq!(effective_uid(&table, 13, 1000), 7);
        assert_eq!(effective_gid(&table, 13, 1000), 8);

        let atime = Timespec::new(123, 456);
        let mtime = Timespec::new(789, 0);
        set_times(&table, 13, Some(atime), Some(mtime));
        assert_eq!(effective_atime(&table, 13, base_time), atime);
        assert_eq!(effective_mtime(&table, 13, base_time), mtime);

        let omitted = Timespec::new(999, 0);
        set_times(&table, 13, None, Some(omitted));
        assert_eq!(effective_atime(&table, 13, base_time), atime);
        assert_eq!(effective_mtime(&table, 13, base_time), omitted);
        assert_eq!(effective_uid(&table, 13, 1000), 7);

        let fresh = new_table();
        set_times(&fresh, 13, None, None);
        assert_eq!(effective_mtime(&fresh, 13, base_time), base_time);
    }

    #[test]
    fn tables_are_isolated_per_mount() {
        let first = new_table();
        let second = new_table();
        set_mode(&first, 13, 0o100644, 0o600);
        set_owner(&first, 13, 7, 8);

        assert_eq!(effective_mode(&first, 13, 0o100644), 0o100600);
        assert_eq!(effective_mode(&second, 13, 0o100644), 0o100644);
        assert_eq!(effective_uid(&second, 13, 1000), 1000);
        assert_eq!(effective_gid(&second, 13, 1000), 1000);
    }
}
