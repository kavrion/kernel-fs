//! Mount points and mount flags.

use alloc::string::String;

use kernel_core::{KernelError, KernelResult};

use crate::path;
use crate::vfs::{InodeRef, Mount};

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
            target,
            root,
            flags,
            fs_name,
        })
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
}
