//! Procfs backend trait, snapshot records and installation lock.

use super::*;

/// One process snapshot served by [`ProcBackend::process`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcProcess {
    /// Process ID.
    pub pid: u64,
    /// Parent process ID.
    pub ppid: u64,
    /// Process group ID.
    pub pgid: u64,
    /// Session ID.
    pub sid: u64,
    /// Linux `/proc/<pid>/stat` state letter (`R`, `S`, `Z`, `X`).
    pub state: u8,
    /// NUL-separated argument vector, including the trailing NUL.
    pub cmdline: Vec<u8>,
    /// Text block for `/proc/<pid>/maps`.
    pub maps: Vec<u8>,
    /// Target of `/proc/<pid>/exe`, without a trailing NUL.
    pub exe: Vec<u8>,
    /// Total virtual size of the mapped VMAs.
    pub vm_size: u64,
    /// Resident pages, or `None` when the backend does not track residency.
    pub rss_pages: Option<u64>,
    /// Start time in timer ticks, or zero when the backend does not track it.
    pub start_ticks: u64,
    /// User-mode CPU time in Linux `USER_HZ` (100 Hz) clock ticks.
    pub utime_ticks: u64,
    /// Kernel-mode CPU time in Linux `USER_HZ` (100 Hz) clock ticks.
    pub stime_ticks: u64,
    /// Inheritable capability set (`CapInh`).
    pub cap_inheritable: u64,
    /// Permitted capability set (`CapPrm`).
    pub cap_permitted: u64,
    /// Effective capability set (`CapEff`).
    pub cap_effective: u64,
    /// Bounding capability set (`CapBnd`).
    pub cap_bounding: u64,
    /// Ambient capability set (`CapAmb`).
    pub cap_ambient: u64,
    /// Real user ID.
    pub uid: u32,
    /// Effective user ID.
    pub euid: u32,
    /// Saved set-user-ID.
    pub suid: u32,
    /// Filesystem user ID.
    pub fsuid: u32,
    /// Real group ID.
    pub gid: u32,
    /// Effective group ID.
    pub egid: u32,
    /// Saved set-group-ID.
    pub sgid: u32,
    /// Filesystem group ID.
    pub fsgid: u32,
    /// Blocked signal mask (`SigBlk`).
    pub signal_blocked: u64,
    /// Per-thread pending signal mask (`SigPnd`).
    pub signal_pending: u64,
    /// Explicitly ignored signal mask (`SigIgn`).
    pub signal_ignored: u64,
    /// Caught signal handlers mask (`SigCgt`).
    pub signal_caught: u64,
}
/// Per-descriptor metadata for `/proc/<pid>/fdinfo/<fd>`.
///
/// The backend fills this snapshot from its descriptor table; procfs only
/// formats it. `pid` is set for pidfd descriptors, which Linux reports with an
/// extra `Pid:` line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcFdInfo {
    /// Current file offset.
    pub pos: u64,
    /// `O_*` flags reported by `F_GETFL` plus `O_CLOEXEC`.
    pub flags: u32,
    /// Mount identity that owns the descriptor path, or 0 when unknown.
    pub mnt_id: u64,
    /// Inode number reported by `fstat`.
    pub ino: u64,
    /// Target PID of a pidfd descriptor.
    pub pid: Option<u64>,
}

/// Kernel-state source for [`ProcFs`].
///
/// Implementations must be cheap and must not block. Every method returns an
/// owned snapshot so procfs never holds a kernel lock while formatting or
/// copying to a reader.
pub trait ProcBackend: Send + Sync {
    /// Monotonic uptime in timer ticks.
    fn uptime_ticks(&self) -> u64;

    /// Timer frequency used to format [`uptime_ticks`](Self::uptime_ticks).
    fn ticks_per_second(&self) -> u64 {
        100
    }
    /// Text for `/proc/meminfo`.
    fn meminfo(&self) -> Vec<u8>;

    /// Text for `/proc/mounts`.
    fn mounts(&self) -> Vec<u8>;

    /// Text for `/proc/version`; the default keeps the boot banner.
    fn version(&self) -> Vec<u8> {
        VERSION.to_vec()
    }
    /// Text for `/proc/cmdline`; the default keeps the historical value.
    fn cmdline(&self) -> Vec<u8> {
        CMDLINE.to_vec()
    }
    /// Text for `/proc/filesystems`; the default lists the built-in drivers.
    fn filesystems(&self) -> Vec<u8> {
        FILESYSTEMS.to_vec()
    }
    /// Text for `/proc/self/mountinfo`; the default mirrors [`Self::mounts`].
    fn mountinfo(&self) -> Vec<u8> {
        self.mounts()
    }
    /// Text for `/proc/self/cgroup`; the default reports one unified root.
    fn cgroup(&self) -> Vec<u8> {
        CGROUP.to_vec()
    }
    /// Text for `/proc/<pid>/cgroup`; backends with membership tracking
    /// override this while the default mirrors [`Self::cgroup`].
    fn cgroup_for(&self, _pid: u64) -> Vec<u8> {
        self.cgroup()
    }
    /// Text for `/proc/devices`; the default lists the fixed character nodes.
    fn devices(&self) -> Vec<u8> {
        DEVICES.to_vec()
    }
    /// Text for `/proc/partitions`; the default only emits the header.
    fn partitions(&self) -> Vec<u8> {
        PARTITIONS.to_vec()
    }
    /// Text for `/proc/loadavg`.
    ///
    /// The default derives `running/total` and `last_pid` from the process
    /// snapshot and reports zero load averages when no scheduler load metric
    /// exists.
    fn loadavg(&self) -> Vec<u8> {
        let mut running = 0usize;
        let mut total = 0usize;
        let mut last = 0u64;
        for pid in self.process_ids() {
            let Some(process) = self.process(pid) else {
                continue;
            };
            total += 1;
            if matches!(process.state, b'R' | b'D') {
                running += 1;
            }
            last = last.max(pid);
        }
        if total == 0 {
            running = 1;
            total = 1;
            last = self.self_pid();
        }
        format!("0.00 0.00 0.00 {running}/{total} {last}\n").into_bytes()
    }

    /// Text for `/proc/kmsg`; the kernel backend returns the captured log.
    fn kmsg(&self) -> Vec<u8> {
        Vec::new()
    }

    /// PIDs currently present in the process table.
    fn process_ids(&self) -> Vec<u64>;

    /// Live snapshot of `pid`, or `None` when it does not exist.
    fn process(&self, pid: u64) -> Option<ProcProcess>;

    /// Effective user and group IDs reported as the owner of `/proc/<pid>/*`.
    ///
    /// Backends with a cheap credential lookup should override this; the
    /// default reuses the full process snapshot.
    fn process_owner(&self, pid: u64) -> Option<(u32, u32)> {
        self.process(pid)
            .map(|process| (process.euid, process.egid))
    }

    /// Open descriptor numbers of `pid`, used by `/proc/<pid>/fd`.
    fn process_fds(&self, _pid: u64) -> Vec<u64> {
        Vec::new()
    }
    /// Metadata for `/proc/<pid>/fdinfo/<fd>`.
    ///
    /// Returns `None` when the descriptor is not open. Backends that cannot
    /// see the descriptor table keep the default and procfs serves an empty
    /// `fdinfo` directory.
    fn fdinfo(&self, _pid: u64, _fd: u64) -> Option<ProcFdInfo> {
        None
    }
    /// PID of the running process, used to resolve `/proc/self`.
    fn self_pid(&self) -> u64;

    /// Target of the `exe` or `fd/N` symlink under `/proc/<pid>`.
    fn readlink(&self, pid: u64, name: &str) -> Option<Vec<u8>>;

    /// Hostname of the current UTS namespace for `/proc/sys/kernel/hostname`.
    ///
    /// Returning `None` keeps the static fallback used by early boot and host
    /// tests without a registered backend.
    fn hostname(&self) -> Option<Vec<u8>> {
        None
    }

    /// Domain name of the current UTS namespace.
    fn domainname(&self) -> Option<Vec<u8>> {
        None
    }

    /// Store the hostname of the current UTS namespace.
    ///
    /// Returning `None` falls back to the internal static buffer; `Some(Err)`
    /// propagates the capability/validation error to the writer.
    fn set_hostname(&self, _name: &str) -> Option<KernelResult<()>> {
        None
    }

    /// Store the domain name of the current UTS namespace.
    fn set_domainname(&self, _name: &str) -> Option<KernelResult<()>> {
        None
    }

    /// IPv4 ping socket GID range `(low, high)` for
    /// `/proc/sys/net/ipv4/ping_group_range`.
    ///
    /// Returning `None` keeps the local fallback used by early boot and host
    /// tests without a registered backend.
    fn ping_group_range(&self) -> Option<(u32, u32)> {
        None
    }

    /// Update IPv4 ping socket GID range.
    ///
    /// Returning `None` falls back to the local static buffer; `Some(Err)`
    /// propagates validation errors to the writer.
    fn set_ping_group_range(&self, _low: u32, _high: u32) -> Option<KernelResult<()>> {
        None
    }

    /// Authorize access to `/proc/<pid>/*` for the calling process.
    ///
    /// Backends with credential access implement the ptrace-style policy
    /// (same uid or `CAP_SYS_PTRACE`); the default allows access for early
    /// boot fixtures and host tests.
    fn check_process_access(&self, _pid: u64, _writable: bool) -> KernelResult<()> {
        Ok(())
    }

    /// Text for `/proc/stat`.
    fn proc_stat(&self) -> Vec<u8> {
        STAT.to_vec()
    }

    /// Text for `/proc/cpuinfo`.
    fn cpuinfo(&self) -> Vec<u8> {
        CPUINFO.to_vec()
    }

    /// Text for `/proc/net/<name>`, or `None` when unknown.
    fn proc_net(&self, name: &str) -> Option<Vec<u8>> {
        default_net_file(name)
    }

    /// Environment block for `/proc/<pid>/environ` (NUL separated).
    fn environ(&self, _pid: u64) -> Vec<u8> {
        Vec::new()
    }

    /// Auxiliary vector bytes for `/proc/<pid>/auxv`.
    fn auxv(&self, _pid: u64) -> Vec<u8> {
        default_auxv()
    }

    /// Text for `/proc/<pid>/smaps`.
    fn smaps(&self, _pid: u64) -> Vec<u8> {
        Vec::new()
    }

    /// Text for `/proc/<pid>/io`.
    fn io(&self, _pid: u64) -> Vec<u8> {
        b"rchar: 0\nwchar: 0\nsyscr: 0\nsyscw: 0\nread_bytes: 0\nwrite_bytes: 0\ncancelled_write_bytes: 0\n".to_vec()
    }

    /// Text for `/proc/<pid>/sched`.
    fn sched(&self, _pid: u64) -> Vec<u8> {
        Vec::new()
    }

    /// Thread IDs belonging to the thread group of `pid`.
    fn thread_ids(&self, pid: u64) -> Vec<u64> {
        alloc::vec![pid]
    }

    /// Stored command name of task `pid`, or `None` to derive it from the
    /// process snapshot.
    fn comm(&self, _pid: u64) -> Option<Vec<u8>> {
        None
    }

    /// Store a task command name written through `/proc/<pid>/comm`.
    ///
    /// Returning `None` falls back to the procfs-local table.
    fn set_comm(&self, _pid: u64, _name: &[u8]) -> Option<KernelResult<()>> {
        None
    }

    /// Number of threads in the thread group of `pid`.
    fn thread_count(&self, pid: u64) -> u64 {
        u64::try_from(self.thread_ids(pid).len())
            .unwrap_or(1)
            .max(1)
    }

    /// Read target process memory for `/proc/<pid>/mem`.
    ///
    /// Returning `None` reports `EIO`; backends that can address the target
    /// address space return the number of bytes copied.
    fn read_memory(&self, _pid: u64, _offset: u64, _buf: &mut [u8]) -> Option<KernelResult<usize>> {
        None
    }
}

static BACKEND: SpinLock<Option<&'static dyn ProcBackend>> = SpinLock::new(None);

/// Install the global procfs backend.
///
/// The kernel calls this once from `vfs::setup`; repeated calls replace the
/// previous implementation. Tests use [`clear_backend`] to restore fallback
/// behavior.
pub fn set_backend(backend: &'static dyn ProcBackend) {
    *BACKEND.lock() = Some(backend);
}
/// Remove the global backend and fall back to the static tree.
pub fn clear_backend() {
    *BACKEND.lock() = None;
}
/// Copy the backend pointer out of the lock.
pub(super) fn backend() -> Option<&'static dyn ProcBackend> {
    *BACKEND.lock()
}
