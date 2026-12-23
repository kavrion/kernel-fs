//! Detached mount trees for the new mount API (`open_tree`).
//!
//! A [`DetachedMountTree`] owns an isolated copy of a mount subtree whose root
//! is anchored at `/` and whose descendants keep relative paths such as
//! `/sub`. Attaching it at a target remaps those paths and allocates fresh
//! mount IDs, so mutations through the attached copy never leak into the
//! namespace that produced the tree.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use kernel_core::{KernelError, KernelResult};

use crate::vfs::{InodeRef, walk_path};

use super::{MountNamespace, MountPoint, normalize_target, path_covers};

/// Result of `open_tree(2)`: either a reference to the covering mount or a
/// detached clone tree.
#[derive(Clone)]
pub enum OpenTree {
    /// `open_tree` without `OPEN_TREE_CLONE`: the mount covering the path.
    Reference(MountPoint),
    /// `open_tree` with `OPEN_TREE_CLONE` (and optional `AT_RECURSIVE`).
    Detached(DetachedMountTree),
}

/// An isolated, detached copy of a mount subtree.
#[derive(Clone)]
pub struct DetachedMountTree {
    mounts: Vec<MountPoint>,
}

impl DetachedMountTree {
    /// Build a detached tree from one mount point.
    pub fn from_mount(mount: MountPoint) -> Self {
        Self {
            mounts: vec![mount],
        }
    }

    pub fn mounts(&self) -> &[MountPoint] {
        &self.mounts
    }

    /// Root mount of the tree (its target is `/` internally).
    pub fn root(&self) -> Option<&MountPoint> {
        self.mounts.first()
    }

    /// Root inode of the tree, if it is non-empty.
    pub fn root_inode(&self) -> Option<InodeRef> {
        self.root().map(|mount| Arc::clone(mount.root()))
    }

    pub fn is_empty(&self) -> bool {
        self.mounts.is_empty()
    }
}

impl MountNamespace {
    /// Clone the mount subtree containing `target` into a detached tree.
    ///
    /// This is the `open_tree(OPEN_TREE_CLONE)` operation. Without
    /// `recursive`, only the mount covering `target` is copied; with it, all
    /// mounts below that mount target are copied and their targets are
    /// rebased under `/`. Every copied entry gets a fresh mount ID.
    pub fn clone_mount_tree(
        &self,
        target: &str,
        recursive: bool,
    ) -> KernelResult<DetachedMountTree> {
        let normalized = normalize_target(target)?;
        let (target_inode, _) = walk_path(self.mounts(), &normalized, true, None)?;
        let root_mount = self
            .covering_mount(&normalized)
            .ok_or(KernelError::NotFound)?;
        let mut mounts = Vec::new();
        // A cloned tree is rooted at the resolved target path, not at the
        // covering mount's root: `open_tree(OPEN_TREE_CLONE)` on a
        // subdirectory must expose that subdirectory as `/`.
        mounts.push(MountPoint::new(
            "/",
            target_inode,
            root_mount.flags(),
            root_mount.fs_name(),
        )?);
        if recursive {
            let mut descendants = Vec::new();
            for entry in self.mounts() {
                if entry.id() == root_mount.id()
                    || entry.target() == normalized
                    || !path_covers(&normalized, entry.target())
                {
                    continue;
                }
                let Some(suffix) = suffix_below(&normalized, entry.target()) else {
                    continue;
                };
                if suffix.is_empty() {
                    continue;
                }
                descendants.push(entry.bind_at(suffix)?);
            }
            descendants.sort_by_key(|mount| mount.target().len());
            mounts.extend(descendants);
        }
        Ok(DetachedMountTree { mounts })
    }

    /// `open_tree(2)` helper: reference the covering mount or clone it detached.
    pub fn open_tree(&self, target: &str, clone: bool, recursive: bool) -> KernelResult<OpenTree> {
        if clone {
            return self
                .clone_mount_tree(target, recursive)
                .map(OpenTree::Detached);
        }
        let normalized = normalize_target(target)?;
        let _ = walk_path(self.mounts(), &normalized, true, None)?;
        let mount = self
            .covering_mount(&normalized)
            .ok_or(KernelError::NotFound)?
            .clone();
        Ok(OpenTree::Reference(mount))
    }

    /// Attach a detached tree at `target`, remapping its relative paths and
    /// allocating fresh mount IDs.
    ///
    /// The target may already have mounts: the attached root overmounts them,
    /// then the tree's descendants are attached below it. The source tree is
    /// left untouched and can be attached again.
    pub fn attach_mount_tree(
        &mut self,
        tree: &DetachedMountTree,
        target: &str,
    ) -> KernelResult<()> {
        let target = normalize_target(target)?;
        let _ = walk_path(self.mounts(), &target, true, None)?;
        let mut attached = Vec::with_capacity(tree.mounts().len());
        for entry in tree.mounts() {
            let mapped = map_detached_target(&target, entry.target());
            attached.push(entry.bind_at(&mapped)?);
        }
        for mount in attached {
            self.mount(mount)?;
        }
        Ok(())
    }
}

fn suffix_below<'a>(base: &str, path: &'a str) -> Option<&'a str> {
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

fn map_detached_target(base: &str, detached: &str) -> String {
    if detached == "/" {
        return String::from(base);
    }
    if base == "/" {
        return String::from(detached);
    }
    let mut out = String::with_capacity(base.len() + detached.len());
    out.push_str(base);
    out.push_str(detached);
    out
}
