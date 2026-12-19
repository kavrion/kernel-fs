//! Dynamic read-only procfs.
//!
//! The filesystem is a synthetic tree generated on demand. Every `lookup`,
//! `readdir` and `read` asks the registered [`ProcBackend`] for a fresh
//! snapshot, so `/proc` tracks live kernel state without caching process or
//! memory data inside the VFS.
//!
//! [`set_backend`] installs the kernel implementation once during boot. If no
//! backend is registered the same nodes serve the static fallback contents the
//! driver used before Block 5, which keeps early boot and host tests working.
//! The tree is read-only except for the validated control files:
//! `oom_score_adj`, `loginuid` (write and zero truncate) and the synthetic
//! login metadata (`uid_map`, `limits`). Other mutations return `EROFS`.
//!
//! The backend is copied out of its lock before any method runs, so callbacks
//! may take process, VMA, frame or VFS locks without inverting the procfs
//! lock. Procfs itself never holds a lock while returning data.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::vfs::{DirEntry, FileSystem, FileType, Inode, InodeRef, S_IFDIR, S_IFLNK, S_IFREG};

/// Root directory mode: read-only and executable.
const ROOT_MODE: u32 = S_IFDIR | 0o555;
/// Regular proc file mode.
const FILE_MODE: u32 = S_IFREG | 0o444;
/// Proc symlink mode; the payload is served by `read`.
const LINK_MODE: u32 = S_IFLNK | 0o777;

/// Fixed `version` fallback contents.
const VERSION: &[u8] = kernel_abi::identity::VERSION_LINE.as_bytes();
/// Fixed `cmdline` fallback contents.
const CMDLINE: &[u8] = b"init\n";
/// Fixed `filesystems` contents.
const FILESYSTEMS: &[u8] = b"nodev\tproc\n\
nodev\tsysfs\n\
nodev\ttmpfs\n\
nodev\tdevtmpfs\n\
nodev\tdevpts\n\
nodev\toverlay\n\
nodev\tcpio\n\
ext4\n";
/// Fixed `mountinfo` fallback contents.
const MOUNTINFO: &[u8] = b"1 1 0:1 / / rw - tmpfs tmpfs rw\n";
/// Fixed `cgroup` fallback contents (unified hierarchy).
const CGROUP: &[u8] = b"0::/\n";
/// Fixed `devices` fallback contents.
const DEVICES: &[u8] =
    b"Character devices:\n  1 mem\n  4 tty\n  4 ttyS\n  5 /dev/tty\n  5 /dev/console\n\nBlock devices:\n";
/// Fixed `partitions` fallback header.
const PARTITIONS: &[u8] = b"major minor  #blocks  name\n";
/// Fixed `loadavg` fallback contents.
const LOADAVG: &[u8] = b"0.00 0.00 0.00 1/1 1\n";
/// Fixed `/proc/kmsg` fallback contents.
const KMSG: &[u8] = b"";
/// Fixed `uptime` fallback contents (idle seconds, total seconds).
const UPTIME: &[u8] = b"0.00 0.00\n";
/// Fixed `meminfo` fallback contents.
const MEMINFO: &[u8] = b"MemTotal:        1024000 kB\n\
MemFree:          921600 kB\n\
MemAvailable:     972800 kB\n\
Buffers:            8192 kB\n\
Cached:            32768 kB\n";
/// Fixed `mounts` fallback contents.
const MOUNTS: &[u8] = b"proc /proc proc ro 0 0\n";
/// Fixed fallback `status` for the synthetic process directory.
const STATUS: &[u8] = b"Name:\tbusybox\nPid:\t1\nUid:\t0\nGid:\t0\n";
/// Exact `/proc/self/uid_map` text of the initial user namespace.
const UID_MAP: &[u8] = b"         0          0 4294967295\n";
/// Unset audit loginuid value (`(uid_t)-1`).
const LOGINUID_UNSET: u32 = u32::MAX;

/// Per-process audit loginuid written through `/proc/<pid>/loginuid`.
///
/// Only the most recent writer is retained: `pam_loginuid` writes the login
/// process UID and the shell keeps the same PID across `execve`, so the
/// common single-console session reads back the value it wrote. Unrelated
/// PIDs keep reporting the Linux unset value.
static LOGINUID: SpinLock<Option<(u64, u32)>> = SpinLock::new(None);

/// Root inode number.
const ROOT_INO: u64 = 1;
/// First inode number reserved for static files.
const STATIC_INO_BASE: u64 = 16;
/// Base of the per-PID inode range.
const PID_INO_BASE: u64 = 0x1000_0000;
/// Inode stride per PID; leaves room for the fixed and dynamic children.
///
/// `FD_MAX` is 512 in the kernel, so `fd` links and `fdinfo` files reserve
/// separate 1024-slot ranges below this stride.
const PID_INO_STRIDE: u64 = 4096;
/// Offset of the `/proc/<pid>/fd` directory inside the PID range.
const FD_DIR_OFFSET: u64 = 8;
/// Offset of the `/proc/<pid>/fdinfo` directory inside the PID range.
const FDINFO_DIR_OFFSET: u64 = 9;
/// Offset of the `/proc/<pid>/ns` directory inside the PID range.
const NS_DIR_OFFSET: u64 = 10;
/// Offset of `/proc/<pid>/ns/mnt`.
const NS_MNT_OFFSET: u64 = 64;
/// Offset of `/proc/<pid>/ns/uts`.
const NS_UTS_OFFSET: u64 = 65;
/// Offset of `/proc/<pid>/loginuid` inside the PID range.
const LOGINUID_FILE_OFFSET: u64 = 60;
/// Offset of `/proc/<pid>/uid_map` inside the PID range.
const UID_MAP_FILE_OFFSET: u64 = 61;
/// Offset of `/proc/<pid>/limits` inside the PID range.
const LIMITS_FILE_OFFSET: u64 = 62;
/// Offset of `/proc/<pid>/exe` inside the PID range.
const EXE_LINK_OFFSET: u64 = 48;
/// Offset of `/proc/<pid>/root` inside the PID range.
const ROOT_LINK_OFFSET: u64 = 49;
/// Offset of `/proc/<pid>/cwd` inside the PID range.
const CWD_LINK_OFFSET: u64 = 50;
/// Base offset of `/proc/<pid>/fd/<fd>` links inside the PID range.
const FD_LINK_OFFSET: u64 = 1024;
/// Base offset of `/proc/<pid>/fdinfo/<fd>` files inside the PID range.
const FDINFO_FILE_OFFSET: u64 = 2048;
/// PID used by the static fallback tree.
const FALLBACK_PID: u64 = 1;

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
fn backend() -> Option<&'static dyn ProcBackend> {
    *BACKEND.lock()
}
/// Static files present at the `/proc` root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StaticFile {
    Uptime,
    Loadavg,
    Meminfo,
    Version,
    Cmdline,
    Filesystems,
    Mounts,
    Devices,
    Partitions,
    Kmsg,
}

impl StaticFile {
    const ALL: [Self; 10] = [
        Self::Uptime,
        Self::Loadavg,
        Self::Meminfo,
        Self::Version,
        Self::Cmdline,
        Self::Filesystems,
        Self::Mounts,
        Self::Devices,
        Self::Partitions,
        Self::Kmsg,
    ];

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "uptime" => Some(Self::Uptime),
            "loadavg" => Some(Self::Loadavg),
            "meminfo" => Some(Self::Meminfo),
            "version" => Some(Self::Version),
            "cmdline" => Some(Self::Cmdline),
            "filesystems" => Some(Self::Filesystems),
            "mounts" => Some(Self::Mounts),
            "devices" => Some(Self::Devices),
            "partitions" => Some(Self::Partitions),
            "kmsg" => Some(Self::Kmsg),
            _ => None,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Uptime => "uptime",
            Self::Loadavg => "loadavg",
            Self::Meminfo => "meminfo",
            Self::Version => "version",
            Self::Cmdline => "cmdline",
            Self::Filesystems => "filesystems",
            Self::Mounts => "mounts",
            Self::Devices => "devices",
            Self::Partitions => "partitions",
            Self::Kmsg => "kmsg",
        }
    }
    fn index(self) -> u64 {
        Self::ALL
            .iter()
            .position(|file| *file == self)
            .map_or(0, |index| index as u64)
    }
    fn ino(self) -> u64 {
        STATIC_INO_BASE + self.index()
    }
    fn fallback(self) -> &'static [u8] {
        match self {
            Self::Uptime => UPTIME,
            Self::Loadavg => LOADAVG,
            Self::Meminfo => MEMINFO,
            Self::Version => VERSION,
            Self::Cmdline => CMDLINE,
            Self::Filesystems => FILESYSTEMS,
            Self::Mounts => MOUNTS,
            Self::Devices => DEVICES,
            Self::Partitions => PARTITIONS,
            Self::Kmsg => KMSG,
        }
    }
    fn content(self) -> Vec<u8> {
        let Some(backend) = backend() else {
            return self.fallback().to_vec();
        };
        match self {
            Self::Uptime => uptime_text(backend.uptime_ticks(), backend.ticks_per_second()),
            Self::Loadavg => backend.loadavg(),
            Self::Meminfo => backend.meminfo(),
            Self::Version => backend.version(),
            Self::Cmdline => backend.cmdline(),
            Self::Filesystems => backend.filesystems(),
            Self::Mounts => backend.mounts(),
            Self::Devices => backend.devices(),
            Self::Partitions => backend.partitions(),
            Self::Kmsg => backend.kmsg(),
        }
    }
}
/// Per-process files served under `/proc/<pid>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessFile {
    Stat,
    Status,
    Cmdline,
    Maps,
    Mountinfo,
    Cgroup,
    OomScore,
    OomScoreAdj,
    LoginUid,
    UidMap,
    Limits,
}

impl ProcessFile {
    fn name(self) -> &'static str {
        match self {
            Self::Stat => "stat",
            Self::Status => "status",
            Self::Cmdline => "cmdline",
            Self::Maps => "maps",
            Self::Mountinfo => "mountinfo",
            Self::Cgroup => "cgroup",
            Self::OomScore => "oom_score",
            Self::OomScoreAdj => "oom_score_adj",
            Self::LoginUid => "loginuid",
            Self::UidMap => "uid_map",
            Self::Limits => "limits",
        }
    }
    fn offset(self) -> u64 {
        match self {
            Self::Stat => 1,
            Self::Status => 2,
            Self::Cmdline => 3,
            Self::Maps => 4,
            Self::Mountinfo => 5,
            Self::Cgroup => 6,
            Self::OomScore => 7,
            Self::OomScoreAdj => 8,
            Self::LoginUid => LOGINUID_FILE_OFFSET,
            Self::UidMap => UID_MAP_FILE_OFFSET,
            Self::Limits => LIMITS_FILE_OFFSET,
        }
    }
}
/// PID reference that is resolved against the backend on every operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcPid {
    SelfRef,
    Fixed(u64),
}

impl ProcPid {
    fn resolve(self) -> Option<u64> {
        match self {
            Self::Fixed(pid) => Some(pid),
            Self::SelfRef => backend().map(|backend| backend.self_pid()),
        }
    }
    fn fallback(self) -> u64 {
        self.resolve().unwrap_or(FALLBACK_PID)
    }
}
/// One node of the synthetic tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Node {
    Root,
    Sys(sysctl::SysNode),
    StaticFile(StaticFile),
    Process(ProcPid),
    ProcessFile { pid: ProcPid, file: ProcessFile },
    FdDir(ProcPid),
    FdLink { pid: ProcPid, fd: u64 },
    FdInfoDir(ProcPid),
    FdInfoFile { pid: ProcPid, fd: u64 },
    ExeLink(ProcPid),
    RootLink(ProcPid),
    CwdLink(ProcPid),
    NsDir(ProcPid),
    NsMnt(ProcPid),
    NsUts(ProcPid),
}

impl Node {
    fn ino(self) -> u64 {
        match self {
            Self::Root => ROOT_INO,
            Self::Sys(node) => node.ino(),
            Self::StaticFile(file) => file.ino(),
            Self::Process(pid) => pid_ino(pid.fallback()),
            Self::ProcessFile { pid, file } => pid_ino(pid.fallback()).wrapping_add(file.offset()),
            Self::FdDir(pid) => pid_ino(pid.fallback()).wrapping_add(FD_DIR_OFFSET),
            Self::FdLink { pid, fd } => pid_ino(pid.fallback()).wrapping_add(FD_LINK_OFFSET + fd),
            Self::FdInfoDir(pid) => pid_ino(pid.fallback()).wrapping_add(FDINFO_DIR_OFFSET),
            Self::FdInfoFile { pid, fd } => {
                pid_ino(pid.fallback()).wrapping_add(FDINFO_FILE_OFFSET + fd)
            }
            Self::ExeLink(pid) => pid_ino(pid.fallback()).wrapping_add(EXE_LINK_OFFSET),
            Self::RootLink(pid) => pid_ino(pid.fallback()).wrapping_add(ROOT_LINK_OFFSET),
            Self::CwdLink(pid) => pid_ino(pid.fallback()).wrapping_add(CWD_LINK_OFFSET),
            Self::NsDir(pid) => pid_ino(pid.fallback()).wrapping_add(NS_DIR_OFFSET),
            Self::NsMnt(pid) => pid_ino(pid.fallback()).wrapping_add(NS_MNT_OFFSET),
            Self::NsUts(pid) => pid_ino(pid.fallback()).wrapping_add(NS_UTS_OFFSET),
        }
    }
    fn mode(self) -> Mode {
        match self {
            Self::Root
            | Self::Process(_)
            | Self::FdDir(_)
            | Self::FdInfoDir(_)
            | Self::NsDir(_) => Mode::new(ROOT_MODE),
            Self::Sys(node) => node.mode(),
            Self::StaticFile(StaticFile::Kmsg) => Mode::new(S_IFREG | 0o400),
            Self::StaticFile(_) | Self::FdInfoFile { .. } => Mode::new(FILE_MODE),
            Self::ProcessFile {
                file: ProcessFile::OomScoreAdj | ProcessFile::LoginUid,
                ..
            } => Mode::new(S_IFREG | 0o644),
            Self::ProcessFile { .. } => Mode::new(FILE_MODE),
            Self::FdLink { .. }
            | Self::ExeLink(_)
            | Self::RootLink(_)
            | Self::CwdLink(_)
            | Self::NsMnt(_)
            | Self::NsUts(_) => Mode::new(LINK_MODE),
        }
    }
    fn size(self) -> u64 {
        match self {
            Self::Root
            | Self::Process(_)
            | Self::FdDir(_)
            | Self::FdInfoDir(_)
            | Self::NsDir(_) => 0,
            Self::Sys(node) => node
                .content()
                .map_or(0, |data| u64::try_from(data.len()).unwrap_or(u64::MAX)),
            Self::StaticFile(file) => file.content().len() as u64,
            Self::ProcessFile { pid, file } => process_content(pid, file)
                .map_or(0, |data| u64::try_from(data.len()).unwrap_or(u64::MAX)),
            Self::FdLink { pid, fd } => {
                let name = format!("fd/{fd}");
                link_content(pid, &name).map_or(0, |data| u64::try_from(data.len()).unwrap_or(0))
            }
            Self::FdInfoFile { pid, fd } => fdinfo_content(pid, fd)
                .map_or(0, |data| u64::try_from(data.len()).unwrap_or(u64::MAX)),
            Self::ExeLink(pid) => {
                link_content(pid, "exe").map_or(0, |data| u64::try_from(data.len()).unwrap_or(0))
            }
            Self::RootLink(pid) => {
                link_content(pid, "root").map_or(0, |data| u64::try_from(data.len()).unwrap_or(0))
            }
            Self::CwdLink(pid) => {
                link_content(pid, "cwd").map_or(0, |data| u64::try_from(data.len()).unwrap_or(0))
            }
            Self::NsMnt(_) | Self::NsUts(_) => 0,
        }
    }
    fn lookup(self, name: &str) -> KernelResult<InodeRef> {
        match self {
            Self::Root => root_lookup(name),
            Self::Process(pid) => process_lookup(pid, name),
            Self::FdDir(pid) => fd_lookup(pid, name),
            Self::FdInfoDir(pid) => fdinfo_lookup(pid, name),
            Self::NsDir(pid) => ns_lookup(pid, name),
            Self::Sys(node) => node
                .lookup(name)
                .map(|child| wrap(Node::Sys(child)))
                .ok_or(KernelError::NotFound),
            Self::StaticFile(_)
            | Self::ProcessFile { .. }
            | Self::FdLink { .. }
            | Self::FdInfoFile { .. }
            | Self::ExeLink(_)
            | Self::RootLink(_)
            | Self::CwdLink(_)
            | Self::NsMnt(_)
            | Self::NsUts(_) => Err(KernelError::Abi(Errno::ENOTDIR)),
        }
    }
    fn readdir(self) -> KernelResult<Vec<DirEntry>> {
        match self {
            Self::Root => Ok(root_entries()),
            Self::Process(pid) => process_entries(pid),
            Self::FdDir(pid) => fd_entries(pid),
            Self::FdInfoDir(pid) => fdinfo_entries(pid),
            Self::NsDir(pid) => ns_entries(pid),
            Self::Sys(node) => node.entries(),
            Self::StaticFile(_)
            | Self::ProcessFile { .. }
            | Self::FdLink { .. }
            | Self::FdInfoFile { .. }
            | Self::ExeLink(_)
            | Self::RootLink(_)
            | Self::CwdLink(_)
            | Self::NsMnt(_)
            | Self::NsUts(_) => Err(KernelError::Abi(Errno::ENOTDIR)),
        }
    }
    fn read(self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        let data = match self {
            Self::Sys(node) => return node.read(offset, buf),
            Self::StaticFile(file) => file.content(),
            Self::ProcessFile { pid, file } => {
                process_content(pid, file).ok_or(KernelError::NotFound)?
            }
            Self::FdLink { pid, fd } => {
                let name = format!("fd/{fd}");
                link_content(pid, &name).ok_or(KernelError::NotFound)?
            }
            Self::FdInfoFile { pid, fd } => fdinfo_content(pid, fd).ok_or(KernelError::NotFound)?,
            Self::ExeLink(pid) => link_content(pid, "exe").ok_or(KernelError::NotFound)?,
            Self::RootLink(pid) => link_content(pid, "root").ok_or(KernelError::NotFound)?,
            Self::CwdLink(pid) => link_content(pid, "cwd").ok_or(KernelError::NotFound)?,
            Self::NsMnt(_) | Self::NsUts(_) => {
                return Err(KernelError::Abi(Errno::EINVAL));
            }
            Self::Root
            | Self::Process(_)
            | Self::FdDir(_)
            | Self::FdInfoDir(_)
            | Self::NsDir(_) => {
                return Err(KernelError::Abi(Errno::EISDIR));
            }
        };
        Ok(copy_out(&data, offset, buf))
    }

    fn write(self, _offset: u64, data: &[u8]) -> KernelResult<usize> {
        match self {
            Self::Sys(node) => node.write(data),
            Self::ProcessFile {
                file: ProcessFile::OomScoreAdj,
                ..
            } => {
                let text = core::str::from_utf8(data)
                    .map_err(|_| KernelError::InvalidArgument)?
                    .trim();
                let value = text
                    .parse::<i32>()
                    .map_err(|_| KernelError::InvalidArgument)?;
                if !(-1000..=1000).contains(&value) {
                    return Err(KernelError::InvalidArgument);
                }
                Ok(data.len())
            }
            Self::ProcessFile {
                pid,
                file: ProcessFile::LoginUid,
            } => {
                write_loginuid(pid.fallback(), data)?;
                Ok(data.len())
            }
            _ => Err(KernelError::Abi(Errno::EROFS)),
        }
    }
}
/// procfs driver.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcFs;

impl ProcFs {
    pub const fn new() -> Self {
        Self
    }
}

impl FileSystem for ProcFs {
    fn name(&self) -> &'static str {
        "proc"
    }
    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Ok(Arc::new(ProcNode { node: Node::Root }))
    }
}
/// Read-only inode wrapper over one synthetic node.
struct ProcNode {
    node: Node,
}

impl Inode for ProcNode {
    fn ino(&self) -> Ino {
        Ino::new(self.node.ino())
    }
    fn mode(&self) -> Mode {
        self.node.mode()
    }
    fn uid(&self) -> u32 {
        process_owner(self.node).map_or(0, |(uid, _)| uid)
    }
    fn gid(&self) -> u32 {
        process_owner(self.node).map_or(0, |(_, gid)| gid)
    }
    fn size(&self) -> u64 {
        self.node.size()
    }
    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        self.node.lookup(name)
    }
    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        self.node.readdir()
    }
    fn create(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }
    fn mkdir(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }
    fn unlink(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }
    fn rmdir(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }
    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        self.node.read(offset, buf)
    }
    fn write(&self, offset: u64, data: &[u8]) -> KernelResult<usize> {
        self.node.write(offset, data)
    }
    fn truncate(&self, size: u64) -> KernelResult<()> {
        match self.node {
            Node::ProcessFile {
                pid,
                file: ProcessFile::LoginUid,
            } if size == 0 => {
                clear_loginuid(pid.fallback());
                Ok(())
            }
            // Shell redirection (`echo value > /proc/sys/...`) and `sysctl -w`
            // open with `O_TRUNC`; proc control files accept a zero truncate
            // before the write. Read-only files still reject it.
            Node::Sys(node) if size == 0 && node.writable() => Ok(()),
            Node::ProcessFile {
                file: ProcessFile::OomScoreAdj,
                ..
            } if size == 0 => Ok(()),
            _ => Err(KernelError::Abi(Errno::EROFS)),
        }
    }
}
fn root_lookup(name: &str) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    if name == "self" {
        return Ok(wrap(Node::Process(ProcPid::SelfRef)));
    }
    if name == "sys" {
        return Ok(wrap(Node::Sys(sysctl::SysNode::Root)));
    }
    if let Some(file) = StaticFile::from_name(name) {
        return Ok(wrap(Node::StaticFile(file)));
    }
    let Ok(pid) = name.parse::<u64>() else {
        return Err(KernelError::NotFound);
    };
    if process_exists(pid) {
        Ok(wrap(Node::Process(ProcPid::Fixed(pid))))
    } else {
        Err(KernelError::NotFound)
    }
}
fn root_entries() -> Vec<DirEntry> {
    let mut entries = Vec::new();
    push_dots(&mut entries, ROOT_INO, ROOT_INO);
    for file in StaticFile::ALL {
        entries.push(DirEntry::new(
            String::from(file.name()),
            Ino::new(file.ino()),
            FileType::File,
        ));
    }
    let self_ino = match backend() {
        Some(backend) => pid_ino(backend.self_pid()),
        None => pid_ino(FALLBACK_PID),
    };
    entries.push(DirEntry::new(
        String::from("self"),
        Ino::new(self_ino),
        FileType::Dir,
    ));
    entries.push(DirEntry::new(
        String::from("sys"),
        Ino::new(sysctl::SysNode::Root.ino()),
        FileType::Dir,
    ));
    match backend() {
        Some(backend) => {
            let mut shown = Vec::new();
            for pid in backend.process_ids() {
                if shown.contains(&pid) {
                    continue;
                }
                shown.push(pid);
                entries.push(DirEntry::new(
                    format!("{pid}"),
                    Ino::new(pid_ino(pid)),
                    FileType::Dir,
                ));
            }
        }
        None => entries.push(DirEntry::new(
            format!("{FALLBACK_PID}"),
            Ino::new(pid_ino(FALLBACK_PID)),
            FileType::Dir,
        )),
    }
    entries
}
fn process_lookup(pid: ProcPid, name: &str) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    match backend() {
        Some(_) => {
            let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
            if !process_exists(resolved) {
                return Err(KernelError::NotFound);
            }
            let node = match name {
                "stat" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Stat,
                },
                "status" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Status,
                },
                "cmdline" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Cmdline,
                },
                "maps" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Maps,
                },
                "mountinfo" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Mountinfo,
                },
                "cgroup" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Cgroup,
                },
                "oom_score" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::OomScore,
                },
                "oom_score_adj" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::OomScoreAdj,
                },
                "loginuid" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::LoginUid,
                },
                "uid_map" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::UidMap,
                },
                "limits" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Limits,
                },
                "exe" => Node::ExeLink(pid),
                "root" => Node::RootLink(pid),
                "cwd" => Node::CwdLink(pid),
                "fd" => Node::FdDir(pid),
                "fdinfo" => Node::FdInfoDir(pid),
                "ns" => Node::NsDir(pid),
                _ => return Err(KernelError::NotFound),
            };
            Ok(wrap(node))
        }
        None => {
            if pid.fallback() != FALLBACK_PID {
                return Err(KernelError::NotFound);
            }
            let file = match name {
                "status" => ProcessFile::Status,
                "cmdline" => ProcessFile::Cmdline,
                "mountinfo" => ProcessFile::Mountinfo,
                "cgroup" => ProcessFile::Cgroup,
                "oom_score" => ProcessFile::OomScore,
                "oom_score_adj" => ProcessFile::OomScoreAdj,
                "loginuid" => ProcessFile::LoginUid,
                "uid_map" => ProcessFile::UidMap,
                "limits" => ProcessFile::Limits,
                _ => return Err(KernelError::NotFound),
            };
            Ok(wrap(Node::ProcessFile { pid, file }))
        }
    }
}
fn process_entries(pid: ProcPid) -> KernelResult<Vec<DirEntry>> {
    let has_backend = backend().is_some();
    let resolved = pid.resolve().unwrap_or(FALLBACK_PID);
    if has_backend && !process_exists(resolved) {
        return Err(KernelError::NotFound);
    }
    if !has_backend && resolved != FALLBACK_PID {
        return Err(KernelError::NotFound);
    }

    let dir_ino = pid_ino(resolved);
    let mut entries = Vec::new();
    push_dots(&mut entries, dir_ino, ROOT_INO);
    let files: &[ProcessFile] = if has_backend {
        &[
            ProcessFile::Stat,
            ProcessFile::Status,
            ProcessFile::Cmdline,
            ProcessFile::Maps,
            ProcessFile::Mountinfo,
            ProcessFile::Cgroup,
            ProcessFile::OomScore,
            ProcessFile::OomScoreAdj,
            ProcessFile::LoginUid,
            ProcessFile::UidMap,
            ProcessFile::Limits,
        ]
    } else {
        &[
            ProcessFile::Status,
            ProcessFile::Cmdline,
            ProcessFile::Mountinfo,
            ProcessFile::Cgroup,
            ProcessFile::OomScore,
            ProcessFile::OomScoreAdj,
            ProcessFile::LoginUid,
            ProcessFile::UidMap,
            ProcessFile::Limits,
        ]
    };
    for file in files {
        entries.push(DirEntry::new(
            String::from(file.name()),
            Ino::new(dir_ino.wrapping_add(file.offset())),
            FileType::File,
        ));
    }
    if has_backend {
        entries.push(DirEntry::new(
            String::from("exe"),
            Ino::new(dir_ino.wrapping_add(EXE_LINK_OFFSET)),
            FileType::Symlink,
        ));
        entries.push(DirEntry::new(
            String::from("root"),
            Ino::new(dir_ino.wrapping_add(ROOT_LINK_OFFSET)),
            FileType::Symlink,
        ));
        entries.push(DirEntry::new(
            String::from("cwd"),
            Ino::new(dir_ino.wrapping_add(CWD_LINK_OFFSET)),
            FileType::Symlink,
        ));
        entries.push(DirEntry::new(
            String::from("fd"),
            Ino::new(dir_ino.wrapping_add(FD_DIR_OFFSET)),
            FileType::Dir,
        ));
        entries.push(DirEntry::new(
            String::from("fdinfo"),
            Ino::new(dir_ino.wrapping_add(FDINFO_DIR_OFFSET)),
            FileType::Dir,
        ));
        entries.push(DirEntry::new(
            String::from("ns"),
            Ino::new(dir_ino.wrapping_add(NS_DIR_OFFSET)),
            FileType::Dir,
        ));
    }
    Ok(entries)
}
fn ns_lookup(pid: ProcPid, name: &str) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    let backend = backend().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let node = match name {
        "mnt" => Node::NsMnt(pid),
        "uts" => Node::NsUts(pid),
        _ => return Err(KernelError::NotFound),
    };
    Ok(wrap(node))
}

fn ns_entries(pid: ProcPid) -> KernelResult<Vec<DirEntry>> {
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    let backend = backend().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let dir_ino = pid_ino(resolved);
    let mut entries = Vec::new();
    push_dots(&mut entries, dir_ino.wrapping_add(NS_DIR_OFFSET), dir_ino);
    entries.push(DirEntry::new(
        String::from("mnt"),
        Ino::new(dir_ino.wrapping_add(NS_MNT_OFFSET)),
        FileType::Symlink,
    ));
    entries.push(DirEntry::new(
        String::from("uts"),
        Ino::new(dir_ino.wrapping_add(NS_UTS_OFFSET)),
        FileType::Symlink,
    ));
    Ok(entries)
}

fn fd_lookup(pid: ProcPid, name: &str) -> KernelResult<InodeRef> {
    let backend = backend().ok_or(KernelError::NotFound)?;
    fd_lookup_with(backend, pid, name)
}
fn fd_lookup_with(backend: &dyn ProcBackend, pid: ProcPid, name: &str) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let fd = name.parse::<u64>().map_err(|_| KernelError::NotFound)?;
    if !backend.process_fds(resolved).contains(&fd) {
        return Err(KernelError::NotFound);
    }
    Ok(wrap(Node::FdLink { pid, fd }))
}
fn fd_entries(pid: ProcPid) -> KernelResult<Vec<DirEntry>> {
    let backend = backend().ok_or(KernelError::NotFound)?;
    fd_entries_with(backend, pid)
}
fn fd_entries_with(backend: &dyn ProcBackend, pid: ProcPid) -> KernelResult<Vec<DirEntry>> {
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let dir_ino = pid_ino(resolved);
    let mut entries = Vec::new();
    push_dots(&mut entries, dir_ino.wrapping_add(FD_DIR_OFFSET), dir_ino);
    let mut fds = Vec::new();
    for fd in backend.process_fds(resolved) {
        if fds.contains(&fd) {
            continue;
        }
        fds.push(fd);
        entries.push(DirEntry::new(
            format!("{fd}"),
            Ino::new(dir_ino.wrapping_add(FD_LINK_OFFSET + fd)),
            FileType::Symlink,
        ));
    }
    Ok(entries)
}
fn fdinfo_lookup(pid: ProcPid, name: &str) -> KernelResult<InodeRef> {
    let backend = backend().ok_or(KernelError::NotFound)?;
    fdinfo_lookup_with(backend, pid, name)
}
fn fdinfo_lookup_with(
    backend: &dyn ProcBackend,
    pid: ProcPid,
    name: &str,
) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let fd = name.parse::<u64>().map_err(|_| KernelError::NotFound)?;
    if !backend.process_fds(resolved).contains(&fd) {
        return Err(KernelError::NotFound);
    }
    if backend.fdinfo(resolved, fd).is_none() {
        return Err(KernelError::NotFound);
    }
    Ok(wrap(Node::FdInfoFile { pid, fd }))
}
fn fdinfo_entries(pid: ProcPid) -> KernelResult<Vec<DirEntry>> {
    let backend = backend().ok_or(KernelError::NotFound)?;
    fdinfo_entries_with(backend, pid)
}
fn fdinfo_entries_with(backend: &dyn ProcBackend, pid: ProcPid) -> KernelResult<Vec<DirEntry>> {
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let dir_ino = pid_ino(resolved);
    let mut entries = Vec::new();
    push_dots(
        &mut entries,
        dir_ino.wrapping_add(FDINFO_DIR_OFFSET),
        dir_ino,
    );
    let mut fds = Vec::new();
    for fd in backend.process_fds(resolved) {
        if fds.contains(&fd) || backend.fdinfo(resolved, fd).is_none() {
            continue;
        }
        fds.push(fd);
        entries.push(DirEntry::new(
            format!("{fd}"),
            Ino::new(dir_ino.wrapping_add(FDINFO_FILE_OFFSET + fd)),
            FileType::File,
        ));
    }
    Ok(entries)
}
fn fdinfo_content(pid: ProcPid, fd: u64) -> Option<Vec<u8>> {
    let backend = backend()?;
    fdinfo_content_with(backend, pid, fd)
}
fn fdinfo_content_with(backend: &dyn ProcBackend, pid: ProcPid, fd: u64) -> Option<Vec<u8>> {
    let resolved = pid.resolve()?;
    let info = backend.fdinfo(resolved, fd)?;
    Some(fdinfo_text(&info))
}
fn fdinfo_text(info: &ProcFdInfo) -> Vec<u8> {
    let mut text = format!(
        "pos:\t{}\nflags:\t0{:o}\nmnt_id:\t{}\nino:\t{}\n",
        info.pos, info.flags, info.mnt_id, info.ino
    );
    if let Some(pid) = info.pid {
        text.push_str(&format!("Pid:\t{pid}\n"));
    }
    text.into_bytes()
}
fn process_exists(pid: u64) -> bool {
    match backend() {
        Some(backend) => backend.process_ids().contains(&pid),
        None => pid == FALLBACK_PID,
    }
}

/// PID reference carried by a per-process procfs node, if any.
fn node_pid(node: Node) -> Option<ProcPid> {
    match node {
        Node::Process(pid)
        | Node::ProcessFile { pid, .. }
        | Node::FdDir(pid)
        | Node::FdLink { pid, .. }
        | Node::FdInfoDir(pid)
        | Node::FdInfoFile { pid, .. }
        | Node::ExeLink(pid)
        | Node::RootLink(pid)
        | Node::CwdLink(pid)
        | Node::NsDir(pid)
        | Node::NsMnt(pid)
        | Node::NsUts(pid) => Some(pid),
        Node::Root | Node::Sys(_) | Node::StaticFile(_) => None,
    }
}

/// Owner `(euid, egid)` of the process behind `node`, as Linux reports it on
/// `/proc/<pid>` entries (`ps` and pam rely on it for `/proc/self/loginuid`).
fn process_owner(node: Node) -> Option<(u32, u32)> {
    let pid = node_pid(node)?.resolve()?;
    backend()?.process_owner(pid)
}
fn process_content(pid: ProcPid, file: ProcessFile) -> Option<Vec<u8>> {
    // Login/session metadata is synthetic and does not depend on a live
    // `ProcProcess` snapshot, so it works with or without a backend.
    match file {
        ProcessFile::LoginUid => return Some(loginuid_bytes(pid.fallback())),
        ProcessFile::UidMap => return Some(UID_MAP.to_vec()),
        ProcessFile::Limits => return Some(limits_text()),
        _ => {}
    }
    let Some(backend) = backend() else {
        return match file {
            ProcessFile::Status => Some(STATUS.to_vec()),
            ProcessFile::Cmdline => Some(CMDLINE.to_vec()),
            ProcessFile::Mountinfo => Some(MOUNTINFO.to_vec()),
            ProcessFile::Cgroup => Some(CGROUP.to_vec()),
            ProcessFile::OomScore | ProcessFile::OomScoreAdj => Some(b"0\n".to_vec()),
            ProcessFile::LoginUid => Some(loginuid_bytes(pid.fallback())),
            ProcessFile::UidMap => Some(UID_MAP.to_vec()),
            ProcessFile::Limits => Some(limits_text()),
            ProcessFile::Stat | ProcessFile::Maps => None,
        };
    };
    let pid = pid.resolve()?;
    let process = backend.process(pid)?;
    Some(match file {
        ProcessFile::Stat => stat_text(&process),
        ProcessFile::Status => status_text(&process),
        ProcessFile::Cmdline => process.cmdline,
        ProcessFile::Maps => process.maps,
        ProcessFile::Mountinfo => backend.mountinfo(),
        ProcessFile::Cgroup => backend.cgroup_for(pid),
        ProcessFile::OomScore | ProcessFile::OomScoreAdj => b"0\n".to_vec(),
        ProcessFile::LoginUid => loginuid_bytes(pid),
        ProcessFile::UidMap => UID_MAP.to_vec(),
        ProcessFile::Limits => limits_text(),
    })
}
fn link_content(pid: ProcPid, name: &str) -> Option<Vec<u8>> {
    let backend = backend()?;
    let pid = pid.resolve()?;
    backend.readlink(pid, name)
}
fn pid_ino(pid: u64) -> u64 {
    PID_INO_BASE.wrapping_add(pid.wrapping_mul(PID_INO_STRIDE))
}
fn push_dots(entries: &mut Vec<DirEntry>, ino: u64, parent: u64) {
    entries.push(DirEntry::new(
        String::from("."),
        Ino::new(ino),
        FileType::Dir,
    ));
    entries.push(DirEntry::new(
        String::from(".."),
        Ino::new(parent),
        FileType::Dir,
    ));
}
fn wrap(node: Node) -> InodeRef {
    Arc::new(ProcNode { node })
}
fn copy_out(data: &[u8], offset: u64, buf: &mut [u8]) -> usize {
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    if start >= data.len() || buf.is_empty() {
        return 0;
    }
    let count = buf.len().min(data.len() - start);
    buf[..count].copy_from_slice(&data[start..start + count]);
    count
}
fn uptime_text(ticks: u64, ticks_per_second: u64) -> Vec<u8> {
    let hz = ticks_per_second.max(1);
    let seconds = ticks / hz;
    let centiseconds = (ticks % hz).saturating_mul(100) / hz;
    // Idle time is not accounted yet; the second field stays zero.
    format!("{seconds}.{centiseconds:02} 0.00\n").into_bytes()
}
fn stat_text(process: &ProcProcess) -> Vec<u8> {
    let mut fields = Vec::with_capacity(52);
    fields.push(format!("{}", process.pid));
    fields.push(format!("({})", comm(process)));
    fields.push(char::from(state_letter(process.state)).to_string());
    fields.push(process.ppid.to_string());
    fields.push(process.pgid.to_string());
    fields.push(process.sid.to_string());
    for _ in 7..=9 {
        fields.push(String::from("0"));
    }
    for field_number in 10..=17 {
        let value = match field_number {
            14 => process.utime_ticks.to_string(),
            15 => process.stime_ticks.to_string(),
            _ => String::from("0"),
        };
        fields.push(value);
    }
    fields.push(String::from("0"));
    fields.push(String::from("0"));
    fields.push(String::from("1"));
    fields.push(String::from("0"));
    fields.push(process.start_ticks.to_string());
    fields.push(process.vm_size.to_string());
    fields.push(process.rss_pages.unwrap_or(0).to_string());
    for _ in 25..=52 {
        fields.push(String::from("0"));
    }

    let mut text = String::new();
    for (index, field) in fields.iter().enumerate() {
        if index != 0 {
            text.push(' ');
        }
        text.push_str(field);
    }
    text.push('\n');
    text.into_bytes()
}
fn status_text(process: &ProcProcess) -> Vec<u8> {
    let letter = state_letter(process.state);
    let vm_kb = process.vm_size / 1024;
    let mut text = format!(
        "Name:\t{}\n\
State:\t{} ({})\n\
Tgid:\t{}\n\
Pid:\t{}\n\
PPid:\t{}\n\
Pgrp:\t{}\n\
Session:\t{}\n\
Uid:\t{}\t{}\t{}\t{}\n\
Gid:\t{}\t{}\t{}\t{}\n\
VmSize:\t{} kB\n",
        comm(process),
        char::from(letter),
        state_word(letter),
        process.pid,
        process.pid,
        process.ppid,
        process.pgid,
        process.sid,
        process.uid,
        process.euid,
        process.suid,
        process.fsuid,
        process.gid,
        process.egid,
        process.sgid,
        process.fsgid,
        vm_kb,
    );
    if let Some(rss_pages) = process.rss_pages {
        text.push_str(&format!("VmRSS:\t{} kB\n", rss_pages.saturating_mul(4)));
    }
    text.push_str("Threads:\t1\n");
    text.push_str(&format!(
        "CapInh:\t{:016x}\n\
CapPrm:\t{:016x}\n\
CapEff:\t{:016x}\n\
CapBnd:\t{:016x}\n\
CapAmb:\t{:016x}\n",
        process.cap_inheritable,
        process.cap_permitted,
        process.cap_effective,
        process.cap_bounding,
        process.cap_ambient,
    ));
    text.into_bytes()
}
fn state_letter(state: u8) -> u8 {
    match state {
        b'R' | b'S' | b'D' | b'Z' | b'X' | b'T' => state,
        _ => b'?',
    }
}
/// Current audit loginuid of `pid`, or the Linux unset value.
fn loginuid_value(pid: u64) -> u32 {
    match *LOGINUID.lock() {
        Some((stored_pid, uid)) if stored_pid == pid => uid,
        _ => LOGINUID_UNSET,
    }
}

/// Format `/proc/<pid>/loginuid` without a trailing newline, as Linux does.
fn loginuid_bytes(pid: u64) -> Vec<u8> {
    format!("{}", loginuid_value(pid)).into_bytes()
}

/// Validate and store a `/proc/<pid>/loginuid` write.
///
/// `pam_loginuid` writes the account UID in decimal (`%lu`) after truncating
/// the file; `-1` or `4294967295` reset the value to unset. Whitespace is
/// accepted so shell `echo <uid> > loginuid` behaves the same.
fn write_loginuid(pid: u64, data: &[u8]) -> KernelResult<()> {
    let text = core::str::from_utf8(data)
        .map_err(|_| KernelError::InvalidArgument)?
        .trim();
    let value = if text == "-1" || text == "4294967295" {
        LOGINUID_UNSET
    } else {
        text.parse::<u32>()
            .map_err(|_| KernelError::InvalidArgument)?
    };
    let mut state = LOGINUID.lock();
    if value == LOGINUID_UNSET {
        if let Some((stored_pid, _)) = *state
            && stored_pid == pid
        {
            *state = None;
        }
    } else {
        *state = Some((pid, value));
    }
    Ok(())
}

/// Forget `pid`'s loginuid when `ftruncate(..., 0)` resets the proc file.
fn clear_loginuid(pid: u64) {
    let mut state = LOGINUID.lock();
    if let Some((stored_pid, _)) = *state
        && stored_pid == pid
    {
        *state = None;
    }
}

/// Rows of `/proc/<pid>/limits`, matching the kernel's `rlimit_for` table.
const LIMIT_ROWS: [(&str, &str, &str, &str); 16] = [
    ("Max cpu time", "0", "0", "seconds"),
    ("Max file size", "0", "0", "bytes"),
    ("Max data size", "unlimited", "unlimited", "bytes"),
    ("Max stack size", "8388608", "8388608", "bytes"),
    ("Max core file size", "0", "0", "bytes"),
    ("Max resident set", "0", "0", "bytes"),
    ("Max processes", "unlimited", "unlimited", "processes"),
    ("Max open files", "512", "512", "files"),
    ("Max locked memory", "0", "0", "bytes"),
    ("Max address space", "unlimited", "unlimited", "bytes"),
    ("Max file locks", "0", "0", "locks"),
    ("Max pending signals", "0", "0", "signals"),
    ("Max msgqueue size", "0", "0", "bytes"),
    ("Max nice priority", "0", "0", ""),
    ("Max realtime priority", "0", "0", ""),
    ("Max realtime timeout", "0", "0", "us"),
];

/// Text for `/proc/<pid>/limits`.
fn limits_text() -> Vec<u8> {
    let mut text = String::from(
        "Limit                     Soft Limit           Hard Limit           Units     \n",
    );
    for (name, soft, hard, units) in LIMIT_ROWS {
        text.push_str(&format!("{name:<26}{soft:<21}{hard:<21}{units:<10}\n"));
    }
    text.into_bytes()
}

fn state_word(letter: u8) -> &'static str {
    match letter {
        b'R' => "running",
        b'S' => "sleeping",
        b'D' => "disk sleep",
        b'Z' => "zombie",
        b'X' => "dead",
        b'T' => "stopped",
        _ => "unknown",
    }
}
/// Extract a printable command name from `argv[0]`, then from `exe`.
fn comm(process: &ProcProcess) -> String {
    let arg = process
        .cmdline
        .split(|byte| *byte == 0)
        .find(|arg| !arg.is_empty());
    let source = match arg {
        Some(arg) => arg,
        None => process
            .exe
            .rsplit(|byte| *byte == b'/')
            .next()
            .unwrap_or(process.exe.as_slice()),
    };
    let mut name = String::new();
    for byte in source.iter().take(64) {
        if byte.is_ascii_graphic() && *byte != b'(' && *byte != b')' {
            name.push(char::from(*byte));
        }
    }
    if name.is_empty() {
        name.push_str("kernel");
    }
    name
}

mod sysctl;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod fdinfo_tests {
    use super::*;
    use kernel_abi::flags::OpenFlags;

    struct Mock;

    static MOCK: Mock = Mock;

    impl ProcBackend for Mock {
        fn uptime_ticks(&self) -> u64 {
            0
        }

        fn meminfo(&self) -> Vec<u8> {
            Vec::new()
        }

        fn mounts(&self) -> Vec<u8> {
            Vec::new()
        }

        fn process_ids(&self) -> Vec<u64> {
            alloc::vec![7]
        }

        fn process(&self, _pid: u64) -> Option<ProcProcess> {
            None
        }

        fn process_fds(&self, pid: u64) -> Vec<u64> {
            if pid == 7 {
                alloc::vec![0, 3, 9]
            } else {
                Vec::new()
            }
        }

        fn fdinfo(&self, pid: u64, fd: u64) -> Option<ProcFdInfo> {
            match (pid, fd) {
                (7, 0) => Some(ProcFdInfo {
                    pos: 0,
                    flags: OpenFlags::RDONLY.bits(),
                    mnt_id: 11,
                    ino: 1,
                    pid: None,
                }),
                (7, 3) => Some(ProcFdInfo {
                    pos: 42,
                    flags: OpenFlags::RDWR.bits() | OpenFlags::CLOEXEC.bits(),
                    mnt_id: 17,
                    ino: 99,
                    pid: None,
                }),
                _ => None,
            }
        }

        fn self_pid(&self) -> u64 {
            7
        }

        fn readlink(&self, _pid: u64, _name: &str) -> Option<Vec<u8>> {
            None
        }
    }

    #[test]
    fn fdinfo_text_matches_the_linux_field_layout() {
        let info = ProcFdInfo {
            pos: 42,
            flags: 0o2000002,
            mnt_id: 17,
            ino: 99,
            pid: None,
        };
        assert_eq!(
            fdinfo_text(&info),
            b"pos:\t42\nflags:\t02000002\nmnt_id:\t17\nino:\t99\n"
        );

        let pidfd = ProcFdInfo {
            pos: 0,
            flags: OpenFlags::RDWR.bits(),
            mnt_id: 17,
            ino: 7,
            pid: Some(7),
        };
        assert_eq!(
            fdinfo_text(&pidfd),
            b"pos:\t0\nflags:\t02\nmnt_id:\t17\nino:\t7\nPid:\t7\n"
        );
    }

    #[test]
    fn fdinfo_entries_list_only_open_descriptors_with_metadata() {
        let entries = fdinfo_entries_with(&MOCK, ProcPid::Fixed(7)).expect("entries");
        assert_eq!(entries[0].name, ".");
        assert_eq!(entries[0].ino, Ino::new(pid_ino(7) + FDINFO_DIR_OFFSET));
        assert_eq!(entries[1].name, "..");
        assert_eq!(entries[1].ino, Ino::new(pid_ino(7)));

        let names: Vec<&str> = entries[2..]
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["0", "3"]);
        let fd3 = entries
            .iter()
            .find(|entry| entry.name == "3")
            .expect("fd 3");
        assert_eq!(fd3.file_type, FileType::File);
        assert_eq!(fd3.ino, Ino::new(pid_ino(7) + FDINFO_FILE_OFFSET + 3));
    }

    #[test]
    fn fdinfo_lookup_reports_missing_descriptors_as_not_found() {
        let node = fdinfo_lookup_with(&MOCK, ProcPid::Fixed(7), "3").expect("fd 3");
        assert_eq!(node.file_type(), FileType::File);
        assert_eq!(node.mode(), Mode::new(FILE_MODE));

        assert_eq!(
            fdinfo_lookup_with(&MOCK, ProcPid::Fixed(7), "9").err(),
            Some(KernelError::NotFound)
        );
        assert_eq!(
            fdinfo_lookup_with(&MOCK, ProcPid::Fixed(7), "x").err(),
            Some(KernelError::NotFound)
        );
        assert_eq!(
            fdinfo_lookup_with(&MOCK, ProcPid::Fixed(7), "").err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            fdinfo_lookup_with(&MOCK, ProcPid::Fixed(8), "3").err(),
            Some(KernelError::NotFound)
        );
        assert!(fdinfo_lookup_with(&MOCK, ProcPid::Fixed(7), "0").is_ok());
    }

    #[test]
    fn fdinfo_content_uses_the_backend_snapshot() {
        let content = fdinfo_content_with(&MOCK, ProcPid::Fixed(7), 3).expect("fd 3 content");
        assert_eq!(
            content,
            b"pos:\t42\nflags:\t02000002\nmnt_id:\t17\nino:\t99\n"
        );
        assert_eq!(fdinfo_content_with(&MOCK, ProcPid::Fixed(7), 9), None);
        assert_eq!(fdinfo_content_with(&MOCK, ProcPid::Fixed(8), 3), None);
    }
}

#[cfg(test)]
mod login_node_tests {
    use super::*;

    fn read_all(node: Node) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut offset = 0;
        loop {
            let mut chunk = [0u8; 32];
            let read = node.read(offset, &mut chunk).expect("read");
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
            offset += read as u64;
        }
        bytes
    }

    fn process_node(pid: u64, file: ProcessFile) -> Node {
        Node::ProcessFile {
            pid: ProcPid::Fixed(pid),
            file,
        }
    }

    fn inode(node: Node) -> ProcNode {
        ProcNode { node }
    }

    #[test]
    fn uid_map_matches_initial_namespace_layout() {
        let node = process_node(9001, ProcessFile::UidMap);
        assert_eq!(node.mode(), Mode::new(S_IFREG | 0o444));
        assert_eq!(node.size(), 33);
        let content = read_all(node);
        assert_eq!(content, UID_MAP);
        assert_eq!(content, b"         0          0 4294967295\n");
        assert_eq!(
            node.write(0, b"x").unwrap_err(),
            KernelError::Abi(Errno::EROFS)
        );
    }

    #[test]
    fn limits_match_the_kernel_rlimit_table() {
        let node = process_node(9002, ProcessFile::Limits);
        assert_eq!(node.mode(), Mode::new(S_IFREG | 0o444));
        let text = String::from_utf8(read_all(node)).expect("utf-8 limits");
        assert!(text.starts_with("Limit "));
        assert!(text.contains("Max open files"));
        assert!(text.contains("512"));
        assert!(text.contains("Max stack size"));
        assert!(text.contains("8388608"));
        assert!(text.contains("Max processes"));
        assert!(text.len() > 512);
    }

    #[test]
    fn loginuid_accepts_the_pam_read_truncate_write_sequence() {
        let pid = 9010;
        let node = process_node(pid, ProcessFile::LoginUid);
        assert_eq!(node.mode(), Mode::new(S_IFREG | 0o644));
        assert_eq!(read_all(node), b"4294967295");
        assert_eq!(inode(node).truncate(0), Ok(()));
        assert_eq!(node.write(0, b"0"), Ok(1));
        assert_eq!(read_all(node), b"0");
        assert_eq!(node.write(0, b"1000\n"), Ok(5));
        assert_eq!(read_all(node), b"1000");
        // Another PID still reports the unset value.
        assert_eq!(
            read_all(process_node(pid + 1, ProcessFile::LoginUid)),
            b"4294967295"
        );
        assert_eq!(
            node.write(0, b"not-a-uid").unwrap_err(),
            KernelError::InvalidArgument
        );
        assert_eq!(node.write(0, b"-1"), Ok(2));
        assert_eq!(read_all(node), b"4294967295");
        assert_eq!(inode(node).truncate(1), Err(KernelError::Abi(Errno::EROFS)));
    }

    #[test]
    fn other_process_files_remain_read_only() {
        let node = process_node(9020, ProcessFile::UidMap);
        assert_eq!(
            inode(node).truncate(0).unwrap_err(),
            KernelError::Abi(Errno::EROFS)
        );
        let version = Node::StaticFile(StaticFile::Version);
        assert_eq!(
            version.write(0, b"x").unwrap_err(),
            KernelError::Abi(Errno::EROFS)
        );
    }
}
