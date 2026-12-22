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
//! Every directory exports the standard core attributes plus the `memory.*`,
//! `pids.*` and `cpu.*` files that systemd probes. `mkdir` and `rmdir` manage
//! the tree, `cgroup.subtree_control` accepts the systemd-style
//! `+controller`/`-controller` tokens, and `cgroup.procs`/`cgroup.threads`
//! validate the written PIDs through hooks installed by the kernel. Recorded
//! PIDs and threads keep `pids.current`, `pids.peak` and `cgroup.events`
//! coherent inside the in-memory model.
//!
//! Event transitions (`populated`, `frozen` and directory removal) are
//! delivered through [`set_event_hook`] after the tree lock is released, and
//! `cpu.stat` reports per-node nanosecond counters updated through
//! [`CgroupHandle`] or an optional kernel hook installed with
//! [`set_cpu_stat_hook`]. Limits are stored per node using `u64::MAX` for the
//! `max` token and are never enforced: there is no scheduler behind them.
//! Read-only attributes fail with `EROFS`; malformed limits and PIDs fail with
//! `EINVAL`. All nodes are owned by `0:0` with mode `0755` (directories) or
//! `0644` (files).
//!
//! The implementation is split by responsibility: [`inode`] owns the VFS
//! inodes, mount entry points and handles, [`attr`] maps attribute names to
//! payloads and writes, [`state`] keeps the per-node mutable state, and
//! [`hooks`] stores the kernel callbacks.

mod attr;
mod hooks;
mod inode;
mod state;

#[cfg(test)]
mod tests;

#[cfg(test)]
use self::attr::Attr;
#[cfg(test)]
use self::inode::{DIR_MODE, FILE_MODE};
#[cfg(test)]
use self::state::ROOT_INO;

pub use self::attr::CONTROLLERS;
pub use self::hooks::{
    CgroupEvent, CgroupEventHook, CgroupEventKind, CpuStatHook, CpuTimes, CurrentPid,
    PidCgroupHook, PidExists, clear_cpu_stat_hook, clear_event_hook, clear_pid_cgroup_hook,
    clear_process_hooks, set_cpu_stat_hook, set_event_hook, set_pid_cgroup_hook, set_process_hooks,
};
pub use self::inode::{Cgroup2Fs, Cgroup2Mount, CgroupHandle};
