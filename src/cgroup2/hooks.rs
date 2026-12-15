//! Process callbacks used by `cgroup.procs` and `cgroup.threads`.

use kernel_core::sync::SpinLock;

/// Callback returning the current process ID for `cgroup.procs` reads.
pub type CurrentPid = fn() -> u64;
/// Callback validating that a PID exists before it is migrated.
pub type PidExists = fn(u64) -> bool;

static CURRENT_PID_HOOK: SpinLock<Option<CurrentPid>> = SpinLock::new(None);
static PID_EXISTS_HOOK: SpinLock<Option<PidExists>> = SpinLock::new(None);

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

pub(crate) fn current_pid() -> u64 {
    (*CURRENT_PID_HOOK.lock()).map_or(0, |hook| hook())
}

pub(crate) fn pid_exists(pid: u64) -> bool {
    (*PID_EXISTS_HOOK.lock()).is_none_or(|hook| hook(pid))
}
