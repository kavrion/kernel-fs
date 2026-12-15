//! Virtual filesystem objects, path walker, permissions and mount registry.
//!
//! The implementation is split by responsibility:
//! - [`node`] defines [`Inode`], file types and cache identity;
//! - [`file`] defines open files, [`FileSystem`] and [`Mount`];
//! - [`permissions`] implements POSIX DAC and capability checks;
//! - [`walk`] resolves symlink-aware paths over a mount table;
//! - [`registry`] wraps the mount namespace in [`Vfs`].

mod file;
mod node;
mod permissions;
mod registry;
mod walk;

#[cfg(test)]
mod tests;

pub use file::{File, FileSystem, InodeFile, Mount, StatFs};
pub(crate) use node::notify_modified;
pub use node::{
    CacheId, DirEntry, FileType, Inode, InodeRef, ModifyHook, S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO,
    S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK, next_fs_id, set_modify_hook,
};
#[cfg(test)]
pub(crate) use node::{HookReset, TEST_HOOK_LOCK};
pub use permissions::{
    ALL_CAPABILITIES, AccessMode, Credentials, InodeMeta, MAX_GROUPS, S_ISVTX, check_access,
    check_create, check_delete, check_open, check_rename, check_sticky_delete, check_truncate,
    check_write, may_access, open_access_mode,
};
pub use registry::Vfs;
pub(crate) use walk::walk_path;
pub use walk::{walk_mount, walk_mount_as, walk_mount_nofollow, walk_mount_nofollow_as};
