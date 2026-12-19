//! Mutable tree state, per-node controller limits and CPU accounting.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use super::hooks::{CgroupEventKind, CpuTimes, PendingEvent, notify_pid_cgroup, pid_exists};

/// Inode number of the root cgroup directory.
pub(crate) const ROOT_INO: u64 = 1;
/// Value stored for the `max` token in every limit file.
pub(crate) const UNLIMITED: u64 = u64::MAX;
/// Default `cpu.max` period in microseconds.
pub(crate) const DEFAULT_CPU_PERIOD_US: u64 = 100_000;
/// Default `cpu.weight` value.
pub(crate) const DEFAULT_CPU_WEIGHT: u64 = 100;
/// Minimum `cpu.max` period accepted for writes, in microseconds.
const CPU_PERIOD_MIN_US: u64 = 1_000;
/// Maximum `cpu.max` period accepted for writes, in microseconds.
const CPU_PERIOD_MAX_US: u64 = 1_000_000;
/// Minimum accepted `cpu.weight`.
const CPU_WEIGHT_MIN: u64 = 1;
/// Maximum accepted `cpu.weight`.
const CPU_WEIGHT_MAX: u64 = 10_000;

/// Number of per-directory attribute metadata slots.
///
/// The attribute enum has fewer than 32 entries and inode numbers reserve
/// 32 slots per directory, so the same bound keeps the metadata array small.
pub(crate) const ATTR_META_CAP: usize = 32;

/// Directory inode number for a node index.
pub(crate) fn dir_ino(index: usize) -> u64 {
    index as u64 + ROOT_INO
}

/// Ownership and permission bits for one cgroup node or attribute file.
///
/// cgroup v2 exposes delegation through directory ownership and permissions:
/// systemd's executor calls `chown`/`chmod` on the unit cgroup and on
/// `cgroup.procs`/`cgroup.subtree_control` before dropping privileges, and a
/// user manager creates sub-cgroups inside that delegated directory. The
/// synthetic driver therefore stores these values instead of discarding them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NodeMeta {
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) perms: u32,
    /// Attribute files inherit the directory owner until chowned explicitly,
    /// matching kernfs creating files with `current_fsuid()` while the new
    /// directory is created by its owner.
    pub(crate) owner_set: bool,
}

impl NodeMeta {
    pub(crate) const fn dir(perms: u32) -> Self {
        Self {
            uid: 0,
            gid: 0,
            perms: perms & 0o7777,
            owner_set: true,
        }
    }

    pub(crate) const fn file() -> Self {
        Self {
            uid: 0,
            gid: 0,
            perms: 0o644,
            owner_set: false,
        }
    }
}

/// Memory controller state of one cgroup.
///
/// There is no accounting behind these fields: the driver only stores what
/// userspace writes so systemd can read it back. `UNLIMITED` represents the
/// textual `max` value.
#[derive(Clone, Debug)]
pub(crate) struct Limits {
    pub(crate) memory_max: u64,
    pub(crate) memory_high: u64,
    pub(crate) memory_low: u64,
    pub(crate) memory_min: u64,
    /// Last reset of `memory.peak`; `memory.current` is always zero.
    pub(crate) memory_peak: u64,
    pub(crate) memory_swap_max: u64,
    pub(crate) oom_group: bool,
    pub(crate) pids_max: u64,
    /// Highest number of PIDs ever recorded in this node.
    pub(crate) pids_peak: u64,
    /// Deduplicated PIDs written to this node through `cgroup.procs`.
    pub(crate) pids: Vec<u64>,
    /// Deduplicated thread IDs written through `cgroup.threads`.
    pub(crate) threads: Vec<u64>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_max: UNLIMITED,
            memory_high: UNLIMITED,
            memory_low: 0,
            memory_min: 0,
            memory_peak: 0,
            memory_swap_max: UNLIMITED,
            oom_group: false,
            pids_max: UNLIMITED,
            pids_peak: 0,
            pids: Vec::new(),
            threads: Vec::new(),
        }
    }
}

/// CPU controller state and per-node accounting counters.
#[derive(Clone, Debug)]
pub(crate) struct Cpu {
    /// `cpu.max` quota in microseconds, or `UNLIMITED` for `max`.
    pub(crate) quota_us: u64,
    /// `cpu.max` period in microseconds.
    pub(crate) period_us: u64,
    /// `cpu.weight` in the range 1..=10000.
    pub(crate) weight: u64,
    /// Monotonic total CPU time accumulated for this node, in nanoseconds.
    pub(crate) usage_ns: u64,
    /// Monotonic user CPU time accumulated for this node, in nanoseconds.
    pub(crate) user_ns: u64,
    /// Monotonic system CPU time accumulated for this node, in nanoseconds.
    pub(crate) system_ns: u64,
}

impl Default for Cpu {
    fn default() -> Self {
        Self {
            quota_us: UNLIMITED,
            period_us: DEFAULT_CPU_PERIOD_US,
            weight: DEFAULT_CPU_WEIGHT,
            usage_ns: 0,
            user_ns: 0,
            system_ns: 0,
        }
    }
}

impl Cpu {
    pub(crate) fn add_usage(&mut self, ns: u64) {
        self.usage_ns = self.usage_ns.saturating_add(ns);
    }

    pub(crate) fn add_times(&mut self, usage_ns: u64, user_ns: u64, system_ns: u64) {
        self.usage_ns = self.usage_ns.saturating_add(usage_ns);
        self.user_ns = self.user_ns.saturating_add(user_ns);
        self.system_ns = self.system_ns.saturating_add(system_ns);
    }

    pub(crate) fn times(&self) -> CpuTimes {
        CpuTimes {
            usage_ns: self.usage_ns,
            user_ns: self.user_ns,
            system_ns: self.system_ns,
        }
    }
}

/// One node of the in-memory cgroup tree.
pub(crate) struct DirNode {
    pub(crate) name: String,
    pub(crate) parent: usize,
    pub(crate) children: Vec<usize>,
    /// Enabled `cgroup.subtree_control` controller bits.
    pub(crate) subtree: u8,
    pub(crate) frozen: bool,
    pub(crate) meta: NodeMeta,
    pub(crate) attrs: [NodeMeta; ATTR_META_CAP],
    pub(crate) limits: Limits,
    pub(crate) cpu: Cpu,
}

impl DirNode {
    pub(crate) fn new(name: String, parent: usize, perms: u32) -> Self {
        Self {
            name,
            parent,
            children: Vec::new(),
            subtree: 0,
            frozen: false,
            meta: NodeMeta::dir(perms),
            attrs: [NodeMeta::file(); ATTR_META_CAP],
            limits: Limits::default(),
            cpu: Cpu::default(),
        }
    }

    /// Record the PIDs written to `cgroup.procs`, ignoring duplicates.
    ///
    /// The driver has no process-exit notification; dead PIDs are filtered out
    /// when counters, attributes and `cgroup.events:populated` are read, and
    /// entries disappear with the node.
    pub(crate) fn record_pids(&mut self, pids: &[u64]) {
        for pid in pids {
            if let Err(position) = self.limits.pids.binary_search(pid) {
                self.limits.pids.insert(position, *pid);
            }
        }
        let current = self.pids_current();
        if current > self.limits.pids_peak {
            self.limits.pids_peak = current;
        }
    }

    /// Record the thread IDs written to `cgroup.threads`.
    ///
    /// Threads are tracked separately from processes: they populate the
    /// cgroup for `cgroup.events` but do not change `pids.current`.
    pub(crate) fn record_threads(&mut self, threads: &[u64]) {
        for thread in threads {
            if let Err(position) = self.limits.threads.binary_search(thread) {
                self.limits.threads.insert(position, *thread);
            }
        }
    }

    pub(crate) fn pids_current(&self) -> u64 {
        let live = self
            .limits
            .pids
            .iter()
            .filter(|pid| pid_exists(**pid))
            .count();
        u64::try_from(live).unwrap_or(u64::MAX)
    }

    fn live_threads(&self) -> u64 {
        let live = self
            .limits
            .threads
            .iter()
            .filter(|thread| pid_exists(**thread))
            .count();
        u64::try_from(live).unwrap_or(u64::MAX)
    }

    fn local_tasks(&self) -> u64 {
        self.pids_current().saturating_add(self.live_threads())
    }
}

/// Mutable state shared by every inode of one mounted hierarchy.
pub(crate) struct State {
    pub(crate) nodes: Vec<Option<DirNode>>,
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            nodes: alloc::vec![Some(DirNode::new(String::from("/"), 0, 0o755))],
        }
    }

    pub(crate) fn dir_meta(&self, index: usize) -> NodeMeta {
        self.node(index)
            .map_or_else(|_| NodeMeta::dir(0o755), |node| node.meta)
    }

    /// Effective ownership and mode of attribute `slot` inside directory
    /// `index`; files created without an explicit chown follow the directory
    /// owner.
    pub(crate) fn attr_meta(&self, index: usize, slot: usize) -> NodeMeta {
        let Ok(node) = self.node(index) else {
            return NodeMeta::file();
        };
        let Some(mut meta) = node.attrs.get(slot).copied() else {
            return NodeMeta::file();
        };
        if !meta.owner_set {
            meta.uid = node.meta.uid;
            meta.gid = node.meta.gid;
        }
        meta
    }

    pub(crate) fn set_dir_mode(&mut self, index: usize, mode: u32) -> KernelResult<()> {
        self.node_mut(index)?.meta.perms = mode & 0o7777;
        Ok(())
    }

    pub(crate) fn set_dir_owner(&mut self, index: usize, uid: u32, gid: u32) -> KernelResult<()> {
        let node = self.node_mut(index)?;
        node.meta.uid = uid;
        node.meta.gid = gid;
        Ok(())
    }

    pub(crate) fn set_attr_mode(
        &mut self,
        index: usize,
        slot: usize,
        mode: u32,
    ) -> KernelResult<()> {
        let node = self.node_mut(index)?;
        let Some(meta) = node.attrs.get_mut(slot) else {
            return Err(KernelError::InvalidArgument);
        };
        meta.perms = mode & 0o7777;
        Ok(())
    }

    pub(crate) fn set_attr_owner(
        &mut self,
        index: usize,
        slot: usize,
        uid: u32,
        gid: u32,
    ) -> KernelResult<()> {
        let node = self.node_mut(index)?;
        let Some(meta) = node.attrs.get_mut(slot) else {
            return Err(KernelError::InvalidArgument);
        };
        meta.uid = uid;
        meta.gid = gid;
        meta.owner_set = true;
        Ok(())
    }

    pub(crate) fn node(&self, index: usize) -> KernelResult<&DirNode> {
        self.nodes
            .get(index)
            .and_then(Option::as_ref)
            .ok_or(KernelError::NotFound)
    }

    pub(crate) fn node_mut(&mut self, index: usize) -> KernelResult<&mut DirNode> {
        self.nodes
            .get_mut(index)
            .and_then(Option::as_mut)
            .ok_or(KernelError::NotFound)
    }

    /// Move `pids` to this node, dropping them from every other node.
    ///
    /// A write to `cgroup.procs` migrates processes on Linux; keeping the old
    /// copy would make two cgroups claim the same live PID.
    pub(crate) fn migrate_pids(&mut self, target: usize, pids: &[u64]) {
        for (index, slot) in self.nodes.iter_mut().enumerate() {
            if index == target {
                continue;
            }
            if let Some(node) = slot.as_mut() {
                node.limits.pids.retain(|pid| !pids.contains(pid));
            }
        }
        if let Some(node) = self.nodes.get_mut(target).and_then(Option::as_mut) {
            node.record_pids(pids);
        }
        if let Some(path) = self.path_of(target) {
            for pid in pids {
                notify_pid_cgroup(*pid, &path);
            }
        }
    }

    /// Move thread IDs to this node, dropping them from every other node.
    pub(crate) fn migrate_threads(&mut self, target: usize, threads: &[u64]) {
        for (index, slot) in self.nodes.iter_mut().enumerate() {
            if index == target {
                continue;
            }
            if let Some(node) = slot.as_mut() {
                node.limits
                    .threads
                    .retain(|thread| !threads.contains(thread));
            }
        }
        if let Some(node) = self.nodes.get_mut(target).and_then(Option::as_mut) {
            node.record_threads(threads);
        }
        if let Some(path) = self.path_of(target) {
            for thread in threads {
                notify_pid_cgroup(*thread, &path);
            }
        }
    }

    pub(crate) fn child(&self, index: usize, name: &str) -> Option<usize> {
        let node = self.node(index).ok()?;
        node.children.iter().copied().find(|child| {
            self.nodes
                .get(*child)
                .and_then(Option::as_ref)
                .is_some_and(|entry| entry.name == name)
        })
    }

    /// Path of a node relative to the hierarchy root (`/`, `/a`, `/a/b`).
    pub(crate) fn path_of(&self, index: usize) -> Option<String> {
        let mut parts: Vec<&str> = Vec::new();
        let mut current = index;
        let mut steps = 0usize;
        loop {
            let node = self.node(current).ok()?;
            if current == 0 {
                break;
            }
            parts.push(node.name.as_str());
            current = node.parent;
            steps += 1;
            if steps > self.nodes.len() {
                return None;
            }
        }
        let mut path = String::from("/");
        for (position, part) in parts.iter().rev().enumerate() {
            if position > 0 {
                path.push('/');
            }
            path.push_str(part);
        }
        Some(path)
    }

    pub(crate) fn descendants(&self, index: usize) -> u64 {
        let Ok(node) = self.node(index) else {
            return 0;
        };
        let mut count = 0u64;
        for child in &node.children {
            if self.nodes.get(*child).and_then(Option::as_ref).is_some() {
                count = count
                    .saturating_add(1)
                    .saturating_add(self.descendants(*child));
            }
        }
        count
    }

    /// `cgroup.events:populated` for `index`.
    ///
    /// Non-root nodes follow the kernel contract: 1 when the node or any of
    /// its descendants has recorded PIDs or threads, 0 otherwise. The root
    /// keeps the historical laboratory value 2 because it always anchors the
    /// hierarchy; existing callers and tests rely on that constant.
    pub(crate) fn populated(&self, index: usize) -> u64 {
        if index == 0 {
            2
        } else {
            u64::from(self.is_populated(index))
        }
    }

    pub(crate) fn is_populated(&self, index: usize) -> bool {
        self.subtree_tasks(index) > 0
    }

    /// Populated flags for `index` and every non-root ancestor, leaf first.
    pub(crate) fn populated_snapshot(&self, index: usize) -> Vec<(usize, bool)> {
        let mut snapshot = Vec::new();
        let mut current = index;
        let mut steps = 0usize;
        while current != 0 && steps <= self.nodes.len() {
            let Ok(node) = self.node(current) else {
                break;
            };
            snapshot.push((current, self.is_populated(current)));
            current = node.parent;
            steps += 1;
        }
        snapshot
    }

    /// Events for the nodes whose populated flag differs from `before`.
    pub(crate) fn populated_events(&self, before: &[(usize, bool)]) -> Vec<PendingEvent> {
        let mut events = Vec::new();
        for &(index, was) in before {
            let now = self.is_populated(index);
            if now != was
                && let Some(path) = self.path_of(index)
            {
                events.push(PendingEvent::new(
                    path,
                    dir_ino(index),
                    CgroupEventKind::Populated,
                ));
            }
        }
        events
    }

    fn subtree_tasks(&self, index: usize) -> u64 {
        let Ok(node) = self.node(index) else {
            return 0;
        };
        let mut count = node.local_tasks();
        for child in &node.children {
            if self.nodes.get(*child).and_then(Option::as_ref).is_some() {
                count = count.saturating_add(self.subtree_tasks(*child));
            }
        }
        count
    }
}

/// Render `cpu.stat` from nanosecond counters, truncating to microseconds.
pub(crate) fn format_cpu_stat(times: CpuTimes) -> Vec<u8> {
    format!(
        "usage_usec {}\nuser_usec {}\nsystem_usec {}\n",
        times.usage_ns / 1_000,
        times.user_ns / 1_000,
        times.system_ns / 1_000
    )
    .into_bytes()
}

pub(crate) fn format_cpu_max(quota_us: u64, period_us: u64) -> Vec<u8> {
    if quota_us == UNLIMITED {
        format!("max {period_us}\n").into_bytes()
    } else {
        format!("{quota_us} {period_us}\n").into_bytes()
    }
}

/// Parse `cpu.max`: `max`, `max PERIOD` or `QUOTA PERIOD`.
///
/// A single `max` keeps the stored period. Numeric quotas must be positive
/// and periods must stay inside the Linux CFS bounds [1000, 1000000] us.
pub(crate) fn parse_cpu_max(data: &[u8], current_period_us: u64) -> KernelResult<(u64, u64)> {
    let text = text_of(data)?;
    let mut tokens = text.split_whitespace();
    let first = tokens.next().ok_or(KernelError::InvalidArgument)?;
    let second = tokens.next();
    if tokens.next().is_some() {
        return Err(KernelError::InvalidArgument);
    }
    let Some(period_text) = second else {
        if first == "max" {
            return Ok((UNLIMITED, current_period_us));
        }
        return Err(KernelError::InvalidArgument);
    };
    let quota_us = if first == "max" {
        UNLIMITED
    } else {
        let quota = parse_u64(first)?;
        if quota == 0 {
            return Err(KernelError::InvalidArgument);
        }
        quota
    };
    let period_us = parse_u64(period_text)?;
    if !(CPU_PERIOD_MIN_US..=CPU_PERIOD_MAX_US).contains(&period_us) {
        return Err(KernelError::InvalidArgument);
    }
    Ok((quota_us, period_us))
}

/// Parse `cpu.weight` in the range 1..=10000.
pub(crate) fn parse_cpu_weight(data: &[u8]) -> KernelResult<u64> {
    let weight = parse_u64(text_of(data)?)?;
    if !(CPU_WEIGHT_MIN..=CPU_WEIGHT_MAX).contains(&weight) {
        return Err(KernelError::InvalidArgument);
    }
    Ok(weight)
}

fn parse_u64(text: &str) -> KernelResult<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(KernelError::InvalidArgument);
    }
    text.parse::<u64>()
        .map_err(|_| KernelError::InvalidArgument)
}

fn text_of(data: &[u8]) -> KernelResult<&str> {
    core::str::from_utf8(data)
        .map(str::trim)
        .map_err(|_| KernelError::InvalidArgument)
}

/// Shared core of a mounted cgroup2 filesystem.
pub(crate) struct Inner {
    pub(crate) state: SpinLock<State>,
}

impl Inner {
    pub(crate) fn new() -> Self {
        Self {
            state: SpinLock::new(State::new()),
        }
    }
}
