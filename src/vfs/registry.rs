//! Mount table wrapper and path-resolving VFS.

use alloc::string::String;

use kernel_abi::Errno;
use kernel_abi::flags::{AccessMode, OpenFlags};
use kernel_abi::types::Mode;
use kernel_core::{KernelError, KernelResult};

use crate::mount::{
    DetachedMountTree, MountFlags, MountNamespace, MountPoint, MountPropagation, OpenTree,
};
use crate::path;

use super::file::{FileSystem, InodeFile};
use super::node::InodeRef;
use super::permissions::{Credentials, InodeMeta};
use super::walk::{chroot_path, walk_path, walk_under_root};

/// Mount table and path resolver.
///
/// `Vfs` owns a [`MountNamespace`]; the mount-table methods delegate to it and
/// the path methods walk that namespace. The old no-credential API is kept
/// with root credentials so existing callers keep their behavior, while the
/// `*_as` variants apply the POSIX DAC checks in
/// [`super::permissions`].
#[derive(Clone, Default)]
pub struct Vfs {
    namespace: MountNamespace,
}

impl Vfs {
    pub const fn new() -> Self {
        Self {
            namespace: MountNamespace::new(),
        }
    }

    /// Wrap an existing namespace.
    pub fn from_namespace(namespace: MountNamespace) -> Self {
        Self { namespace }
    }

    /// Borrow the namespace backing this VFS.
    pub fn namespace(&self) -> &MountNamespace {
        &self.namespace
    }

    /// Mutably borrow the namespace backing this VFS.
    pub fn namespace_mut(&mut self) -> &mut MountNamespace {
        &mut self.namespace
    }

    /// Consume the VFS and return its namespace.
    pub fn into_namespace(self) -> MountNamespace {
        self.namespace
    }

    /// Replace the namespace and return the previous one.
    pub fn replace_namespace(&mut self, namespace: MountNamespace) -> MountNamespace {
        core::mem::replace(&mut self.namespace, namespace)
    }

    /// Clone the namespace with `unshare(CLONE_NEWNS)` semantics.
    pub fn clone_namespace(&self) -> MountNamespace {
        self.namespace.unshare()
    }

    pub fn mounts(&self) -> &[MountPoint] {
        self.namespace.mounts()
    }

    /// Attach a mount point. An existing mount at the same target, and any
    /// mount below it, is replaced: the last mount wins over the old subtree.
    ///
    /// The flat mount table has no stacking. A later mount at a target makes
    /// the previous one unreachable instead of keeping it hidden underneath.
    pub fn mount(&mut self, mount: MountPoint) -> KernelResult<()> {
        self.namespace.mount(mount)
    }

    /// Ask a filesystem driver for its root and attach it at `target`.
    pub fn mount_fs(
        &mut self,
        target: &str,
        fs: &dyn FileSystem,
        source: &str,
        flags: MountFlags,
    ) -> KernelResult<()> {
        self.namespace.mount_fs(target, fs, source, flags)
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
        self.namespace
            .mount_fs_with_data(target, fs, source, flags, data)
    }

    /// Bind the subtree rooted at `source` onto the existing path `target`.
    pub fn bind_mount(
        &mut self,
        source: &str,
        target: &str,
        recursive: bool,
        flags: MountFlags,
    ) -> KernelResult<()> {
        self.namespace.bind_mount(source, target, recursive, flags)
    }

    /// Change the per-mount flags of the mount at `target`.
    pub fn remount(&mut self, target: &str, flags: MountFlags, merge: bool) -> KernelResult<()> {
        self.namespace.remount(target, flags, merge)
    }

    /// Move the mount at `source` to `target` (`MS_MOVE`).
    pub fn move_mount(&mut self, source: &str, target: &str) -> KernelResult<()> {
        self.namespace.move_mount(source, target)
    }

    pub fn umount(&mut self, target: &str) -> KernelResult<()> {
        self.namespace.umount(target)
    }

    /// Detach the mount at `target` and every mount below it (`MNT_DETACH`).
    pub fn umount_detach(&mut self, target: &str) -> KernelResult<()> {
        self.namespace.umount_detach(target)
    }

    /// Record a propagation request as a private no-op.
    pub fn set_propagation(
        &mut self,
        target: &str,
        propagation: MountPropagation,
    ) -> KernelResult<()> {
        self.namespace.set_propagation(target, propagation)
    }

    /// Apply `mount_setattr(2)` attribute changes to the mount covering
    /// `target` (and descendants when `recursive` is true).
    pub fn set_mount_attrs(
        &mut self,
        target: &str,
        attr_set: u32,
        attr_clr: u32,
        recursive: bool,
    ) -> KernelResult<()> {
        self.namespace
            .set_mount_attrs(target, attr_set, attr_clr, recursive)
    }

    /// `open_tree(2)` helper: reference or clone the mount covering `target`.
    pub fn open_tree(&self, target: &str, clone: bool, recursive: bool) -> KernelResult<OpenTree> {
        self.namespace.open_tree(target, clone, recursive)
    }

    /// Clone the mount subtree covering `target` into a detached tree.
    pub fn clone_mount_tree(
        &self,
        target: &str,
        recursive: bool,
    ) -> KernelResult<DetachedMountTree> {
        self.namespace.clone_mount_tree(target, recursive)
    }

    /// Attach a detached tree at `target` inside this namespace.
    pub fn attach_mount_tree(
        &mut self,
        tree: &DetachedMountTree,
        target: &str,
    ) -> KernelResult<()> {
        self.namespace.attach_mount_tree(tree, target)
    }

    /// Resolve an absolute path, following symlinks in every component.
    pub fn resolve(&self, path: &str) -> KernelResult<InodeRef> {
        self.resolve_absolute(path)
    }

    /// Resolve an absolute path with directory search permission checks.
    pub fn resolve_as(&self, path: &str, creds: &Credentials) -> KernelResult<InodeRef> {
        self.walk_global_as(path, true, Some(creds))
            .map(|(inode, _)| inode)
    }

    /// Resolve an absolute path without following a final symlink.
    ///
    /// Intermediate symlinks are still followed, so this is the `lstat`
    /// counterpart of [`Self::resolve`].
    pub fn resolve_nofollow(&self, path: &str) -> KernelResult<InodeRef> {
        self.walk_global(path, false).map(|(inode, _)| inode)
    }

    /// Like [`Self::resolve_nofollow`] with directory search checks.
    pub fn resolve_nofollow_as(&self, path: &str, creds: &Credentials) -> KernelResult<InodeRef> {
        self.walk_global_as(path, false, Some(creds))
            .map(|(inode, _)| inode)
    }

    /// Resolve a path relative to `cwd`, following symlinks.
    pub fn resolve_relative(&self, cwd: &str, path: &str) -> KernelResult<InodeRef> {
        let absolute = path::join_raw(cwd, path)?;
        self.resolve_absolute(&absolute)
    }

    /// Resolve a path relative to `cwd` with directory search checks.
    pub fn resolve_relative_as(
        &self,
        cwd: &str,
        path: &str,
        creds: &Credentials,
    ) -> KernelResult<InodeRef> {
        let absolute = path::join_raw(cwd, path)?;
        self.resolve_as(&absolute, creds)
    }

    /// Resolve a path relative to `cwd` without following a final symlink.
    pub fn resolve_relative_nofollow(&self, cwd: &str, path: &str) -> KernelResult<InodeRef> {
        let absolute = path::join_raw(cwd, path)?;
        self.walk_global(&absolute, false).map(|(inode, _)| inode)
    }

    /// Like [`Self::resolve_relative_nofollow`] with search checks.
    pub fn resolve_relative_nofollow_as(
        &self,
        cwd: &str,
        path: &str,
        creds: &Credentials,
    ) -> KernelResult<InodeRef> {
        let absolute = path::join_raw(cwd, path)?;
        self.resolve_nofollow_as(&absolute, creds)
    }

    /// Resolve `path` as seen from inside the logical root `root`.
    ///
    /// The kernel does not keep a per-process mount namespace here, so a
    /// chroot is modelled as a path prefix: absolute paths and absolute
    /// symlink targets are anchored at `root` instead of the global `/`, and
    /// `..` never climbs above `root`. `cwd` is interpreted relative to
    /// `root`; a leading `/` on `cwd` is accepted and ignored.
    ///
    /// Returns the canonical *global* path with every symlink already
    /// resolved. Callers that need the inode as well can use
    /// [`Self::resolve_from_root_with`].
    pub fn resolve_from_root(&self, root: &str, cwd: &str, path: &str) -> KernelResult<String> {
        self.resolve_from_root_with(root, cwd, path, true)
            .map(|(_, canonical)| canonical)
    }

    /// Like [`Self::resolve_from_root`] but keeps a final symlink unresolved.
    pub fn resolve_from_root_nofollow(
        &self,
        root: &str,
        cwd: &str,
        path: &str,
    ) -> KernelResult<String> {
        self.resolve_from_root_with(root, cwd, path, false)
            .map(|(_, canonical)| canonical)
    }

    /// Shared implementation of the logical-root resolvers.
    pub fn resolve_from_root_with(
        &self,
        root: &str,
        cwd: &str,
        path: &str,
        follow_final: bool,
    ) -> KernelResult<(InodeRef, String)> {
        let root = self.absolute(root)?;
        let (root_inode, canonical_root) = self.walk_global(&root, true)?;
        if !root_inode.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        let logical = chroot_path(cwd, path)?;
        walk_under_root(
            self.namespace.mounts(),
            &canonical_root,
            root_inode,
            &logical,
            follow_final,
            None,
        )
    }

    /// Logical-root resolver with directory search permission checks.
    pub fn resolve_from_root_with_as(
        &self,
        root: &str,
        cwd: &str,
        path: &str,
        follow_final: bool,
        creds: &Credentials,
    ) -> KernelResult<(InodeRef, String)> {
        let root = self.absolute(root)?;
        let (root_inode, canonical_root) = self.walk_global_as(&root, true, Some(creds))?;
        if !root_inode.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        let logical = chroot_path(cwd, path)?;
        walk_under_root(
            self.namespace.mounts(),
            &canonical_root,
            root_inode,
            &logical,
            follow_final,
            Some(creds),
        )
    }

    /// Clone the mount that covers `path` so the caller can walk it after
    /// dropping the mount-registry lock.
    pub fn mount_snapshot(&self, path: &str) -> KernelResult<(MountPoint, String)> {
        let normalized = self.absolute(path)?;
        let mount = self
            .namespace
            .covering_mount(&normalized)
            .ok_or(KernelError::NotFound)?
            .clone();
        Ok((mount, normalized))
    }

    /// Like [`Self::mount_snapshot`] but avoids re-normalizing paths that are
    /// already canonical absolute paths.
    pub fn mount_snapshot_absolute(&self, path: &str) -> KernelResult<(MountPoint, String)> {
        if !path::is_normalized_absolute(path) {
            return self.mount_snapshot(path);
        }
        let mount = self
            .namespace
            .covering_mount(path)
            .ok_or(KernelError::NotFound)?
            .clone();
        Ok((mount, String::from(path)))
    }

    /// Open `path` with the given flags, enforcing the mount's `ro` flag.
    ///
    /// Uses root credentials, matching the historical no-credential path.
    pub fn open(&self, path: &str, flags: OpenFlags) -> KernelResult<InodeFile> {
        self.open_as(path, flags, &Credentials::root())
    }

    /// Open `path` with explicit credentials and POSIX DAC checks.
    pub fn open_as(
        &self,
        path: &str,
        flags: OpenFlags,
        creds: &Credentials,
    ) -> KernelResult<InodeFile> {
        let access = flags.bits() & 0o3;
        if access == 0o3 {
            return Err(KernelError::InvalidArgument);
        }
        let (inode, canonical) = self.walk_global_as(path, true, Some(creds))?;
        let mount = self
            .namespace
            .covering_mount(&canonical)
            .ok_or(KernelError::NotFound)?;
        if mount.flags().contains(MountFlags::RDONLY) && access != 0 {
            return Err(KernelError::Abi(Errno::EROFS));
        }
        InodeMeta::new(inode.mode(), inode.uid(), inode.gid()).check_open(creds, flags)?;
        InodeFile::open(inode, flags)
    }

    /// Create a regular file at `path` using root credentials.
    pub fn create(&self, path: &str, mode: Mode) -> KernelResult<InodeRef> {
        self.create_as(path, mode, &Credentials::root())
    }

    /// Create a regular file after checking parent `W | X` permission.
    pub fn create_as(&self, path: &str, mode: Mode, creds: &Credentials) -> KernelResult<InodeRef> {
        let (parent, name) = self.parent_as(path, creds)?;
        InodeMeta::new(parent.mode(), parent.uid(), parent.gid()).check_create(creds)?;
        parent.create(&name, mode)
    }

    /// Create a directory at `path` using root credentials.
    pub fn mkdir(&self, path: &str, mode: Mode) -> KernelResult<InodeRef> {
        self.mkdir_as(path, mode, &Credentials::root())
    }

    /// Create a directory after checking parent `W | X` permission.
    pub fn mkdir_as(&self, path: &str, mode: Mode, creds: &Credentials) -> KernelResult<InodeRef> {
        let (parent, name) = self.parent_as(path, creds)?;
        InodeMeta::new(parent.mode(), parent.uid(), parent.gid()).check_create(creds)?;
        parent.mkdir(&name, mode)
    }

    /// Remove a non-directory entry using root credentials.
    pub fn unlink(&self, path: &str) -> KernelResult<()> {
        self.unlink_as(path, &Credentials::root())
    }

    /// Remove a non-directory entry after parent `W | X` and sticky checks.
    pub fn unlink_as(&self, path: &str, creds: &Credentials) -> KernelResult<()> {
        let (parent, name) = self.parent_as(path, creds)?;
        let parent_meta = InodeMeta::new(parent.mode(), parent.uid(), parent.gid());
        parent_meta.check_create(creds)?;
        if parent_meta.is_sticky() {
            let victim = parent.lookup(&name)?;
            parent_meta.check_sticky_delete(victim.uid(), creds)?;
        }
        parent.unlink(&name)
    }

    /// Remove an empty directory using root credentials.
    pub fn rmdir(&self, path: &str) -> KernelResult<()> {
        self.rmdir_as(path, &Credentials::root())
    }

    /// Remove an empty directory after parent `W | X` and sticky checks.
    pub fn rmdir_as(&self, path: &str, creds: &Credentials) -> KernelResult<()> {
        let (parent, name) = self.parent_as(path, creds)?;
        let parent_meta = InodeMeta::new(parent.mode(), parent.uid(), parent.gid());
        parent_meta.check_create(creds)?;
        if parent_meta.is_sticky() {
            let victim = parent.lookup(&name)?;
            parent_meta.check_sticky_delete(victim.uid(), creds)?;
        }
        parent.rmdir(&name)
    }

    /// Check `access(2)`-style permissions on `path` for `creds`.
    ///
    /// Follows symlinks and checks search permission on each directory along
    /// the walk, then checks `access` on the resolved inode.
    pub fn check_access(
        &self,
        path: &str,
        access: AccessMode,
        creds: &Credentials,
    ) -> KernelResult<()> {
        if access.bits() & !0o7 != 0 {
            return Err(KernelError::InvalidArgument);
        }
        let inode = self.resolve_as(path, creds)?;
        InodeMeta::new(inode.mode(), inode.uid(), inode.gid()).check_access(creds, access)
    }

    /// Boolean form of [`Self::check_access`].
    pub fn may_access(&self, path: &str, access: AccessMode, creds: &Credentials) -> bool {
        self.check_access(path, access, creds).is_ok()
    }

    /// Resolve the parent directory of `path` using root credentials.
    pub fn parent(&self, path: &str) -> KernelResult<(InodeRef, String)> {
        let normalized = self.absolute(path)?;
        let (parent_path, name) = path::split_parent(&normalized)?;
        let parent = self.resolve_absolute(parent_path)?;
        Ok((parent, String::from(name)))
    }

    /// Resolve the parent directory of `path` with directory search checks.
    pub fn parent_as(&self, path: &str, creds: &Credentials) -> KernelResult<(InodeRef, String)> {
        let normalized = self.absolute(path)?;
        let (parent_path, name) = path::split_parent(&normalized)?;
        let parent = self
            .walk_global_as(parent_path, true, Some(creds))
            .map(|(inode, _)| inode)?;
        Ok((parent, String::from(name)))
    }

    fn absolute(&self, path: &str) -> KernelResult<String> {
        let normalized = path::normalize(path)?;
        if !path::is_absolute(&normalized) {
            return Err(KernelError::InvalidArgument);
        }
        Ok(normalized)
    }

    fn resolve_absolute(&self, path: &str) -> KernelResult<InodeRef> {
        self.walk_global(path, true).map(|(inode, _)| inode)
    }

    /// Walk an absolute path from the root mount and return the inode plus its
    /// canonical global path.
    fn walk_global(&self, path: &str, follow_final: bool) -> KernelResult<(InodeRef, String)> {
        self.walk_global_as(path, follow_final, None)
    }

    fn walk_global_as(
        &self,
        path: &str,
        follow_final: bool,
        creds: Option<&Credentials>,
    ) -> KernelResult<(InodeRef, String)> {
        walk_path(self.namespace.mounts(), path, follow_final, creds)
    }

    /// True when `path` is covered by any mount, preserving the old helper.
    #[allow(dead_code)]
    fn find_mount(&self, path: &str) -> Option<&MountPoint> {
        self.namespace.covering_mount(path)
    }
}
