//! Cloneable per-process mount namespace.
//!
//! The mount table is flat: a later mount at a target overmounts the previous
//! entry and its descendants. Entries keep stable IDs across moves and clones;
//! binding or attaching a detached tree allocates fresh IDs. Propagation
//! requests are validated and accepted as private no-ops until shared-subtree
//! propagation is modelled.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::path;
use crate::vfs::{FileSystem, walk_path};

use super::attrs::apply_mount_attr_update;
use super::{
    MountFlags, MountPoint, covering_mount, mount_id_for_path, normalize_target, path_covers,
};

/// Propagation mode requested for a mount point.
///
/// Every mount is currently private; the mode is accepted for API
/// compatibility and recorded only as a no-op.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountPropagation {
    Shared,
    Slave,
    Private,
    Unbindable,
}

/// A cloneable mount table.
///
/// Cloning a namespace models `unshare(CLONE_NEWNS)`/`fork`: the clone starts
/// with the same mount entries and IDs, but subsequent mount, bind, move,
/// remount, attribute or unmount changes stay inside the cloned table.
#[derive(Clone, Default)]
pub struct MountNamespace {
    mounts: Vec<MountPoint>,
}

impl MountNamespace {
    pub const fn new() -> Self {
        Self { mounts: Vec::new() }
    }

    pub fn mounts(&self) -> &[MountPoint] {
        &self.mounts
    }

    /// Clone this namespace (`unshare(CLONE_NEWNS)` semantics).
    pub fn unshare(&self) -> Self {
        self.clone()
    }

    pub fn covering_mount(&self, path: &str) -> Option<&MountPoint> {
        covering_mount(&self.mounts, path)
    }

    pub fn mount_id_for_path(&self, path: &str) -> Option<u64> {
        mount_id_for_path(&self.mounts, path)
    }

    pub fn mount_by_id(&self, id: u64) -> Option<&MountPoint> {
        self.mounts.iter().find(|mount| mount.id() == id)
    }

    /// Parent mount of `id`: the longest mount whose target covers this mount
    /// target with a shorter target path.
    pub fn parent_of(&self, id: u64) -> Option<&MountPoint> {
        let mount = self.mount_by_id(id)?;
        self.mounts
            .iter()
            .filter(|candidate| {
                candidate.id() != mount.id()
                    && candidate.target().len() < mount.target().len()
                    && path_covers(candidate.target(), mount.target())
            })
            .max_by_key(|candidate| candidate.target().len())
    }

    /// Direct or indirect child mounts whose targets live below `id`.
    pub fn children_of(&self, id: u64) -> Vec<&MountPoint> {
        let Some(parent) = self.mount_by_id(id) else {
            return Vec::new();
        };
        self.mounts
            .iter()
            .filter(|candidate| {
                candidate.id() != parent.id() && path_covers(parent.target(), candidate.target())
            })
            .collect()
    }

    /// Attach a mount point. An existing mount at the same target, and any
    /// mount below it, is replaced: the last mount wins over the old subtree.
    pub fn mount(&mut self, mount: MountPoint) -> KernelResult<()> {
        self.mounts
            .retain(|existing| !mount.covers(existing.target()));
        self.mounts.push(mount);
        Ok(())
    }

    /// Ask a filesystem driver for its root and attach it at `target`.
    pub fn mount_fs(
        &mut self,
        target: &str,
        fs: &dyn FileSystem,
        source: &str,
        flags: MountFlags,
    ) -> KernelResult<()> {
        let root = fs.mount(source, flags)?;
        let mount = MountPoint::new(target, root, flags, fs.name())?;
        self.mount(mount)
    }

    /// Like [`Self::mount_fs`] but forwards mount `data` to the driver.
    pub fn mount_fs_with_data(
        &mut self,
        target: &str,
        fs: &dyn FileSystem,
        source: &str,
        flags: MountFlags,
        data: &str,
    ) -> KernelResult<()> {
        let root = fs.mount_with_data(source, flags, data)?;
        let mount = MountPoint::new(target, root, flags, fs.name())?;
        self.mount(mount)
    }

    /// Bind the subtree rooted at `source` onto the existing path `target`.
    ///
    /// Both paths are resolved through this namespace. A directory can only
    /// be bound onto a directory and a non-directory only onto a
    /// non-directory; the mismatch is reported as `ENOTDIR`. `recursive` also
    /// clones every mount below `source`, remapping its target under `target`
    /// (`MS_REC`).
    pub fn bind_mount(
        &mut self,
        source: &str,
        target: &str,
        recursive: bool,
        flags: MountFlags,
    ) -> KernelResult<()> {
        let source = normalize_target(source)?;
        let target = normalize_target(target)?;
        let (source_inode, _) = walk_path(&self.mounts, &source, true, None)?;
        let (target_inode, _) = walk_path(&self.mounts, &target, true, None)?;
        if source_inode.file_type().is_dir() != target_inode.file_type().is_dir() {
            return Err(KernelError::Abi(kernel_abi::Errno::ENOTDIR));
        }
        let source_mount = self
            .covering_mount(&source)
            .ok_or(KernelError::NotFound)?
            .clone();

        let mut descendants = Vec::new();
        if recursive {
            for entry in &self.mounts {
                if entry.target() == source || !path_covers(&source, entry.target()) {
                    continue;
                }
                let Some(suffix) = bind_suffix(&source, entry.target()) else {
                    continue;
                };
                descendants.push((bind_target(&target, suffix), entry.clone()));
            }
            descendants.sort_by_key(|(mapped, _)| mapped.len());
        }

        let top = MountPoint::new(
            &target,
            Arc::clone(&source_inode),
            source_mount.flags() | flags,
            source_mount.fs_name(),
        )?;
        self.mount(top)?;
        for (mapped, entry) in descendants {
            self.mount(entry.bind_at(&mapped)?)?;
        }
        Ok(())
    }

    /// Change the per-mount flags of the mount at `target`.
    ///
    /// With `merge` (`MS_REMOUNT|MS_BIND`) only the requested flags are
    /// applied and the rest stay as they were. Without it the mutable flag set
    /// is replaced, which is the classic `MS_REMOUNT` behavior and allows
    /// clearing `RDONLY` with an empty request.
    pub fn remount(&mut self, target: &str, flags: MountFlags, merge: bool) -> KernelResult<()> {
        let target = path::normalize(target)?;
        let mount = self
            .mounts
            .iter_mut()
            .find(|mount| mount.target() == target)
            .ok_or(KernelError::NotFound)?;
        let current = mount.flags();
        let requested = flags.intersection(MountFlags::MUTABLE);
        let next = if merge {
            current.union(requested)
        } else {
            current.without(MountFlags::MUTABLE).union(requested)
        };
        mount.set_flags(next);
        Ok(())
    }

    /// Move the mount at `source` to `target` (`MS_MOVE`).
    ///
    /// The mount keeps its identity. `source` must be an exact mount target and
    /// `target` must exist; an existing mount at `target` is replaced, so the
    /// moved mount becomes the visible one.
    pub fn move_mount(&mut self, source: &str, target: &str) -> KernelResult<()> {
        let source = normalize_target(source)?;
        let target = normalize_target(target)?;
        // Validate the destination before detaching anything.
        let _ = walk_path(&self.mounts, &target, true, None)?;
        let index = self
            .mounts
            .iter()
            .position(|mount| mount.target() == source)
            .ok_or(KernelError::InvalidArgument)?;
        let mount = self.mounts.remove(index);
        let moved = mount.moved_to(&target)?;
        self.mount(moved)
    }

    pub fn umount(&mut self, target: &str) -> KernelResult<()> {
        let target = path::normalize(target)?;
        if target == "/" {
            return Err(KernelError::Busy);
        }
        let index = self
            .mounts
            .iter()
            .position(|mount| mount.target() == target)
            .ok_or(KernelError::NotFound)?;
        let busy = self
            .mounts
            .iter()
            .any(|other| other.target() != target && path_covers(&target, other.target()));
        if busy {
            return Err(KernelError::Busy);
        }
        self.mounts.remove(index);
        Ok(())
    }

    /// Detach the mount at `target` and every mount below it (`MNT_DETACH`).
    ///
    /// This is the lazy `umount2` path: it does not fail because a nested mount
    /// is still attached. The root mount `/` remains busy.
    pub fn umount_detach(&mut self, target: &str) -> KernelResult<()> {
        let target = path::normalize(target)?;
        if target == "/" {
            return Err(KernelError::Busy);
        }
        if !self.mounts.iter().any(|mount| mount.target() == target) {
            return Err(KernelError::NotFound);
        }
        self.mounts
            .retain(|mount| !path_covers(&target, mount.target()));
        Ok(())
    }

    /// Record a propagation request as a private no-op.
    ///
    /// The target must be covered by a mount. Shared/slave propagation is not
    /// modelled yet, so all mounts remain private.
    pub fn set_propagation(
        &mut self,
        target: &str,
        propagation: MountPropagation,
    ) -> KernelResult<()> {
        let target = normalize_target(target)?;
        let _ = propagation;
        let _ = walk_path(&self.mounts, &target, true, None)?;
        if self.covering_mount(&target).is_none() {
            return Err(KernelError::NotFound);
        }
        Ok(())
    }

    /// Current propagation mode of the mount covering `target` (always private).
    pub fn propagation(&self, target: &str) -> KernelResult<MountPropagation> {
        let target = normalize_target(target)?;
        let _ = walk_path(&self.mounts, &target, true, None)?;
        if self.covering_mount(&target).is_none() {
            return Err(KernelError::NotFound);
        }
        Ok(MountPropagation::Private)
    }

    /// Apply `mount_setattr(2)` attribute changes.
    ///
    /// Selects the mount covering `target`. With `recursive`, every mount in
    /// the namespace whose target lives at or below that mount target is
    /// updated too. Invalid masks or `set`/`clear` overlap fail with `EINVAL`
    /// before any mount is modified.
    pub fn set_mount_attrs(
        &mut self,
        target: &str,
        attr_set: u32,
        attr_clr: u32,
        recursive: bool,
    ) -> KernelResult<()> {
        let normalized = normalize_target(target)?;
        let _ = walk_path(&self.mounts, &normalized, true, None)?;
        let root = self
            .covering_mount(&normalized)
            .ok_or(KernelError::NotFound)?;
        let root_target = String::from(root.target());
        let mut updates = Vec::new();
        for (index, mount) in self.mounts.iter().enumerate() {
            let selected = if recursive {
                path_covers(&root_target, mount.target())
            } else {
                mount.target() == root_target
            };
            if selected {
                let next = apply_mount_attr_update(mount.flags(), attr_set, attr_clr)?;
                updates.push((index, next));
            }
        }
        for (index, flags) in updates {
            self.mounts[index].set_flags(flags);
        }
        Ok(())
    }
}

/// Registry that keeps the current initial mount namespace and hands out
/// clones for new namespaces.
#[derive(Clone, Default)]
pub struct MountNamespaceRegistry {
    initial: MountNamespace,
}

impl MountNamespaceRegistry {
    pub const fn new() -> Self {
        Self {
            initial: MountNamespace::new(),
        }
    }

    pub fn initial(&self) -> &MountNamespace {
        &self.initial
    }

    pub fn initial_clone(&self) -> MountNamespace {
        self.initial.clone()
    }

    /// Replace the stored initial namespace, returning the previous one.
    pub fn replace_initial(&mut self, namespace: MountNamespace) -> MountNamespace {
        core::mem::replace(&mut self.initial, namespace)
    }

    /// Clone the initial namespace (`unshare(CLONE_NEWNS)` semantics).
    pub fn unshare(&self) -> MountNamespace {
        self.initial.clone()
    }
}

/// Global initial-namespace snapshot used by the kernel.
///
/// The kernel installs its boot namespace once after the initial mounts; new
/// namespaces clone this snapshot. Replacing it swaps the value under the
/// lock and drops the previous snapshot, so there is no hidden leak.
static INITIAL_NAMESPACE: SpinLock<MountNamespace> = SpinLock::new(MountNamespace::new());

/// Clone the current initial namespace.
pub fn initial_namespace() -> MountNamespace {
    INITIAL_NAMESPACE.lock().clone()
}

/// Replace the initial namespace and return the previous one.
pub fn install_initial_namespace(namespace: MountNamespace) -> MountNamespace {
    core::mem::replace(&mut *INITIAL_NAMESPACE.lock(), namespace)
}

/// Alias for [`install_initial_namespace`] with setter naming.
pub fn set_initial_namespace(namespace: MountNamespace) -> MountNamespace {
    install_initial_namespace(namespace)
}

/// Clone the initial namespace for a new mount namespace.
pub fn unshare_mount_namespace() -> MountNamespace {
    initial_namespace()
}

/// Suffix of `path` below `base`, used to remap recursive bind mounts.
fn bind_suffix<'a>(base: &str, path: &'a str) -> Option<&'a str> {
    if path == base {
        return Some("");
    }
    if !path_covers(base, path) {
        return None;
    }
    if base == "/" {
        return Some(path);
    }
    let rest = path.strip_prefix(base)?;
    rest.starts_with('/').then_some(rest)
}

/// Map a bind suffix below the new target path.
fn bind_target(base: &str, suffix: &str) -> String {
    if suffix.is_empty() {
        return String::from(base);
    }
    if base == "/" {
        return String::from(suffix);
    }
    let mut target = String::with_capacity(base.len() + suffix.len());
    target.push_str(base);
    target.push_str(suffix);
    target
}
