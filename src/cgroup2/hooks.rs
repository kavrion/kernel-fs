//! Callbacks used by the cgroup v2 driver.
//!
//! Process hooks back `cgroup.procs`/`cgroup.threads`. The event hook reports
//! `cgroup.events` transitions and directory removals so the kernel crate can
//! translate them into inotify notifications. The CPU hook optionally supplies
//! live CPU accounting for `cpu.stat`; without it the per-node counters updated
//! through `CgroupHandle` are used.

use alloc::string::String;

use kernel_core::sync::SpinLock;

/// Callback returning the current process ID for `cgroup.procs` reads.
pub type CurrentPid = fn() -> u64;
/// Callback validating that a PID exists before it is migrated.
pub type PidExists = fn(u64) -> bool;

/// Kind of transition reported to the cgroup event hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CgroupEventKind {
    /// `cgroup.events:populated` changed for a non-root cgroup.
    Populated,
    /// `cgroup.events:frozen` changed for the cgroup.
    Frozen,
    /// The cgroup directory was removed with `rmdir` (`DELETE_SELF`).
    Removed,
}

/// One cgroup event handed to the kernel hook.
///
/// `path` is the directory path relative to the hierarchy root (`/`, `/a`,
/// `/a/b`). `ino` is the synthetic inode of the cgroup directory itself, the
/// same value returned by `Inode::ino` for that directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CgroupEvent<'a> {
    pub path: &'a str,
    pub ino: u64,
    pub kind: CgroupEventKind,
}

/// Callback invoked synchronously for cgroup event transitions.
///
/// The hook runs after the internal tree lock has been released, so it may
/// read the hierarchy or call back into cgroup attributes. For `Removed` it is
/// invoked after the directory is unlinked from its parent but before its node
/// state is discarded.
pub type CgroupEventHook = fn(&CgroupEvent<'_>);

/// CPU time in nanoseconds supplied by the kernel or accumulated per node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTimes {
    pub usage_ns: u64,
    pub user_ns: u64,
    pub system_ns: u64,
}

/// Callback reporting that `pid` is now a member of the cgroup at `path`.
///
/// The path is relative to the hierarchy root (`/`, `/a`, `/a/b`). The kernel
/// uses it to serve `/proc/<pid>/cgroup`, which systemd reads to discover the
/// delegated cgroup root of user managers and sessions.
pub type PidCgroupHook = fn(pid: u64, path: &str);

/// Callback returning live CPU accounting for a cgroup.
///
/// The hook receives the cgroup directory path and inode. Returning `Some`
/// overrides the stored per-node counters for that `cpu.stat` read; returning
/// `None` falls back to them. The hook is called without the tree lock held.
pub type CpuStatHook = fn(path: &str, ino: u64) -> Option<CpuTimes>;

static CURRENT_PID_HOOK: SpinLock<Option<CurrentPid>> = SpinLock::new(None);
static PID_EXISTS_HOOK: SpinLock<Option<PidExists>> = SpinLock::new(None);
static EVENT_HOOK: SpinLock<Option<CgroupEventHook>> = SpinLock::new(None);
static CPU_STAT_HOOK: SpinLock<Option<CpuStatHook>> = SpinLock::new(None);
static PID_CGROUP_HOOK: SpinLock<Option<PidCgroupHook>> = SpinLock::new(None);

/// Install the process hooks used by `cgroup.procs` and `cgroup.threads`.
///
/// The kernel calls this when it mounts the hierarchy: reads then report the
/// current PID and writes reject PIDs that are not in the process table.
/// Without hooks the driver degrades to an empty read and numeric validation.
pub fn set_process_hooks(current_pid: CurrentPid, pid_exists: PidExists) {
    *CURRENT_PID_HOOK.lock() = Some(current_pid);
    *PID_EXISTS_HOOK.lock() = Some(pid_exists);
}

/// Remove the process hooks (used by host tests).
pub fn clear_process_hooks() {
    *CURRENT_PID_HOOK.lock() = None;
    *PID_EXISTS_HOOK.lock() = None;
}

/// Install the cgroup event hook (populated/frozen transitions and removals).
pub fn set_event_hook(hook: CgroupEventHook) {
    *EVENT_HOOK.lock() = Some(hook);
}

/// Remove the cgroup event hook (used by host tests).
pub fn clear_event_hook() {
    *EVENT_HOOK.lock() = None;
}

/// Install the hook reporting process-to-cgroup migrations.
pub fn set_pid_cgroup_hook(hook: PidCgroupHook) {
    *PID_CGROUP_HOOK.lock() = Some(hook);
}

/// Remove the process-to-cgroup migration hook.
pub fn clear_pid_cgroup_hook() {
    *PID_CGROUP_HOOK.lock() = None;
}

/// Install the optional live CPU accounting provider for `cpu.stat`.
pub fn set_cpu_stat_hook(hook: CpuStatHook) {
    *CPU_STAT_HOOK.lock() = Some(hook);
}

/// Remove the CPU accounting provider (used by host tests).
pub fn clear_cpu_stat_hook() {
    *CPU_STAT_HOOK.lock() = None;
}

#[allow(dead_code)]
pub(crate) fn current_pid() -> u64 {
    let hook = *CURRENT_PID_HOOK.lock();
    hook.map_or(0, |hook| hook())
}

pub(crate) fn pid_exists(pid: u64) -> bool {
    let hook = *PID_EXISTS_HOOK.lock();
    hook.is_none_or(|hook| hook(pid))
}

pub(crate) fn notify_pid_cgroup(pid: u64, path: &str) {
    let hook = *PID_CGROUP_HOOK.lock();
    if let Some(hook) = hook {
        hook(pid, path);
    }
}

pub(crate) fn cpu_stat_from_hook(path: &str, ino: u64) -> Option<CpuTimes> {
    let hook = *CPU_STAT_HOOK.lock();
    hook.and_then(|hook| hook(path, ino))
}

/// Event collected while the tree lock is held, emitted after releasing it.
pub(crate) struct PendingEvent {
    pub(crate) path: String,
    pub(crate) ino: u64,
    pub(crate) kind: CgroupEventKind,
}

impl PendingEvent {
    pub(crate) fn new(path: String, ino: u64, kind: CgroupEventKind) -> Self {
        Self { path, ino, kind }
    }
}

/// Deliver collected events in order. The hook pointer is copied out of its
/// lock before calling, so the hook may replace or clear itself safely.
pub(crate) fn emit_events(events: &[PendingEvent]) {
    if events.is_empty() {
        return;
    }
    let hook = *EVENT_HOOK.lock();
    let Some(hook) = hook else {
        return;
    };
    for event in events {
        hook(&CgroupEvent {
            path: &event.path,
            ino: event.ino,
            kind: event.kind,
        });
    }
}
