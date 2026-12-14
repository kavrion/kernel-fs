//! Minimal read-only sysfs.
//!
//! The driver exposes the device-model slice that systemd/udev need to
//! enumerate the console, block, network and input devices:
//!
//! ```text
//! /sys/class/{tty,block,net,input}/<device>/{...}
//! /sys/dev/char/<major:minor> -> /sys/devices/virtual/<class>/<device>
//! /sys/dev/block/<major:minor> -> /sys/devices/virtual/block/<device>
//! /sys/devices/virtual/{tty,block,net,input}/<device>/{...}
//! /sys/fs/cgroup
//! ```
//!
//! Terminals (`console`, `tty1`, `ttyS0`) publish `dev`, `uevent` and
//! `subsystem`. Block devices (`nvme0n1`, `vda`, `vda1`) publish the same
//! attributes plus `size` on the `/sys/devices/virtual/block` side; their
//! `major:minor` pair and size follow the live devfs registry when the name is
//! registered. `eth0` publishes `uevent`, `subsystem`, `ifindex`, `type` and
//! `address` (network interfaces have no `dev`). `event0` publishes `dev`,
//! `uevent` and `subsystem` with the Linux input major 13.
//!
//! `/sys/dev/char` and `/sys/dev/block` are the reverse lookup that libudev's
//! `sd_device_new_from_devnum()` uses to turn `stat(2)` device numbers back
//! into a canonical `/sys/devices/...` path (for example `/dev/ttyS0` with
//! `4:64`). The entries are real synthetic symlinks, not copies of the target
//! directory.
//!
//! `dev` reports the Linux `major:minor` pair, `uevent` the newline-terminated
//! hotplug-style `KEY=VALUE` lines and `subsystem` is a symlink to
//! `/sys/class/<class>`. Every inode is synthetic and read-only: mutations fail
//! with `EROFS`, `size` is reported in 512-byte sectors and nothing is cached
//! between operations.

use alloc::sync::Arc;

use kernel_core::KernelResult;

use crate::mount::MountFlags;
use crate::vfs::{FileSystem, InodeRef};

mod attr;
mod catalog;
mod node;

#[cfg(test)]
mod tests;

use node::SysNode;

/// Read-only sysfs driver.
#[derive(Clone, Copy, Debug, Default)]
pub struct SysFs;

impl SysFs {
    pub const fn new() -> Self {
        Self
    }
}

impl FileSystem for SysFs {
    fn name(&self) -> &'static str {
        "sysfs"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Ok(Arc::new(SysNode::root()))
    }
}
