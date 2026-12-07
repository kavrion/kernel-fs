//! kernel-fs: virtual filesystem, mount registry and filesystem drivers.
//!
//! Layering: `kernel` composes this crate; `kernel-fs` depends only on
//! `kernel-abi` and `kernel-core`. No `unsafe` is allowed here.
//!
//! Implemented today:
//! - path normalization and relative resolution ([`path`]);
//! - VFS traits and mount registry ([`vfs`], [`mount`]);
//! - a working in-memory tmpfs ([`tmpfs`]);
//! - ext4/btrfs superblock probes that fail with `NotSupported` after magic
//!   checks ([`ext4`], [`btrfs`]);
//! - overlay/proc/sys/dev driver placeholders.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod btrfs;
pub mod devfs;
pub mod ext4;
pub mod mount;
pub mod overlay;
pub mod path;
pub mod procfs;
pub mod sysfs;
pub mod tmpfs;
pub mod vfs;

pub use btrfs::Btrfs;
pub use devfs::DevFs;
pub use ext4::Ext4;
pub use mount::{MountFlags, MountPoint};
pub use overlay::{OverlayConfig, OverlayFs};
pub use procfs::ProcFs;
pub use sysfs::SysFs;
pub use tmpfs::Tmpfs;
pub use vfs::{
    DirEntry, File, FileSystem, FileType, Inode, InodeFile, InodeRef, Mount, StatFs, Vfs,
};
