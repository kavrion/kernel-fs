//! Standard cgroup v2 attributes: names, payloads and write validation.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::{KernelError, KernelResult};

use super::hooks::{CgroupEventKind, CpuTimes, PendingEvent, pid_exists};
use super::state::{
    DEFAULT_CPU_PERIOD_US, DEFAULT_CPU_WEIGHT, Limits, State, UNLIMITED, dir_ino, format_cpu_max,
    format_cpu_stat, parse_cpu_max, parse_cpu_weight,
};

/// Controllers advertised by `cgroup.controllers`.
pub const CONTROLLERS: [&str; 5] = ["cpuset", "cpu", "io", "memory", "pids"];

/// Standard zero-valued keys of `memory.stat`.
const MEMORY_STAT: &str = "\
anon 0
file 0
kernel 0
kernel_stack 0
pagetables 0
sec_pagetables 0
percpu 0
sock 0
vmalloc 0
shmem 0
zswap 0
zswapped 0
file_mapped 0
file_dirty 0
file_writeback 0
swapcached 0
anon_thp 0
file_thp 0
shmem_thp 0
inactive_anon 0
active_anon 0
inactive_file 0
active_file 0
unevictable 0
slab_reclaimable 0
slab_unreclaimable 0
slab 0
workingset_refault_anon 0
workingset_refault_file 0
workingset_activate_anon 0
workingset_activate_file 0
workingset_restore_anon 0
workingset_restore_file 0
workingset_nodereclaim 0
pgscan 0
pgsteal 0
pgscan_kswapd 0
pgsteal_kswapd 0
pgscan_direct 0
pgsteal_direct 0
pgdemote_kswapd 0
pgdemote_direct 0
pgdemote_khugepaged 0
nr_dirty 0
nr_writeback 0
nr_writeback_temp 0
nr_shmem 0
nr_shmem_hugepages 0
nr_shmem_pmdmapped 0
nr_anon_transparent_hugepages 0
nr_free_cma 0
";

/// Zero-valued counters of `memory.events`.
const MEMORY_EVENTS: &str = "\
low 0
high 0
max 0
oom 0
oom_kill 0
oom_group_kill 0
sock_throttled 0
";

/// Zero-valued counters of `pids.events`.
const PIDS_EVENTS: &str = "max 0\n";

/// One standard cgroup2 attribute file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attr {
    Controllers,
    SubtreeControl,
    Procs,
    Threads,
    Events,
    Kind,
    MaxDepth,
    MaxDescendants,
    Stat,
    Kill,
    Freeze,
    Pressure,
    MemoryCurrent,
    MemoryMax,
    MemoryHigh,
    MemoryLow,
    MemoryMin,
    MemoryPeak,
    MemorySwapCurrent,
    MemorySwapMax,
    MemoryStat,
    MemoryEvents,
    MemoryOomGroup,
    PidsCurrent,
    PidsMax,
    PidsEvents,
    PidsPeak,
    CpuStat,
    CpuMax,
    CpuWeight,
}

impl Attr {
    pub(crate) const ALL: [Self; 30] = [
        Self::Controllers,
        Self::SubtreeControl,
        Self::Procs,
        Self::Threads,
        Self::Events,
        Self::Kind,
        Self::MaxDepth,
        Self::MaxDescendants,
        Self::Stat,
        Self::Kill,
        Self::Freeze,
        Self::Pressure,
        Self::MemoryCurrent,
        Self::MemoryMax,
        Self::MemoryHigh,
        Self::MemoryLow,
        Self::MemoryMin,
        Self::MemoryPeak,
        Self::MemorySwapCurrent,
        Self::MemorySwapMax,
        Self::MemoryStat,
        Self::MemoryEvents,
        Self::MemoryOomGroup,
        Self::PidsCurrent,
        Self::PidsMax,
        Self::PidsEvents,
        Self::PidsPeak,
        Self::CpuStat,
        Self::CpuMax,
        Self::CpuWeight,
    ];

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "cgroup.controllers" => Some(Self::Controllers),
            "cgroup.subtree_control" => Some(Self::SubtreeControl),
            "cgroup.procs" => Some(Self::Procs),
            "cgroup.threads" => Some(Self::Threads),
            "cgroup.events" => Some(Self::Events),
            "cgroup.type" => Some(Self::Kind),
            "cgroup.max.depth" => Some(Self::MaxDepth),
            "cgroup.max.descendants" => Some(Self::MaxDescendants),
            "cgroup.stat" => Some(Self::Stat),
            "cgroup.kill" => Some(Self::Kill),
            "cgroup.freeze" => Some(Self::Freeze),
            "cgroup.pressure" => Some(Self::Pressure),
            "memory.current" => Some(Self::MemoryCurrent),
            "memory.max" => Some(Self::MemoryMax),
            "memory.high" => Some(Self::MemoryHigh),
            "memory.low" => Some(Self::MemoryLow),
            "memory.min" => Some(Self::MemoryMin),
            "memory.peak" => Some(Self::MemoryPeak),
            "memory.swap.current" => Some(Self::MemorySwapCurrent),
            "memory.swap.max" => Some(Self::MemorySwapMax),
            "memory.stat" => Some(Self::MemoryStat),
            "memory.events" => Some(Self::MemoryEvents),
            "memory.oom.group" => Some(Self::MemoryOomGroup),
            "pids.current" => Some(Self::PidsCurrent),
            "pids.max" => Some(Self::PidsMax),
            "pids.events" => Some(Self::PidsEvents),
            "pids.peak" => Some(Self::PidsPeak),
            "cpu.stat" => Some(Self::CpuStat),
            "cpu.max" => Some(Self::CpuMax),
            "cpu.weight" => Some(Self::CpuWeight),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Controllers => "cgroup.controllers",
            Self::SubtreeControl => "cgroup.subtree_control",
            Self::Procs => "cgroup.procs",
            Self::Threads => "cgroup.threads",
            Self::Events => "cgroup.events",
            Self::Kind => "cgroup.type",
            Self::MaxDepth => "cgroup.max.depth",
            Self::MaxDescendants => "cgroup.max.descendants",
            Self::Stat => "cgroup.stat",
            Self::Kill => "cgroup.kill",
            Self::Freeze => "cgroup.freeze",
            Self::Pressure => "cgroup.pressure",
            Self::MemoryCurrent => "memory.current",
            Self::MemoryMax => "memory.max",
            Self::MemoryHigh => "memory.high",
            Self::MemoryLow => "memory.low",
            Self::MemoryMin => "memory.min",
            Self::MemoryPeak => "memory.peak",
            Self::MemorySwapCurrent => "memory.swap.current",
            Self::MemorySwapMax => "memory.swap.max",
            Self::MemoryStat => "memory.stat",
            Self::MemoryEvents => "memory.events",
            Self::MemoryOomGroup => "memory.oom.group",
            Self::PidsCurrent => "pids.current",
            Self::PidsMax => "pids.max",
            Self::PidsEvents => "pids.events",
            Self::PidsPeak => "pids.peak",
            Self::CpuStat => "cpu.stat",
            Self::CpuMax => "cpu.max",
            Self::CpuWeight => "cpu.weight",
        }
    }

    /// Synthetic inode offset inside one cgroup directory.
    pub(crate) fn index(self) -> u64 {
        self as u64
    }

    /// Attribute payload for `dir`; `pid` is the current process ID.
    pub(crate) fn content(self, state: &State, dir: usize, pid: u64) -> Vec<u8> {
        match self {
            Self::Controllers => b"cpuset cpu io memory pids\n".to_vec(),
            Self::SubtreeControl => {
                let mask = state.node(dir).map_or(0, |node| node.subtree);
                let mut text = String::new();
                for (index, controller) in CONTROLLERS.iter().enumerate() {
                    if mask & (1 << index) != 0 {
                        if !text.is_empty() {
                            text.push(' ');
                        }
                        text.push_str(controller);
                    }
                }
                text.push('\n');
                text.into_bytes()
            }
            Self::Procs | Self::Threads => {
                if pid == 0 {
                    Vec::new()
                } else {
                    format!("{pid}\n").into_bytes()
                }
            }
            Self::Events => {
                let frozen = state.node(dir).is_ok_and(|node| node.frozen);
                let populated = state.populated(dir);
                format!("populated {populated}\nfrozen {}\n", u8::from(frozen)).into_bytes()
            }
            Self::Kind => b"domain\n".to_vec(),
            Self::MaxDepth | Self::MaxDescendants => b"max\n".to_vec(),
            Self::Stat => format!(
                "nr_descendants {}\nnr_dying_descendants 0\n",
                state.descendants(dir)
            )
            .into_bytes(),
            Self::Kill => b"0\n".to_vec(),
            Self::Freeze => {
                let frozen = state.node(dir).is_ok_and(|node| node.frozen);
                format!("{}\n", u8::from(frozen)).into_bytes()
            }
            Self::Pressure => b"some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n\
full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"
                .to_vec(),
            Self::MemoryCurrent | Self::MemorySwapCurrent => b"0\n".to_vec(),
            Self::MemoryMax => {
                limit_text(state.node(dir).map_or(UNLIMITED, |n| n.limits.memory_max))
            }
            Self::MemoryHigh => {
                limit_text(state.node(dir).map_or(UNLIMITED, |n| n.limits.memory_high))
            }
            Self::MemoryLow => limit_text(state.node(dir).map_or(0, |n| n.limits.memory_low)),
            Self::MemoryMin => limit_text(state.node(dir).map_or(0, |n| n.limits.memory_min)),
            Self::MemoryPeak => {
                format!("{}\n", state.node(dir).map_or(0, |n| n.limits.memory_peak)).into_bytes()
            }
            Self::MemorySwapMax => limit_text(
                state
                    .node(dir)
                    .map_or(UNLIMITED, |n| n.limits.memory_swap_max),
            ),
            Self::MemoryStat => MEMORY_STAT.as_bytes().to_vec(),
            Self::MemoryEvents => MEMORY_EVENTS.as_bytes().to_vec(),
            Self::MemoryOomGroup => format!(
                "{}\n",
                u8::from(state.node(dir).is_ok_and(|node| node.limits.oom_group))
            )
            .into_bytes(),
            Self::PidsCurrent => format!(
                "{}\n",
                state.node(dir).map_or(0, |node| node.pids_current())
            )
            .into_bytes(),
            Self::PidsMax => limit_text(state.node(dir).map_or(UNLIMITED, |n| n.limits.pids_max)),
            Self::PidsEvents => PIDS_EVENTS.as_bytes().to_vec(),
            Self::PidsPeak => {
                format!("{}\n", state.node(dir).map_or(0, |n| n.limits.pids_peak)).into_bytes()
            }
            Self::CpuStat => {
                let times = state
                    .node(dir)
                    .map_or_else(|_| CpuTimes::default(), |n| n.cpu.times());
                format_cpu_stat(times)
            }
            Self::CpuMax => {
                let (quota, period) = state
                    .node(dir)
                    .map_or((UNLIMITED, DEFAULT_CPU_PERIOD_US), |n| {
                        (n.cpu.quota_us, n.cpu.period_us)
                    });
                format_cpu_max(quota, period)
            }
            Self::CpuWeight => format!(
                "{}\n",
                state.node(dir).map_or(DEFAULT_CPU_WEIGHT, |n| n.cpu.weight)
            )
            .into_bytes(),
        }
    }

    /// Apply a userspace write to this attribute and return events to emit.
    pub(crate) fn write(
        self,
        state: &mut State,
        dir: usize,
        data: &[u8],
    ) -> KernelResult<Vec<PendingEvent>> {
        match self {
            // Controllers are fixed; accepting the write keeps tools that
            // probe the interface working.
            Self::Controllers => Ok(Vec::new()),
            Self::SubtreeControl => {
                let text = text_of(data)?;
                let current = state
                    .nodes
                    .get(dir)
                    .and_then(Option::as_ref)
                    .ok_or(KernelError::NotFound)?
                    .subtree;
                let mut mask = current;
                for token in text.split_whitespace() {
                    let (enable, name) = match token.as_bytes().first() {
                        Some(b'+') => (true, &token[1..]),
                        Some(b'-') => (false, &token[1..]),
                        _ => return Err(KernelError::InvalidArgument),
                    };
                    let bit = controller_bit(name).ok_or(KernelError::InvalidArgument)?;
                    if enable {
                        mask |= bit;
                    } else {
                        mask &= !bit;
                    }
                }
                if let Some(node) = state.nodes.get_mut(dir).and_then(Option::as_mut) {
                    node.subtree = mask;
                }
                Ok(Vec::new())
            }
            Self::Procs => {
                let text = text_of(data)?;
                let mut pids = Vec::new();
                for token in text.split_whitespace() {
                    pids.push(parse_pid(token)?);
                }
                state.node(dir)?;
                let before = state.populated_snapshot(dir);
                state.node_mut(dir)?.record_pids(&pids);
                Ok(state.populated_events(&before))
            }
            Self::Threads => {
                let text = text_of(data)?;
                let mut threads = Vec::new();
                for token in text.split_whitespace() {
                    threads.push(parse_pid(token)?);
                }
                state.node(dir)?;
                let before = state.populated_snapshot(dir);
                state.node_mut(dir)?.record_threads(&threads);
                Ok(state.populated_events(&before))
            }
            Self::Freeze => {
                let frozen = match text_of(data)? {
                    "0" => false,
                    "1" => true,
                    _ => return Err(KernelError::InvalidArgument),
                };
                state.node(dir)?;
                if state.node(dir)?.frozen == frozen {
                    return Ok(Vec::new());
                }
                let path = state.path_of(dir).ok_or(KernelError::NotFound)?;
                let ino = dir_ino(dir);
                state.node_mut(dir)?.frozen = frozen;
                Ok(alloc::vec![PendingEvent::new(
                    path,
                    ino,
                    CgroupEventKind::Frozen
                )])
            }
            Self::Kill => match text_of(data)? {
                "1" => Ok(Vec::new()),
                _ => Err(KernelError::InvalidArgument),
            },
            Self::MaxDepth | Self::MaxDescendants => {
                let text = text_of(data)?;
                if text == "max"
                    || (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
                {
                    Ok(Vec::new())
                } else {
                    Err(KernelError::InvalidArgument)
                }
            }
            Self::MemoryMax => write_limit(state, dir, data, |limits| &mut limits.memory_max),
            Self::MemoryHigh => write_limit(state, dir, data, |limits| &mut limits.memory_high),
            Self::MemoryLow => write_limit(state, dir, data, |limits| &mut limits.memory_low),
            Self::MemoryMin => write_limit(state, dir, data, |limits| &mut limits.memory_min),
            Self::MemorySwapMax => {
                write_limit(state, dir, data, |limits| &mut limits.memory_swap_max)
            }
            Self::PidsMax => write_limit(state, dir, data, |limits| &mut limits.pids_max),
            Self::MemoryPeak => {
                // The kernel accepts any non-empty string and resets the
                // peak to the current usage; current memory is always zero
                // here, so the reset only validates the write.
                if data.is_empty() {
                    return Err(KernelError::InvalidArgument);
                }
                state.node_mut(dir)?.limits.memory_peak = 0;
                Ok(Vec::new())
            }
            Self::MemoryOomGroup => {
                let group = match text_of(data)? {
                    "0" => false,
                    "1" => true,
                    _ => return Err(KernelError::InvalidArgument),
                };
                state.node_mut(dir)?.limits.oom_group = group;
                Ok(Vec::new())
            }
            Self::CpuMax => {
                let current_period = state.node(dir)?.cpu.period_us;
                let (quota_us, period_us) = parse_cpu_max(data, current_period)?;
                let cpu = &mut state.node_mut(dir)?.cpu;
                cpu.quota_us = quota_us;
                cpu.period_us = period_us;
                Ok(Vec::new())
            }
            Self::CpuWeight => {
                let weight = parse_cpu_weight(data)?;
                state.node_mut(dir)?.cpu.weight = weight;
                Ok(Vec::new())
            }
            Self::Events
            | Self::Kind
            | Self::Stat
            | Self::Pressure
            | Self::MemoryCurrent
            | Self::MemorySwapCurrent
            | Self::MemoryStat
            | Self::MemoryEvents
            | Self::PidsCurrent
            | Self::PidsEvents
            | Self::PidsPeak
            | Self::CpuStat => Err(KernelError::Abi(Errno::EROFS)),
        }
    }
}

/// Controller bit used by `cgroup.subtree_control`.
fn controller_bit(name: &str) -> Option<u8> {
    CONTROLLERS
        .iter()
        .position(|controller| *controller == name)
        .map(|index| 1 << index)
}

/// Render a stored limit, mapping `UNLIMITED` back to the `max` token.
fn limit_text(value: u64) -> Vec<u8> {
    if value == UNLIMITED {
        b"max\n".to_vec()
    } else {
        format!("{value}\n").into_bytes()
    }
}

/// Parse a non-empty decimal `u64`.
fn parse_u64(text: &str) -> KernelResult<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(KernelError::InvalidArgument);
    }
    text.parse::<u64>()
        .map_err(|_| KernelError::InvalidArgument)
}

/// Parse a limit write: `max` or a decimal `u64`.
fn parse_limit(data: &[u8]) -> KernelResult<u64> {
    let text = text_of(data)?;
    if text == "max" {
        return Ok(UNLIMITED);
    }
    parse_u64(text)
}

fn write_limit(
    state: &mut State,
    dir: usize,
    data: &[u8],
    slot: fn(&mut Limits) -> &mut u64,
) -> KernelResult<Vec<PendingEvent>> {
    let value = parse_limit(data)?;
    *slot(&mut state.node_mut(dir)?.limits) = value;
    Ok(Vec::new())
}

fn parse_pid(token: &str) -> KernelResult<u64> {
    let pid = parse_u64(token)?;
    if pid == 0 || !pid_exists(pid) {
        return Err(KernelError::InvalidArgument);
    }
    Ok(pid)
}

fn text_of(data: &[u8]) -> KernelResult<&str> {
    core::str::from_utf8(data)
        .map(str::trim)
        .map_err(|_| KernelError::InvalidArgument)
}
