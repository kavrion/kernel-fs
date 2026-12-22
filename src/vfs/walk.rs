//! Symlink-aware path walker over a mount table.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::{KernelError, KernelResult};

use crate::mount::{MountPoint, covering_mount};
use crate::path;

use super::node::{FileType, InodeRef};
use super::permissions::{AccessMode, Credentials, InodeMeta};

/// Walk an absolute `path` inside a mount snapshot returned by
/// [`Vfs::mount_snapshot`](super::registry::Vfs::mount_snapshot), following
/// symlinks in every component.
///
/// Absolute symlink targets are anchored at the mount's target (the logical
/// root of the snapshot); a target that stays outside that root fails with
/// `EXDEV`. Targets that stay inside are walked within the snapshot. No
/// global VFS lock is required: the mount owns its root inode and target.
pub fn walk_mount(mount: &MountPoint, path: &str) -> KernelResult<InodeRef> {
    walk_mount_with(mount, path, true, None)
}

/// Like [`walk_mount`] but checks directory search permission for `creds`.
pub fn walk_mount_as(
    mount: &MountPoint,
    path: &str,
    creds: &Credentials,
) -> KernelResult<InodeRef> {
    walk_mount_with(mount, path, true, Some(creds))
}

/// Like [`walk_mount`] but does not follow a symlink in the final component.
///
/// Intermediate symlinks are still followed. This is the snapshot equivalent
/// of `lstat`/`readlink` resolution.
pub fn walk_mount_nofollow(mount: &MountPoint, path: &str) -> KernelResult<InodeRef> {
    walk_mount_with(mount, path, false, None)
}

/// Like [`walk_mount_nofollow`] but checks directory search permission.
pub fn walk_mount_nofollow_as(
    mount: &MountPoint,
    path: &str,
    creds: &Credentials,
) -> KernelResult<InodeRef> {
    walk_mount_with(mount, path, false, Some(creds))
}

fn walk_mount_with(
    mount: &MountPoint,
    path: &str,
    follow_final: bool,
    creds: Option<&Credentials>,
) -> KernelResult<InodeRef> {
    if !mount.covers(path) {
        return Err(KernelError::Abi(Errno::EXDEV));
    }
    let target = mount.target();
    let logical = if path == target {
        "/"
    } else {
        &path[target.len()..]
    };
    let mounts = SnapshotMounts { mount };
    walk_logical(
        &mounts,
        target,
        Arc::clone(mount.root()),
        logical,
        follow_final,
        creds,
    )
    .map(|(inode, _)| inode)
}

/// Walk an absolute path in `mounts`, returning the inode and canonical path.
///
/// This is the shared implementation behind [`Vfs`](super::registry::Vfs) and
/// [`MountNamespace`](crate::mount::MountNamespace). When no root mount exists
/// (tests and early boot mount only a subtree), the walk starts at the
/// longest mount covering the path, preserving the historical behavior.
pub(crate) fn walk_path(
    mounts: &[MountPoint],
    path: &str,
    follow_final: bool,
    creds: Option<&Credentials>,
) -> KernelResult<(InodeRef, String)> {
    if !path::is_absolute(path) {
        return Err(KernelError::InvalidArgument);
    }
    if path.len() > path::MAX_PATH_LEN {
        return Err(KernelError::Abi(Errno::ENAMETOOLONG));
    }
    if path.as_bytes().contains(&0) {
        return Err(KernelError::InvalidArgument);
    }
    let (root_path, root_inode, logical) = if let Some(root) = covering_mount(mounts, "/") {
        (
            String::from("/"),
            Arc::clone(root.root()),
            String::from(path),
        )
    } else {
        let mount = covering_mount(mounts, path).ok_or(KernelError::NotFound)?;
        let target = String::from(mount.target());
        let logical = if path == target {
            String::from("/")
        } else {
            String::from(&path[target.len()..])
        };
        (target, Arc::clone(mount.root()), logical)
    };
    let lookup = SliceMounts(mounts);
    walk_logical(
        &lookup,
        &root_path,
        root_inode,
        &logical,
        follow_final,
        creds,
    )
}

/// A mount table view used by [`walk_logical`].
trait MountLookup {
    /// Return a mount whose target is exactly `path`.
    fn mount_exact(&self, path: &str) -> Option<MountPoint>;
}

struct SliceMounts<'a>(&'a [MountPoint]);

impl MountLookup for SliceMounts<'_> {
    fn mount_exact(&self, path: &str) -> Option<MountPoint> {
        covering_mount(self.0, path)
            .filter(|mount| mount.target() == path)
            .cloned()
    }
}

struct SnapshotMounts<'a> {
    mount: &'a MountPoint,
}

impl MountLookup for SnapshotMounts<'_> {
    fn mount_exact(&self, path: &str) -> Option<MountPoint> {
        if self.mount.target() == path {
            Some(self.mount.clone())
        } else {
            None
        }
    }
}

struct WalkFrame {
    /// Canonical logical path of the directory, relative to the walk root.
    logical: String,
    node: InodeRef,
}

/// Core symlink-aware path walker.
///
/// `root_path` is the canonical global path of the logical root (either `/`
/// or a chroot prefix) and `root_inode` is its directory inode. `path` is
/// interpreted relative to that root: a leading `/` means the root itself, so
/// for a chroot `root_path = /mnt` and `path = /lib64` walks `/mnt` + `lib64`.
///
/// Symlink targets are expanded in place: relative targets continue from the
/// link's parent directory and absolute targets restart at `root_path`.
/// `..` pops the tracked directory stack and is clamped at the root, so it can
/// never escape it. More than [`path::MAX_SYMLINKS`] links yield `ELOOP`.
///
/// When `creds` is present, every traversed directory requires search
/// (`X`) permission before its next component is looked up.
///
/// Returns the resolved inode and its canonical global path.
fn walk_logical(
    mounts: &dyn MountLookup,
    root_path: &str,
    root_inode: InodeRef,
    path: &str,
    follow_final: bool,
    creds: Option<&Credentials>,
) -> KernelResult<(InodeRef, String)> {
    if path.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    if path.len() > path::MAX_PATH_LEN {
        return Err(KernelError::Abi(Errno::ENAMETOOLONG));
    }
    if path.as_bytes().contains(&0) {
        return Err(KernelError::InvalidArgument);
    }

    if path.starts_with('/')
        && let Some(result) =
            walk_linear(mounts, root_path, &root_inode, path, follow_final, creds)?
    {
        return Ok(result);
    }

    // Stack of pending names: the next component is at the end.
    let mut pending = Vec::new();
    split_components(path, &mut pending)?;
    pending.reverse();

    let mut frames = Vec::new();
    frames.push(WalkFrame {
        logical: String::from("/"),
        node: root_inode,
    });
    let mut links = 0usize;

    while let Some(name) = pending.pop() {
        if name == "." {
            continue;
        }
        if name == ".." {
            if frames.len() > 1 {
                frames.pop();
            }
            continue;
        }

        let current = frames.last().ok_or(KernelError::NotFound)?;
        let current_node = Arc::clone(&current.node);
        if let Some(creds) = creds
            && current_node.file_type().is_dir()
        {
            InodeMeta::new(current_node.mode(), current_node.uid(), current_node.gid())
                .check_access(creds, AccessMode::EXEC)?;
        }
        let child_logical = join_logical(&current.logical, &name);
        let global = global_path(root_path, &child_logical);
        let last = pending.is_empty();

        // A mount target shadows whatever lives underneath it, and the
        // underlying directory may not even exist (early-boot mounts).
        if let Some(mount) = mounts.mount_exact(&global) {
            let mount_root = Arc::clone(mount.root());
            if last {
                return Ok((mount_root, global));
            }
            frames.push(WalkFrame {
                logical: child_logical,
                node: mount_root,
            });
            continue;
        }

        let child = current_node.lookup(&name)?;

        if child.file_type() == FileType::Symlink && (!last || follow_final) {
            links = links.saturating_add(1);
            if links > path::MAX_SYMLINKS {
                return Err(KernelError::Abi(Errno::ELOOP));
            }
            let target = read_link(&child)?;
            if target.starts_with('/') {
                frames.truncate(1);
            }
            let mut target_components = Vec::new();
            split_components(&target, &mut target_components)?;
            for component in target_components.into_iter().rev() {
                pending.push(component);
            }
            continue;
        }

        if !last {
            if !child.file_type().is_dir() {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
            frames.push(WalkFrame {
                logical: child_logical,
                node: child,
            });
            continue;
        }

        return Ok((child, global));
    }

    let frame = frames.last().ok_or(KernelError::NotFound)?;
    Ok((
        Arc::clone(&frame.node),
        global_path(root_path, &frame.logical),
    ))
}

/// Allocation-light walker for symlink-free absolute paths.
///
/// Returns `Ok(None)` when a `.`, `..` or symlink component needs the full
/// symlink-aware stack walker. For the common case (`/usr/lib/foo`, `/etc/...`)
/// it keeps one canonical path buffer instead of allocating a component vector,
/// a frame stack, per-component path strings and canonical copies.
fn walk_linear(
    mounts: &dyn MountLookup,
    root_path: &str,
    root_inode: &InodeRef,
    path: &str,
    follow_final: bool,
    creds: Option<&Credentials>,
) -> KernelResult<Option<(InodeRef, String)>> {
    let mut current = Arc::clone(root_inode);
    let mut canonical = String::with_capacity(root_path.len().saturating_add(path.len()));
    if root_path == "/" {
        canonical.push('/');
    } else {
        canonical.push_str(root_path);
    }
    let mut components = path.split('/').filter(|part| !part.is_empty()).peekable();
    while let Some(name) = components.next() {
        if name == "." || name == ".." {
            return Ok(None);
        }
        if name.len() > path::MAX_NAME_LEN {
            return Err(KernelError::Abi(Errno::ENAMETOOLONG));
        }
        if let Some(creds) = creds
            && current.file_type().is_dir()
        {
            InodeMeta::new(current.mode(), current.uid(), current.gid())
                .check_access(creds, AccessMode::EXEC)?;
        }
        if !canonical.ends_with('/') {
            canonical.push('/');
        }
        canonical.push_str(name);
        let last = components.peek().is_none();

        if let Some(mount) = mounts.mount_exact(&canonical) {
            let mount_root = Arc::clone(mount.root());
            if last {
                return Ok(Some((mount_root, canonical)));
            }
            current = mount_root;
            continue;
        }

        let child = current.lookup(name)?;
        if child.file_type() == FileType::Symlink {
            if last && !follow_final {
                return Ok(Some((child, canonical)));
            }
            return Ok(None);
        }
        if last {
            return Ok(Some((child, canonical)));
        }
        if !child.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        current = child;
    }
    Ok(Some((current, canonical)))
}

/// Walk `logical` under an already-resolved logical root inside `mounts`.
pub(crate) fn walk_under_root(
    mounts: &[MountPoint],
    root_path: &str,
    root_inode: InodeRef,
    logical: &str,
    follow_final: bool,
    creds: Option<&Credentials>,
) -> KernelResult<(InodeRef, String)> {
    let lookup = SliceMounts(mounts);
    walk_logical(&lookup, root_path, root_inode, logical, follow_final, creds)
}

/// Resolve a path relative to `cwd` inside a logical root.
///
/// Absolute paths are used as-is (relative to the root) and relative ones are
/// joined after the root and then processed by [`chroot_path`].
pub(crate) fn chroot_path(cwd: &str, path: &str) -> KernelResult<String> {
    if path.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    if path.len() > path::MAX_PATH_LEN {
        return Err(KernelError::Abi(Errno::ENAMETOOLONG));
    }
    if path.as_bytes().contains(&0) {
        return Err(KernelError::InvalidArgument);
    }
    if path::is_absolute(path) {
        return Ok(String::from(path));
    }

    let cwd = if cwd.trim_start_matches('/').is_empty() {
        String::from("/")
    } else {
        path::normalize(&format!("/{}", cwd.trim_start_matches('/')))?
    };
    let mut out = String::with_capacity(cwd.len() + path.len() + 1);
    out.push_str(&cwd);
    if cwd != "/" {
        out.push('/');
    }
    out.push_str(path);
    Ok(out)
}

/// Split `path` into validated components, skipping empty ones.
fn split_components(path: &str, out: &mut Vec<String>) -> KernelResult<()> {
    for component in path.split('/') {
        if component.is_empty() {
            continue;
        }
        if component.len() > path::MAX_NAME_LEN {
            return Err(KernelError::Abi(Errno::ENAMETOOLONG));
        }
        if component.as_bytes().contains(&0) {
            return Err(KernelError::InvalidArgument);
        }
        out.push(String::from(component));
    }
    Ok(())
}

/// Read the payload of a symlink inode as a path string.
fn read_link(inode: &InodeRef) -> KernelResult<String> {
    let size = usize::try_from(inode.size()).map_err(|_| KernelError::Abi(Errno::ENAMETOOLONG))?;
    if size == 0 {
        return Err(KernelError::NotFound);
    }
    if size > path::MAX_PATH_LEN {
        return Err(KernelError::Abi(Errno::ENAMETOOLONG));
    }
    let mut buffer = alloc::vec![0u8; size];
    let read = inode.read(0, &mut buffer)?;
    buffer.truncate(read);
    if buffer.is_empty() {
        return Err(KernelError::NotFound);
    }
    String::from_utf8(buffer).map_err(|_| KernelError::InvalidArgument)
}

fn join_logical(parent: &str, name: &str) -> String {
    if parent == "/" {
        let mut out = String::with_capacity(name.len() + 1);
        out.push('/');
        out.push_str(name);
        out
    } else {
        let mut out = String::with_capacity(parent.len() + name.len() + 1);
        out.push_str(parent);
        out.push('/');
        out.push_str(name);
        out
    }
}

fn global_path(root: &str, logical: &str) -> String {
    if root == "/" {
        return String::from(logical);
    }
    if logical == "/" {
        return String::from(root);
    }
    let mut out = String::with_capacity(root.len() + logical.len());
    out.push_str(root);
    out.push_str(logical);
    out
}
