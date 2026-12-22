//! Dynamic symbolic links stored by devtmpfs.
//!
//! The table is global, like the dynamic character and block registries, so a
//! lookup from a freshly synthesized `/dev/<dir>` or from another mount sees
//! the same links. Inode numbers come from a dedicated range and stay stable
//! while the link exists.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::char;
use crate::path;
use crate::vfs::{FileType, Inode, InodeRef, S_IFLNK};

use super::DeviceMeta;

/// Permissions of a symbolic link (`S_IFLNK | 0o777`).
const LINK_PERMISSIONS: u32 = 0o777;
/// First inode number handed out to a dynamic symlink.
///
/// Block nodes start at 256 and dynamic character nodes at 512; the high base
/// keeps both registries and the symlink table disjoint.
const FIRST_SYMLINK_INO: u64 = 0x2000_0000;

/// Dynamic symlinks keyed by their path relative to `/dev`.
static SYMLINKS: SpinLock<BTreeMap<String, Arc<SymlinkInode>>> = SpinLock::new(BTreeMap::new());
/// Inode source for dynamic symlinks.
static NEXT_SYMLINK_INO: AtomicU64 = AtomicU64::new(FIRST_SYMLINK_INO);

/// One dynamic symbolic link.
struct SymlinkInode {
    ino: Ino,
    meta: DeviceMeta,
    target: String,
}

impl SymlinkInode {
    fn new(ino: Ino, target: &str) -> Self {
        Self {
            ino,
            meta: DeviceMeta::new(Mode::new(S_IFLNK | LINK_PERMISSIONS)),
            target: String::from(target),
        }
    }
}

impl Inode for SymlinkInode {
    fn ino(&self) -> Ino {
        self.ino
    }

    fn mode(&self) -> Mode {
        self.meta.mode()
    }

    fn uid(&self) -> u32 {
        self.meta.uid()
    }

    fn gid(&self) -> u32 {
        self.meta.gid()
    }

    fn set_mode(&self, mode: Mode) -> KernelResult<()> {
        self.meta.set_mode(mode);
        Ok(())
    }

    fn set_owner(&self, uid: u32, gid: u32) -> KernelResult<()> {
        self.meta.set_owner(uid, gid);
        Ok(())
    }

    fn size(&self) -> u64 {
        self.target.len() as u64
    }

    fn file_type(&self) -> FileType {
        FileType::Symlink
    }

    fn read(&self, offset: u64, buffer: &mut [u8]) -> KernelResult<usize> {
        let target = self.target.as_bytes();
        if offset >= target.len() as u64 || buffer.is_empty() {
            return Ok(0);
        }
        let start = offset as usize;
        let count = core::cmp::min(buffer.len(), target.len() - start);
        buffer[..count].copy_from_slice(&target[start..start + count]);
        Ok(count)
    }

    fn write(&self, _offset: u64, _data: &[u8]) -> KernelResult<usize> {
        Err(KernelError::Abi(Errno::EINVAL))
    }

    fn truncate(&self, _size: u64) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EINVAL))
    }
}

/// Validate the payload of a symbolic link.
///
/// Empty targets, embedded NULs and targets longer than `PATH_MAX` are
/// rejected with [`KernelError::InvalidArgument`], matching tmpfs.
pub(super) fn validate_target(target: &str) -> KernelResult<()> {
    if target.is_empty() || target.len() > path::MAX_PATH_LEN || target.as_bytes().contains(&0) {
        return Err(KernelError::InvalidArgument);
    }
    Ok(())
}

/// True if `path` cannot be used because of an existing symlink.
///
/// The check covers the exact path, a symlink directly above any component
/// (`a` blocks `a/b`) and a symlink below the path (`a/b` blocks `a`).
fn conflicts(table: &BTreeMap<String, Arc<SymlinkInode>>, path: &str) -> bool {
    if table.contains_key(path) {
        return true;
    }
    if table.keys().any(|key| {
        key.strip_prefix(path)
            .is_some_and(|rest| rest.starts_with('/'))
    }) {
        return true;
    }
    let mut cursor = 0;
    while let Some(offset) = path[cursor..].find('/') {
        let end = cursor + offset;
        if table.contains_key(&path[..end]) {
            return true;
        }
        cursor = end + 1;
    }
    false
}

/// Create the symlink `full` (relative to `/dev`) with payload `target`.
///
/// The caller validates the leaf name and target and checks collisions with
/// the static and dynamic device tables. A conflicting symlink path returns
/// [`KernelError::AlreadyExists`].
pub(super) fn create(full: &str, target: &str) -> KernelResult<InodeRef> {
    let mut table = SYMLINKS.lock();
    if conflicts(&table, full) {
        return Err(KernelError::AlreadyExists);
    }
    let ino = Ino::new(NEXT_SYMLINK_INO.fetch_add(1, Ordering::Relaxed));
    let node = Arc::new(SymlinkInode::new(ino, target));
    table.insert(String::from(full), Arc::clone(&node));
    Ok(node as InodeRef)
}

/// Build a static symlink inode owned by the fixed `/dev` tree.
///
/// Static links (`fd`, `stdin`, `stdout`, `stderr`) are inserted directly in
/// the root directory children, so they do not consume a dynamic entry from
/// the shared symlink table and cannot collide with `/dev/log` style links.
pub(super) fn static_link(ino: Ino, target: &str) -> InodeRef {
    Arc::new(SymlinkInode::new(ino, target)) as InodeRef
}

/// Clone the symlink inode at `full`, if present.
pub(super) fn lookup(full: &str) -> Option<InodeRef> {
    let table = SYMLINKS.lock();
    table.get(full).map(|node| Arc::clone(node) as InodeRef)
}

/// True if a symlink exists at `full`.
pub(super) fn exists(full: &str) -> bool {
    SYMLINKS.lock().contains_key(full)
}

/// Remove the symlink at `full`.
///
/// Returns `true` when a link was removed and `false` when the name was not a
/// symlink.
pub(super) fn remove(full: &str) -> bool {
    SYMLINKS.lock().remove(full).is_some()
}

/// True if registering a device path would collide with a symlink.
pub(super) fn conflicts_with_registration(path: &str) -> bool {
    let table = SYMLINKS.lock();
    conflicts(&table, path)
}

/// Direct children of `prefix` as `(leaf, ino)`, sorted by path.
pub(super) fn dir_entries(prefix: &str) -> alloc::vec::Vec<(String, Ino)> {
    let table = SYMLINKS.lock();
    table
        .iter()
        .filter_map(|(path, node)| {
            let rest = if prefix.is_empty() {
                path.as_str()
            } else {
                path.strip_prefix(prefix)?.strip_prefix('/')?
            };
            if rest.is_empty() || rest.contains('/') {
                return None;
            }
            Some((String::from(rest), node.ino()))
        })
        .collect()
}

/// Drop symlinks whose parent directory no longer exists.
///
/// Dynamic character directories disappear when their last child is
/// unregistered; links inside them are pruned so stale names neither linger
/// nor block a later registration. Root, `pts` and `shm` are static.
pub(super) fn prune_dead_parents() {
    let mut table = SYMLINKS.lock();
    table.retain(|path, _| match path.rfind('/') {
        None => true,
        Some(index) => {
            let parent = &path[..index];
            parent == "pts" || parent == "shm" || char::directory(parent).is_some()
        }
    });
}

/// Remove every dynamic symlink and reset the inode counter.
///
/// Host tests call this between cases; the boot path never needs it.
pub fn reset_symlinks() {
    SYMLINKS.lock().clear();
    NEXT_SYMLINK_INO.store(FIRST_SYMLINK_INO, Ordering::Relaxed);
}
