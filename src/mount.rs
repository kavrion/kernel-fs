//! Mount points and mount flags.

use alloc::string::String;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_core::{KernelError, KernelResult};

use crate::path;
use crate::vfs::{InodeRef, Mount};

/// Next identity handed to a [`MountPoint`].
///
/// IDs start at 1 because Linux reserves 0 as "no mount id". The counter is
/// monotonic and never recycles an ID, so `STATX_MNT_ID` and
/// `STATX_MNT_ID_UNIQUE` can report the same value (documented in
/// `docs/tecnica/02-filesystems.md`).
static NEXT_MOUNT_ID: AtomicU64 = AtomicU64::new(1);

/// Allocate a mount identity. Wrapping after 2^64 mounts is accepted; the
/// probability is nil and the ID stays stable for the lifetime of the mount.
/// Value 0 is skipped because Linux reserves it as "no mount id".
fn next_mount_id() -> u64 {
    loop {
        let id = NEXT_MOUNT_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// Per-mount flags. Values are internal to kernel, not the userspace `MS_*` ABI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MountFlags(pub u32);

impl MountFlags {
    pub const RDONLY: Self = Self(1 << 0);
    pub const NOSUID: Self = Self(1 << 1);
    pub const NODEV: Self = Self(1 << 2);
    pub const NOEXEC: Self = Self(1 << 3);
    pub const RELATIME: Self = Self(1 << 4);
    pub const NOATIME: Self = Self(1 << 5);
    pub const NODIRATIME: Self = Self(1 << 6);
    pub const SYNCHRONOUS: Self = Self(1 << 7);
    pub const MANDLOCK: Self = Self(1 << 8);

    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

impl core::ops::BitOr for MountFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

impl core::ops::BitOrAssign for MountFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// A filesystem instance attached to a path.
#[derive(Clone)]
pub struct MountPoint {
    id: u64,
    target: String,
    root: InodeRef,
    flags: MountFlags,
    fs_name: &'static str,
}

impl MountPoint {
    pub fn new(
        target: &str,
        root: InodeRef,
        flags: MountFlags,
        fs_name: &'static str,
    ) -> KernelResult<Self> {
        let target = path::normalize(target)?;
        if !path::is_absolute(&target) {
            return Err(KernelError::InvalidArgument);
        }
        Ok(Self {
            id: next_mount_id(),
            target,
            root,
            flags,
            fs_name,
        })
    }

    /// Stable identity of this mount, assigned when the point is constructed.
    ///
    /// The value is unique while the mount exists and is never reused by a
    /// later mount. `statx` reports it for `STATX_MNT_ID`/`STATX_MNT_ID_UNIQUE`
    /// and `/proc/<pid>/fdinfo` uses it for descriptors with a known path.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// True when `path` is the mount target or lives below it.
    pub fn covers(&self, path: &str) -> bool {
        if path == self.target {
            return true;
        }
        if !path.starts_with(&self.target) {
            return false;
        }
        self.target == "/" || path.as_bytes().get(self.target.len()) == Some(&b'/')
    }

    pub fn target(&self) -> &str {
        &self.target
    }

    pub fn root(&self) -> &InodeRef {
        &self.root
    }

    pub fn flags(&self) -> MountFlags {
        self.flags
    }

    pub fn fs_name(&self) -> &'static str {
        self.fs_name
    }
}

impl Mount for MountPoint {
    fn target(&self) -> &str {
        &self.target
    }

    fn root(&self) -> &InodeRef {
        &self.root
    }

    fn flags(&self) -> MountFlags {
        self.flags
    }

    fn filesystem_name(&self) -> &'static str {
        self.fs_name
    }

    fn id(&self) -> u64 {
        self.id
    }
}

/// Return the mounted filesystem that owns `path`.
///
/// The kernel passes its live mount table and gets the longest matching target,
/// so a nested mount shadows its parent. The path must be absolute and
/// normalized; callers already resolve it before asking.
pub fn covering_mount<'a>(mounts: &'a [MountPoint], path: &str) -> Option<&'a MountPoint> {
    mounts
        .iter()
        .filter(|mount| mount.covers(path))
        .max_by_key(|mount| mount.target().len())
}

/// Mount identity that owns `path`.
///
/// Public query used by the kernel for `statx` and `/proc/<pid>/fdinfo`. It
/// returns `None` when no mount covers the path.
pub fn mount_id_for_path(mounts: &[MountPoint], path: &str) -> Option<u64> {
    covering_mount(mounts, path).map(MountPoint::id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmpfs::Tmpfs;

    fn mount_at(target: &str) -> MountPoint {
        let fs = Tmpfs::new();
        MountPoint::new(target, fs.root(), MountFlags::empty(), "tmpfs").unwrap()
    }

    #[test]
    fn flags_compose() {
        let flags = MountFlags::RDONLY | MountFlags::NOEXEC;
        assert!(flags.contains(MountFlags::RDONLY));
        assert!(flags.contains(MountFlags::NOEXEC));
        assert!(!flags.contains(MountFlags::NOSUID));
        assert_eq!(flags.bits(), 0b1001);
    }

    #[test]
    fn covers_exact_and_children() {
        let root = mount_at("/");
        assert!(root.covers("/"));
        assert!(root.covers("/anything"));

        let mnt = mount_at("/mnt");
        assert!(mnt.covers("/mnt"));
        assert!(mnt.covers("/mnt/a/b"));
        assert!(!mnt.covers("/mntx"));
        assert!(!mnt.covers("/"));
    }

    #[test]
    fn rejects_relative_targets() {
        let fs = Tmpfs::new();
        assert_eq!(
            MountPoint::new("mnt", fs.root(), MountFlags::empty(), "tmpfs")
                .err()
                .unwrap(),
            KernelError::InvalidArgument
        );
    }

    #[test]
    fn mount_ids_are_unique_and_nonzero() {
        let first = mount_at("/");
        let second = mount_at("/mnt");
        let third = mount_at("/mnt/nested");
        assert_ne!(first.id(), 0);
        assert_ne!(first.id(), second.id());
        assert_ne!(second.id(), third.id());
        assert_ne!(first.id(), third.id());
        assert_eq!(first.clone().id(), first.id());
    }

    #[test]
    fn covering_mount_prefers_the_longest_target() {
        let root = mount_at("/");
        let mnt = mount_at("/mnt");
        let nested = mount_at("/mnt/a/b");
        let mounts = [root.clone(), mnt.clone(), nested.clone()];

        assert_eq!(
            covering_mount(&mounts, "/hello").map(MountPoint::id),
            Some(root.id())
        );
        assert_eq!(
            covering_mount(&mounts, "/mnt").map(MountPoint::id),
            Some(mnt.id())
        );
        assert_eq!(
            covering_mount(&mounts, "/mnt/file").map(MountPoint::id),
            Some(mnt.id())
        );
        assert_eq!(
            covering_mount(&mounts, "/mnt/a/b/c").map(MountPoint::id),
            Some(nested.id())
        );
        assert_eq!(
            covering_mount(&mounts, "/mnt/a/bc").map(MountPoint::id),
            Some(mnt.id())
        );
        assert_eq!(mount_id_for_path(&mounts, "/mnt/a/b"), Some(nested.id()));
        assert_eq!(mount_id_for_path(&mounts, "/missing"), Some(root.id()));
        assert_eq!(mount_id_for_path(&[], "/"), None);
    }
}
