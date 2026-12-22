//! kernel-fs: virtual filesystem, mount registry and filesystem drivers.
//!
//! Layering: `kernel` composes this crate; `kernel-fs` depends on
//! `kernel-abi`, `kernel-core` and the local `ext4-ro` reader. No `unsafe` is
//! allowed here.
//!
//! Implemented today:
//! - path normalization and relative resolution ([`path`]);
//! - VFS traits and mount registry ([`vfs`], [`mount`]);
//! - a working in-memory tmpfs ([`tmpfs`]);
//! - a read-only view over the boot cpio archive ([`cpio_fs`]);
//! - a devtmpfs with character devices, console callbacks, dynamic block/char
//!   registries and dynamic symlinks ([`devfs`]);
//! - a minimal `devpts` view over the native PTY layer ([`devpts`]);
//! - ext4 RO/RW over any [`block::BlockDevice`] ([`ext4_fs`]); RW needs a
//!   writable device and has no journal yet;
//! - MBR/GPT partition parsing and a partition-scoped block device
//!   ([`partition`], [`PartitionDevice`]);
//! - ext4/btrfs superblock probes that fail with `NotSupported` after magic
//!   checks ([`ext4`], [`btrfs`]);
//! - a read-only procfs backed by a kernel snapshot ([`procfs`]);
//! - a read/write overlay with whiteouts and copy-up ([`overlay`]);
//! - a read-write 9P2000.L client over [`ninep::NinePChannel`] ([`ninep`]);
//! - a minimal read-only sysfs for `class/tty` ([`sysfs`]);
//! - a minimal in-memory cgroup v2 hierarchy ([`cgroup2`]).
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod block;
pub mod btrfs;
pub mod cgroup2;
pub mod char;
pub mod cpio_fs;
pub mod devfs;
pub mod devpts;
pub mod ext4;
pub mod ext4_fs;
pub mod iso9660;
pub mod mount;
pub mod ninep;
pub mod overlay;
pub mod partition;
pub mod path;
pub mod procfs;
pub mod squashfs;
pub mod sysfs;
pub mod tmpfs;
pub mod vfat;
pub mod vfs;

pub use block::{BlockDevice, PartitionDevice, SECTOR_SIZE};
pub use btrfs::Btrfs;
pub use cgroup2::Cgroup2Fs;
pub use char::{CharDevice, CharDeviceEntry, CharDirEntry, DeviceMapping};
pub use cpio_fs::{CpioEntrySpec, CpioFs};
pub use devfs::DevFs;
pub use devpts::DevPtsFs;
pub use ext4::Ext4;
pub use ext4_fs::{Ext4Device, Ext4Fs};
pub use iso9660::Iso9660Fs;
pub use mount::{
    DetachedMountTree, MountAttrUpdate, MountFlags, MountNamespace, MountNamespaceRegistry,
    MountPoint, MountPropagation, OpenTree, apply_mount_attr_update, flags_from_mount_attrs,
    initial_namespace, install_initial_namespace, set_initial_namespace, unshare_mount_namespace,
};
pub use ninep::{NinePChannel, NinePFs, NinePInode, Qid};
pub use overlay::{OverlayConfig, OverlayFs};
pub use partition::{Partition, PartitionKind, read_partitions, read_partitions_with_capacity};
pub use procfs::ProcFs;
pub use squashfs::SquashFs;
pub use sysfs::SysFs;
pub use tmpfs::{Tmpfs, TmpfsMountOptions, parse_mount_options};
pub use vfat::VFatFs;
pub use vfs::{
    ALL_CAPABILITIES, AccessMode, CacheId, Credentials, DirEntry, File, FileSystem, FileType,
    Inode, InodeFile, InodeMeta, InodeRef, MAX_GROUPS, ModifyHook, Mount, StatFs, Vfs, next_fs_id,
    set_modify_hook,
};
