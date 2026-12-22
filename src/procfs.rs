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

mod api;
mod node_impl;
use api::backend;
pub use api::{ProcBackend, ProcFdInfo, ProcProcess, clear_backend, set_backend};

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
/// Fixed `stat` fallback contents.
const STAT: &[u8] = b"cpu  0 0 0 0 0 0 0 0 0 0\ncpu0 0 0 0 0 0 0 0 0 0 0\nintr 0\nctxt 0\nbtime 0\nprocesses 1\nprocs_running 1\nprocs_blocked 0\n";
/// Fixed `cpuinfo` fallback contents.
const CPUINFO: &[u8] = b"processor\t: 0\nvendor_id\t: GenuineIntel\nmodel name\t: Kavrion Virtual CPU\ncpu MHz\t\t: 1000.000\nflags\t\t: fpu tsc msr pae cx8 cmov pat pse36 clflush mmx fxsr sse sse2 syscall nx lm\n";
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
/// Offset of the `/proc/<pid>/task` directory inside the PID range.
const TASK_DIR_OFFSET: u64 = 20;
/// Base inode range for `/proc/<pid>/task/<tid>` nodes.
const TASK_INO_BASE: u64 = 0x3000_0000_0000;
/// Base inode of the `/proc/net` directory and files.
const NET_INO_BASE: u64 = 0x5000_0000_0000;
/// PID used by the static fallback tree.
const FALLBACK_PID: u64 = 1;
/// Maximum stored thread/task command name (Linux `TASK_COMM_LEN - 1`).
const COMM_MAX: usize = 15;

/// Per-thread comm names written through `/proc/<pid>/comm` and
/// `/proc/<pid>/task/<tid>/comm`.
static COMM_NAMES: SpinLock<Vec<(u64, [u8; COMM_MAX], usize)>> = SpinLock::new(Vec::new());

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
    Stat,
    CpuInfo,
}

impl StaticFile {
    const ALL: [Self; 12] = [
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
        Self::Stat,
        Self::CpuInfo,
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
            "stat" => Some(Self::Stat),
            "cpuinfo" => Some(Self::CpuInfo),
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
            Self::Stat => "stat",
            Self::CpuInfo => "cpuinfo",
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
            Self::Stat => STAT,
            Self::CpuInfo => CPUINFO,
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
            Self::Stat => backend.proc_stat(),
            Self::CpuInfo => backend.cpuinfo(),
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
    Comm,
    Statm,
    Environ,
    Auxv,
    Smaps,
    Io,
    Sched,
    Mem,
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
            Self::Comm => "comm",
            Self::Statm => "statm",
            Self::Environ => "environ",
            Self::Auxv => "auxv",
            Self::Smaps => "smaps",
            Self::Io => "io",
            Self::Sched => "sched",
            Self::Mem => "mem",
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
            Self::Comm => 11,
            Self::Statm => 12,
            Self::Environ => 13,
            Self::Auxv => 14,
            Self::Smaps => 15,
            Self::Io => 16,
            Self::Sched => 17,
            Self::Mem => 18,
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
    ProcessFile {
        pid: ProcPid,
        file: ProcessFile,
    },
    FdDir(ProcPid),
    FdLink {
        pid: ProcPid,
        fd: u64,
    },
    FdInfoDir(ProcPid),
    FdInfoFile {
        pid: ProcPid,
        fd: u64,
    },
    ExeLink(ProcPid),
    RootLink(ProcPid),
    CwdLink(ProcPid),
    NsDir(ProcPid),
    NsMnt(ProcPid),
    NsUts(ProcPid),
    TaskDir(ProcPid),
    Task(ProcPid, u64),
    TaskFile {
        pid: ProcPid,
        tid: u64,
        file: ProcessFile,
    },
    NetDir,
    NetFile(NetFile),
}

/// Files under `/proc/net`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NetFile {
    Dev,
    Route,
    Arp,
    Tcp,
    Tcp6,
    Udp,
    Udp6,
    Unix,
    Protocols,
}

impl NetFile {
    const ALL: [Self; 9] = [
        Self::Dev,
        Self::Route,
        Self::Arp,
        Self::Tcp,
        Self::Tcp6,
        Self::Udp,
        Self::Udp6,
        Self::Unix,
        Self::Protocols,
    ];
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "dev" => Some(Self::Dev),
            "route" => Some(Self::Route),
            "arp" => Some(Self::Arp),
            "tcp" => Some(Self::Tcp),
            "tcp6" => Some(Self::Tcp6),
            "udp" => Some(Self::Udp),
            "udp6" => Some(Self::Udp6),
            "unix" => Some(Self::Unix),
            "protocols" => Some(Self::Protocols),
            _ => None,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Route => "route",
            Self::Arp => "arp",
            Self::Tcp => "tcp",
            Self::Tcp6 => "tcp6",
            Self::Udp => "udp",
            Self::Udp6 => "udp6",
            Self::Unix => "unix",
            Self::Protocols => "protocols",
        }
    }
    fn index(self) -> u64 {
        Self::ALL
            .iter()
            .position(|file| *file == self)
            .map_or(0, |index| index as u64)
    }
    fn ino(self) -> u64 {
        NET_INO_BASE + 1 + self.index()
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
            } => {
                if size == 0 {
                    clear_loginuid(pid.fallback());
                    return Ok(());
                }
                Err(KernelError::Abi(Errno::EROFS))
            }
            Node::TaskFile {
                tid,
                file: ProcessFile::LoginUid,
                ..
            } => {
                if size == 0 {
                    clear_loginuid(tid);
                    return Ok(());
                }
                Err(KernelError::Abi(Errno::EROFS))
            }
            // Shell redirection (`echo value > /proc/sys/...`) and `sysctl -w`
            // open with `O_TRUNC`; proc control files accept a zero truncate
            // before the write. Read-only files still reject it.
            Node::Sys(node) if size == 0 && node.writable() => Ok(()),
            Node::ProcessFile {
                file: ProcessFile::OomScoreAdj | ProcessFile::Comm,
                ..
            }
            | Node::TaskFile {
                file: ProcessFile::OomScoreAdj | ProcessFile::Comm,
                ..
            } if size == 0 => Ok(()),
            _ => Err(KernelError::Abi(Errno::EROFS)),
        }
    }
}
mod paths;
mod process;

use paths::*;
use process::*;

#[cfg(test)]
pub(super) static TEST_LOCK: SpinLock<()> = SpinLock::new(());

#[cfg(test)]
mod desktop_tests;
mod sysctl;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod unit_tests;
