//! Minimal cgroup v2 driver.
//!
//! systemd mounts a unified cgroup hierarchy on `/sys/fs/cgroup` during boot.
//! This driver provides the virtual superblock and an in-memory directory tree
//! so slices (`system.slice`, `init.scope`, ...) can be created and inspected
//! even when no scheduler controller can enforce limits:
//!
//! ```text
//! /sys/fs/cgroup/{cgroup.controllers,cgroup.subtree_control,...}
//! /sys/fs/cgroup/system.slice/...
//! ```
//!
//! Every directory exports the standard core attributes plus the `memory.*`
//! and `pids.*` files that systemd probes. `mkdir` and `rmdir` manage the
//! tree, `cgroup.subtree_control` accepts the systemd-style
//! `+controller`/`-controller` tokens, and `cgroup.procs`/`cgroup.threads`
//! validate the written PIDs through hooks installed by the kernel. Written
//! PIDs are recorded per node so `pids.current`, `pids.peak` and
//! `cgroup.events` stay coherent inside the in-memory model.
//!
//! Limits are stored per node using `u64::MAX` for the `max` token and are
//! never enforced: there is no accounting or scheduler behind them.
//! Read-only attributes fail with `EROFS`; malformed limits and PIDs fail with
//! `EINVAL`. All nodes are owned by `0:0` with mode `0755` (directories) or
//! `0644` (files).
//!
//! The implementation is split by responsibility: [`inode`] owns the VFS
//! inodes and the [`Cgroup2Fs`] entry point, [`attr`] maps attribute names to
//! payloads and writes, [`state`] keeps the per-node mutable state and
//! [`hooks`] stores the process callbacks.

mod attr;
mod hooks;
mod inode;
mod state;

#[cfg(test)]
mod tests;

#[cfg(test)]
use self::attr::Attr;
#[cfg(test)]
use self::inode::{DIR_MODE, FILE_MODE, ROOT_INO};

pub use self::attr::CONTROLLERS;
pub use self::hooks::{CurrentPid, PidExists, clear_process_hooks, set_process_hooks};
pub use self::inode::Cgroup2Fs;
