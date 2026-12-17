//! Minimal synthetic sysfs.
//!
//! The driver exposes the device-model slice that systemd/udev need to
//! enumerate the console, block, network, input and TPM devices:
//!
//! ```text
//! /sys/class/{tty,block,net,input,tpm}/<device> -> ../../devices/virtual/<class>/<device>
//! /sys/dev/char/<major:minor> -> /sys/devices/virtual/<class>/<device>
//! /sys/dev/block/<major:minor> -> /sys/devices/virtual/block/<device>
//! /sys/devices/virtual/{tty,block,net,input,tpm}/<device>/{dev,uevent,subsystem,...}
//! /sys/fs/cgroup
//! ```
//!
//! Terminals (`console`, `ptmx`, `tty`, `tty1`, `ttyS0`) publish `dev`,
//! `uevent` and `subsystem`; the set matches the TTY replay in
//! `kernel/src/net/uevent.rs`. Block devices (`nvme0n1`, `vda`, `vda1`) publish the same
//! attributes plus `size`; their `major:minor` pair and size follow the live
//! devfs registry when the name is registered. `eth0` and `lo` publish `uevent`,
//! `subsystem`, `ifindex`, `type` and `address` (network interfaces have no
//! `dev`). `event0` publishes `dev`, `uevent` and `subsystem` with the Linux
//! input major 13. `tpm0` publishes `dev` (`10:224`), `uevent`, `subsystem`
//! and read-only `tpm_version_major` (`2`).
//!
//! `/sys/class/<class>/<name>` and `/sys/dev/{char,block}/MAJOR:MINOR` are real
//! synthetic symlinks to the canonical `/sys/devices/virtual/...` directory;
//! class links match the `../../devices/...` layout of Linux so libudev
//! canonicalizes enumeration and netlink paths identically. The `/sys/dev`
//! entries are the reverse lookup used by libudev's
//! `sd_device_new_from_devnum()` (for example `/dev/ttyS0` with `4:64`).
//!
//! `dev` reports the Linux `major:minor` pair, `uevent` the newline-terminated
//! hotplug-style `KEY=VALUE` lines and `subsystem` is a symlink to
//! `/sys/class/<class>`. `uevent` is writable (`0644`) and accepts the Linux
//! synthetic actions (`add`, `remove`, `change`, ...); valid writes are passed
//! to the hook installed with [`set_uevent_hook`] so the kernel can re-emit
//! them through `NETLINK_KOBJECT_UEVENT`. Every other mutation fails with
//! `EROFS`, `size` is reported in 512-byte sectors and nothing is cached
//! between operations.

use alloc::sync::Arc;

use kernel_core::KernelResult;

use crate::mount::MountFlags;
use crate::vfs::{FileSystem, InodeRef};

mod attr;
mod catalog;
mod node;
mod uevent;

#[cfg(test)]
mod replay_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tpm_tests;

pub use self::uevent::{Uevent, UeventAction, UeventHook, clear_uevent_hook, set_uevent_hook};

use node::SysNode;

/// Synthetic sysfs driver.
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
