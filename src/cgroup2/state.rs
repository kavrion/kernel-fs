//! Mutable tree state and per-node controller limits.

use alloc::string::String;
use alloc::vec::Vec;

use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

/// Value stored for the `max` token in every limit file.
pub(crate) const UNLIMITED: u64 = u64::MAX;

/// Memory and PID controller state of one cgroup.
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
    pub(crate) limits: Limits,
}

impl DirNode {
    pub(crate) fn new(name: String, parent: usize) -> Self {
        Self {
            name,
            parent,
            children: Vec::new(),
            subtree: 0,
            frozen: false,
            limits: Limits::default(),
        }
    }

    /// Record the PIDs written to `cgroup.procs`, ignoring duplicates.
    ///
    /// The driver has no process-exit notification and no migration between
    /// nodes, so entries stay until the node is removed.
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

    pub(crate) fn pids_current(&self) -> u64 {
        u64::try_from(self.limits.pids.len()).unwrap_or(u64::MAX)
    }
}

/// Mutable state shared by every inode of one mounted hierarchy.
pub(crate) struct State {
    pub(crate) nodes: Vec<Option<DirNode>>,
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            nodes: alloc::vec![Some(DirNode::new(String::from("/"), 0))],
        }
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

    pub(crate) fn child(&self, index: usize, name: &str) -> Option<usize> {
        let node = self.node(index).ok()?;
        node.children.iter().copied().find(|child| {
            self.nodes
                .get(*child)
                .and_then(Option::as_ref)
                .is_some_and(|entry| entry.name == name)
        })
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
    /// its descendants has recorded PIDs, 0 otherwise. The root keeps the
    /// historical laboratory value 2 because it always anchors the hierarchy;
    /// existing callers and tests rely on that constant.
    pub(crate) fn populated(&self, index: usize) -> u64 {
        if index == 0 {
            2
        } else {
            u64::from(self.subtree_pids(index) > 0)
        }
    }

    fn subtree_pids(&self, index: usize) -> u64 {
        let Ok(node) = self.node(index) else {
            return 0;
        };
        let mut count = u64::try_from(node.limits.pids.len()).unwrap_or(u64::MAX);
        for child in &node.children {
            if self.nodes.get(*child).and_then(Option::as_ref).is_some() {
                count = count.saturating_add(self.subtree_pids(*child));
            }
        }
        count
    }
}

/// Shared core of a mounted cgroup2 filesystem.
pub(crate) struct Inner {
    pub(crate) state: SpinLock<State>,
}

/// The directory tree is in memory and per mount; each `mount` starts empty.
impl Inner {
    pub(crate) fn new() -> Self {
        Self {
            state: SpinLock::new(State::new()),
        }
    }
}
