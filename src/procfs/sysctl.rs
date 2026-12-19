//! `/proc/sys` sysctl tree: kernel identity, VM/fs/net knobs and writable
//! control files read by systemd and desktop services.
//!
//! The tree is table-driven. Dynamic values (`hostname`, `domainname`,
//! `net.ipv4.ping_group_range`) route through the registered [`ProcBackend`];
//! numeric knobs accept decimal writes and keep a bounded per-file override
//! value; `kernel.core_pattern` keeps a small string buffer. Read-only files
//! still reject writes and truncation with `EROFS`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use kernel_abi::types::{Ino, Mode};

use crate::vfs::{DirEntry, FileType, S_IFDIR, S_IFREG};

use super::copy_out;

/// Base of the synthetic inode range reserved for `/proc/sys`.
pub(super) const SYSCTL_INO_BASE: u64 = 0x4000_0000_0000_0000;
const SYSCTL_DIR_MODE: u32 = S_IFDIR | 0o555;
const SYSCTL_FILE_MODE: u32 = S_IFREG | 0o444;
const SYSCTL_WRITE_MODE: u32 = S_IFREG | 0o644;
const HOSTNAME_MAX: usize = 64;
const DEFAULT_HOSTNAME: &[u8] = b"kavrion";
const DEFAULT_DOMAINNAME: &[u8] = b"(none)";
/// Largest GID accepted by `net.ipv4.ping_group_range`.
const PING_GROUP_RANGE_MAX: u32 = 0x7fff_ffff;
const DEFAULT_PING_GROUP_RANGE: (u32, u32) = (0, PING_GROUP_RANGE_MAX);
const CORE_PATTERN_MAX: usize = 127;
const KNOB_OVERRIDE_SLOTS: usize = 64;

struct NameBuffer<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> NameBuffer<N> {
    const fn new(default: &[u8]) -> Self {
        let mut bytes = [0u8; N];
        let mut index = 0;
        while index < default.len() && index < N {
            bytes[index] = default[index];
            index += 1;
        }
        Self { bytes, len: index }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    fn set(&mut self, data: &[u8]) {
        self.bytes = [0u8; N];
        let copy = data.len().min(N);
        self.bytes[..copy].copy_from_slice(&data[..copy]);
        self.len = copy;
    }
}

static HOSTNAME: SpinLock<NameBuffer<HOSTNAME_MAX>> =
    SpinLock::new(NameBuffer::new(DEFAULT_HOSTNAME));
static DOMAINNAME: SpinLock<NameBuffer<HOSTNAME_MAX>> =
    SpinLock::new(NameBuffer::new(DEFAULT_DOMAINNAME));
static PING_GROUP_RANGE: SpinLock<(u32, u32)> = SpinLock::new(DEFAULT_PING_GROUP_RANGE);
static KNOB_OVERRIDES: SpinLock<[Option<u64>; KNOB_OVERRIDE_SLOTS]> =
    SpinLock::new([None; KNOB_OVERRIDE_SLOTS]);
static CORE_PATTERN: SpinLock<NameBuffer<CORE_PATTERN_MAX>> =
    SpinLock::new(NameBuffer::new(b"core"));
/// Per-boot random identifier exposed at `/proc/sys/kernel/random/boot_id`.
static BOOT_ID: SpinLock<Option<String>> = SpinLock::new(None);

/// Return the boot UUID, generating and caching it on first use.
fn boot_id_text() -> String {
    let mut guard = BOOT_ID.lock();
    if let Some(id) = guard.as_ref() {
        return id.clone();
    }
    let mut bytes = [0u8; 16];
    kernel_core::rand::fill_bytes_insecure(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let id = format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    );
    *guard = Some(id.clone());
    id
}

/// How a sysctl file produces and validates its value.
#[derive(Clone, Copy)]
enum FileKind {
    Hostname,
    Domainname,
    Static(&'static str),
    CapLastCap,
    BootId,
    PingGroupRange,
    Numeric(&'static str),
    CorePattern,
}

/// One sysctl file definition.
struct FileDef {
    dir: &'static str,
    name: &'static str,
    kind: FileKind,
    writable: bool,
}

const fn file(dir: &'static str, name: &'static str, kind: FileKind, writable: bool) -> FileDef {
    FileDef {
        dir,
        name,
        kind,
        writable,
    }
}

static DIRS: &[&str] = &[
    "kernel",
    "kernel/random",
    "fs",
    "fs/inotify",
    "net",
    "net/ipv4",
    "net/core",
    "vm",
];

static FILES: &[FileDef] = &[
    // /proc/sys/kernel
    file("kernel", "hostname", FileKind::Hostname, true),
    file("kernel", "domainname", FileKind::Domainname, true),
    file(
        "kernel",
        "ostype",
        FileKind::Static(kernel_abi::identity::SYSNAME),
        false,
    ),
    file(
        "kernel",
        "osrelease",
        FileKind::Static(kernel_abi::identity::OS_RELEASE),
        false,
    ),
    file(
        "kernel",
        "version",
        FileKind::Static(kernel_abi::identity::VERSION_SYSCTL),
        false,
    ),
    file("kernel", "cap_last_cap", FileKind::CapLastCap, false),
    file("kernel", "pid_max", FileKind::Numeric("4194304"), true),
    file("kernel", "threads-max", FileKind::Numeric("65536"), true),
    file("kernel", "core_pattern", FileKind::CorePattern, true),
    file("kernel", "core_uses_pid", FileKind::Numeric("0"), true),
    file(
        "kernel",
        "sched_autogroup_enabled",
        FileKind::Numeric("1"),
        true,
    ),
    file("kernel", "kptr_restrict", FileKind::Numeric("0"), true),
    file("kernel", "dmesg_restrict", FileKind::Numeric("0"), true),
    file(
        "kernel",
        "perf_event_paranoid",
        FileKind::Numeric("2"),
        true,
    ),
    // /proc/sys/kernel/random
    file("kernel/random", "boot_id", FileKind::BootId, false),
    file(
        "kernel/random",
        "uuid",
        FileKind::Static("00000000-0000-4000-8000-000000000002"),
        false,
    ),
    file(
        "kernel/random",
        "entropy_avail",
        FileKind::Numeric("256"),
        false,
    ),
    // /proc/sys/fs
    file(
        "fs",
        "file-max",
        FileKind::Numeric("9223372036854775807"),
        true,
    ),
    file("fs", "nr_open", FileKind::Numeric("1048576"), true),
    file("fs", "pipe-max-size", FileKind::Numeric("1048576"), true),
    file("fs", "protected_regular", FileKind::Numeric("0"), true),
    file("fs", "protected_hardlinks", FileKind::Numeric("0"), true),
    file("fs", "protected_symlinks", FileKind::Numeric("0"), true),
    file("fs", "suid_dumpable", FileKind::Numeric("0"), true),
    // /proc/sys/fs/inotify
    file(
        "fs/inotify",
        "max_user_watches",
        FileKind::Numeric("1048576"),
        true,
    ),
    file(
        "fs/inotify",
        "max_user_instances",
        FileKind::Numeric("128"),
        true,
    ),
    file(
        "fs/inotify",
        "max_queued_events",
        FileKind::Numeric("16384"),
        true,
    ),
    // /proc/sys/net/ipv4
    file(
        "net/ipv4",
        "ping_group_range",
        FileKind::PingGroupRange,
        true,
    ),
    file("net/ipv4", "ip_forward", FileKind::Numeric("0"), true),
    file("net/ipv4", "tcp_syncookies", FileKind::Numeric("1"), true),
    file(
        "net/ipv4",
        "ip_local_port_range",
        FileKind::Static("32768 60999"),
        false,
    ),
    file("net/ipv4", "tcp_tw_reuse", FileKind::Numeric("2"), true),
    file(
        "net/ipv4",
        "icmp_echo_ignore_all",
        FileKind::Numeric("0"),
        true,
    ),
    file("net/ipv4", "tcp_fin_timeout", FileKind::Numeric("60"), true),
    file(
        "net/ipv4",
        "tcp_keepalive_time",
        FileKind::Numeric("7200"),
        true,
    ),
    file(
        "net/ipv4",
        "tcp_keepalive_intvl",
        FileKind::Numeric("75"),
        true,
    ),
    file(
        "net/ipv4",
        "tcp_keepalive_probes",
        FileKind::Numeric("9"),
        true,
    ),
    file(
        "net/ipv4",
        "tcp_max_syn_backlog",
        FileKind::Numeric("4096"),
        true,
    ),
    file(
        "net/ipv4",
        "tcp_rmem",
        FileKind::Static("4096 131072 6291456"),
        false,
    ),
    file(
        "net/ipv4",
        "tcp_wmem",
        FileKind::Static("4096 16384 4194304"),
        false,
    ),
    // /proc/sys/net/core
    file("net/core", "rmem_max", FileKind::Numeric("212992"), true),
    file("net/core", "wmem_max", FileKind::Numeric("212992"), true),
    file(
        "net/core",
        "rmem_default",
        FileKind::Numeric("212992"),
        true,
    ),
    file(
        "net/core",
        "wmem_default",
        FileKind::Numeric("212992"),
        true,
    ),
    file(
        "net/core",
        "netdev_max_backlog",
        FileKind::Numeric("1000"),
        true,
    ),
    file("net/core", "somaxconn", FileKind::Numeric("4096"), true),
    file("net/core", "optmem_max", FileKind::Numeric("131072"), true),
    // /proc/sys/vm
    file("vm", "overcommit_memory", FileKind::Numeric("0"), true),
    file("vm", "overcommit_ratio", FileKind::Numeric("50"), true),
    file("vm", "swappiness", FileKind::Numeric("60"), true),
    file("vm", "max_map_count", FileKind::Numeric("65530"), true),
    file("vm", "dirty_ratio", FileKind::Numeric("20"), true),
    file(
        "vm",
        "dirty_background_ratio",
        FileKind::Numeric("10"),
        true,
    ),
    file(
        "vm",
        "dirty_expire_centisecs",
        FileKind::Numeric("3000"),
        true,
    ),
    file(
        "vm",
        "dirty_writeback_centisecs",
        FileKind::Numeric("500"),
        true,
    ),
    file("vm", "vfs_cache_pressure", FileKind::Numeric("100"), true),
    file("vm", "mmap_min_addr", FileKind::Numeric("65536"), true),
    file("vm", "min_free_kbytes", FileKind::Numeric("0"), true),
    file("vm", "panic_on_oom", FileKind::Numeric("0"), true),
    file("vm", "zone_reclaim_mode", FileKind::Numeric("0"), true),
];

const _: () = assert!(FILES.len() <= KNOB_OVERRIDE_SLOTS);

/// Nodes of the `/proc/sys` tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SysNode {
    Root,
    Dir(u16),
    File(u16),
}

impl SysNode {
    pub(super) fn ino(self) -> u64 {
        let offset = match self {
            Self::Root => 1,
            Self::Dir(index) => 2 + u64::from(index),
            Self::File(index) => 64 + u64::from(index),
        };
        SYSCTL_INO_BASE.wrapping_add(offset)
    }

    pub(super) fn is_dir(self) -> bool {
        matches!(self, Self::Root | Self::Dir(_))
    }

    pub(super) fn mode(self) -> Mode {
        match self {
            Self::Root | Self::Dir(_) => Mode::new(SYSCTL_DIR_MODE),
            Self::File(index) => {
                let def = &FILES[usize::from(index)];
                if def.writable {
                    Mode::new(SYSCTL_WRITE_MODE)
                } else {
                    Mode::new(SYSCTL_FILE_MODE)
                }
            }
        }
    }

    fn dir_path(index: usize) -> &'static str {
        DIRS[index]
    }

    pub(super) fn content(self) -> Option<Vec<u8>> {
        let Self::File(index) = self else {
            return None;
        };
        let slot = usize::from(index);
        let def = &FILES[slot];
        let value = match def.kind {
            FileKind::Hostname => {
                let mut data = super::backend()
                    .and_then(|backend| backend.hostname())
                    .unwrap_or_else(|| HOSTNAME.lock().as_bytes().to_vec());
                data.push(b'\n');
                return Some(data);
            }
            FileKind::Domainname => {
                let mut data = super::backend()
                    .and_then(|backend| backend.domainname())
                    .unwrap_or_else(|| DOMAINNAME.lock().as_bytes().to_vec());
                data.push(b'\n');
                return Some(data);
            }
            FileKind::CapLastCap => format!("{}\n", kernel_abi::caps::CAP_LAST_CAP).into_bytes(),
            FileKind::BootId => format!("{}\n", boot_id_text()).into_bytes(),
            FileKind::PingGroupRange => {
                let (low, high) = super::backend()
                    .and_then(|backend| backend.ping_group_range())
                    .unwrap_or_else(|| *PING_GROUP_RANGE.lock());
                format!("{low} {high}\n").into_bytes()
            }
            FileKind::Numeric(default) => {
                let overridden = KNOB_OVERRIDES.lock()[slot];
                match overridden {
                    Some(value) => format!("{value}\n").into_bytes(),
                    None => format!("{default}\n").into_bytes(),
                }
            }
            FileKind::CorePattern => {
                let mut data = CORE_PATTERN.lock().as_bytes().to_vec();
                data.push(b'\n');
                data
            }
            FileKind::Static(text) => format!("{text}\n").into_bytes(),
        };
        Some(value)
    }

    pub(super) fn read(self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        let data = self.content().ok_or(KernelError::Abi(Errno::EISDIR))?;
        Ok(copy_out(&data, offset, buf))
    }

    pub(super) fn writable(self) -> bool {
        matches!(self, Self::File(index) if FILES[usize::from(index)].writable)
    }

    pub(super) fn write(self, data: &[u8]) -> KernelResult<usize> {
        let Self::File(index) = self else {
            return Err(KernelError::Abi(Errno::EISDIR));
        };
        let slot = usize::from(index);
        let def = &FILES[slot];
        if !def.writable {
            return Err(KernelError::Abi(Errno::EROFS));
        }
        match def.kind {
            FileKind::Hostname | FileKind::Domainname => {
                let text = core::str::from_utf8(data)
                    .map_err(|_| KernelError::InvalidArgument)?
                    .trim_end_matches(['\n', '\r']);
                if text.is_empty()
                    || text.len() > HOSTNAME_MAX
                    || text.as_bytes().contains(&0)
                    || !text.is_ascii()
                {
                    return Err(KernelError::InvalidArgument);
                }
                if let Some(backend) = super::backend() {
                    let result = if matches!(def.kind, FileKind::Hostname) {
                        backend.set_hostname(text)
                    } else {
                        backend.set_domainname(text)
                    };
                    if let Some(result) = result {
                        result?;
                        return Ok(data.len());
                    }
                }
                if matches!(def.kind, FileKind::Hostname) {
                    HOSTNAME.lock().set(text.as_bytes());
                } else {
                    DOMAINNAME.lock().set(text.as_bytes());
                }
                Ok(data.len())
            }
            FileKind::PingGroupRange => {
                let (low, high) = parse_ping_group_range(data)?;
                if let Some(backend) = super::backend()
                    && let Some(result) = backend.set_ping_group_range(low, high)
                {
                    result?;
                    return Ok(data.len());
                }
                *PING_GROUP_RANGE.lock() = (low, high);
                Ok(data.len())
            }
            FileKind::Numeric(_) => {
                let text = core::str::from_utf8(data)
                    .map_err(|_| KernelError::InvalidArgument)?
                    .trim();
                if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(KernelError::InvalidArgument);
                }
                let value = text
                    .parse::<u64>()
                    .map_err(|_| KernelError::InvalidArgument)?;
                KNOB_OVERRIDES.lock()[slot] = Some(value);
                Ok(data.len())
            }
            FileKind::CorePattern => {
                let text = core::str::from_utf8(data)
                    .map_err(|_| KernelError::InvalidArgument)?
                    .trim_end_matches(['\n', '\r']);
                if text.is_empty() || text.len() > CORE_PATTERN_MAX || text.as_bytes().contains(&0)
                {
                    return Err(KernelError::InvalidArgument);
                }
                CORE_PATTERN.lock().set(text.as_bytes());
                Ok(data.len())
            }
            FileKind::CapLastCap | FileKind::BootId | FileKind::Static(_) => {
                Err(KernelError::Abi(Errno::EROFS))
            }
        }
    }

    pub(super) fn lookup(self, name: &str) -> Option<SysNode> {
        if name.is_empty() {
            return None;
        }
        let parent = match self {
            Self::Root => "",
            Self::Dir(index) => Self::dir_path(usize::from(index)),
            Self::File(_) => return None,
        };
        if let Some(index) = DIRS
            .iter()
            .position(|path| child_name(path, parent) == Some(name))
        {
            return Some(Self::Dir(index as u16));
        }
        if let Some(index) = FILES
            .iter()
            .position(|def| def.dir == parent && def.name == name)
        {
            return Some(Self::File(index as u16));
        }
        None
    }

    pub(super) fn entries(self) -> KernelResult<Vec<DirEntry>> {
        let parent = match self {
            Self::Root => "",
            Self::Dir(index) => Self::dir_path(usize::from(index)),
            Self::File(_) => return Err(KernelError::Abi(Errno::ENOTDIR)),
        };
        let mut children: Vec<(&'static str, SysNode)> = Vec::new();
        for (index, path) in DIRS.iter().enumerate() {
            if let Some(name) = child_name(path, parent) {
                children.push((name, Self::Dir(index as u16)));
            }
        }
        for (index, def) in FILES.iter().enumerate() {
            if def.dir == parent {
                children.push((def.name, Self::File(index as u16)));
            }
        }
        children.sort_by(|left, right| left.0.cmp(right.0));
        let mut entries = Vec::with_capacity(children.len() + 2);
        entries.push(DirEntry::new(
            String::from("."),
            Ino::new(self.ino()),
            FileType::Dir,
        ));
        let parent_ino = match self {
            Self::Dir(index) => match parent_dir(Self::dir_path(usize::from(index))) {
                Some(parent_path) => DIRS
                    .iter()
                    .position(|path| *path == parent_path)
                    .map_or(Self::Root, |slot| Self::Dir(slot as u16))
                    .ino(),
                None => Self::Root.ino(),
            },
            _ => Self::Root.ino(),
        };
        entries.push(DirEntry::new(
            String::from(".."),
            Ino::new(parent_ino),
            FileType::Dir,
        ));
        for (name, node) in children {
            entries.push(DirEntry::new(
                String::from(name),
                Ino::new(node.ino()),
                if node.is_dir() {
                    FileType::Dir
                } else {
                    FileType::File
                },
            ));
        }
        Ok(entries)
    }
}

fn child_name<'a>(path: &'a str, parent: &str) -> Option<&'a str> {
    if parent.is_empty() {
        return (!path.contains('/')).then_some(path);
    }
    path.strip_prefix(parent)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|name| !name.is_empty() && !name.contains('/'))
}

fn parent_dir(path: &str) -> Option<&str> {
    let index = path.rfind('/')?;
    Some(&path[..index])
}

fn parse_ping_group_range(data: &[u8]) -> KernelResult<(u32, u32)> {
    let text = core::str::from_utf8(data).map_err(|_| KernelError::InvalidArgument)?;
    let mut fields = text.split_ascii_whitespace();
    let low = fields.next().ok_or(KernelError::InvalidArgument)?;
    let high = fields.next().ok_or(KernelError::InvalidArgument)?;
    if fields.next().is_some() {
        return Err(KernelError::InvalidArgument);
    }
    Ok((parse_gid_token(low)?, parse_gid_token(high)?))
}

fn parse_gid_token(token: &str) -> KernelResult<u32> {
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(KernelError::InvalidArgument);
    }
    let value = token
        .parse::<u32>()
        .map_err(|_| KernelError::InvalidArgument)?;
    if value > PING_GROUP_RANGE_MAX {
        return Err(KernelError::InvalidArgument);
    }
    Ok(value)
}
