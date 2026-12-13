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
//! Every directory exports the standard root attributes. `mkdir` and `rmdir`
//! manage the tree, `cgroup.subtree_control` accepts the systemd-style
//! `+controller`/`-controller` tokens, and `cgroup.procs`/`cgroup.threads`
//! validate the written PIDs through hooks installed by the kernel. Attribute
//! files that cannot change fail with `EROFS`; unknown control tokens fail with
//! `EINVAL`. All nodes are owned by `0:0` with mode `0755` (directories) or
//! `0644` (files).

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::vfs::{DirEntry, FileSystem, FileType, Inode, InodeRef, S_IFDIR, S_IFREG};

/// Inode number of the root cgroup directory.
const ROOT_INO: u64 = 1;
/// Base of the synthetic attribute inode range.
const ATTR_INO_BASE: u64 = 1 << 20;
/// Inode numbers reserved per cgroup directory for its attributes.
const ATTR_INO_STRIDE: u64 = 32;
/// Directory mode: owner/group/other read and execute.
const DIR_MODE: u32 = S_IFDIR | 0o755;
/// Attribute file mode: owner write, everyone read.
const FILE_MODE: u32 = S_IFREG | 0o644;

/// Controllers advertised by `cgroup.controllers`.
pub const CONTROLLERS: [&str; 5] = ["cpuset", "cpu", "io", "memory", "pids"];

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

fn current_pid() -> u64 {
    (*CURRENT_PID_HOOK.lock()).map_or(0, |hook| hook())
}

fn pid_exists(pid: u64) -> bool {
    (*PID_EXISTS_HOOK.lock()).is_none_or(|hook| hook(pid))
}

/// Controller bit used by `cgroup.subtree_control`.
fn controller_bit(name: &str) -> Option<u8> {
    CONTROLLERS
        .iter()
        .position(|controller| *controller == name)
        .map(|index| 1 << index)
}

/// One node of the in-memory cgroup tree.
struct DirNode {
    name: String,
    parent: usize,
    children: Vec<usize>,
    /// Enabled `cgroup.subtree_control` controller bits.
    subtree: u8,
    frozen: bool,
}

impl DirNode {
    fn new(name: String, parent: usize) -> Self {
        Self {
            name,
            parent,
            children: Vec::new(),
            subtree: 0,
            frozen: false,
        }
    }
}

/// Mutable state shared by every inode of one mounted hierarchy.
struct State {
    nodes: Vec<Option<DirNode>>,
}

impl State {
    fn new() -> Self {
        Self {
            nodes: alloc::vec![Some(DirNode::new(String::from("/"), 0))],
        }
    }

    fn node(&self, index: usize) -> KernelResult<&DirNode> {
        self.nodes
            .get(index)
            .and_then(Option::as_ref)
            .ok_or(KernelError::NotFound)
    }

    fn child(&self, index: usize, name: &str) -> Option<usize> {
        let node = self.node(index).ok()?;
        node.children.iter().copied().find(|child| {
            self.nodes
                .get(*child)
                .and_then(Option::as_ref)
                .is_some_and(|entry| entry.name == name)
        })
    }

    fn descendants(&self, index: usize) -> u64 {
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
}

/// Shared core of a mounted cgroup2 filesystem.
struct Inner {
    state: SpinLock<State>,
}

/// The directory tree is in memory and per mount; each `mount` starts empty.
impl Inner {
    fn new() -> Self {
        Self {
            state: SpinLock::new(State::new()),
        }
    }
}

/// One standard cgroup2 attribute file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attr {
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
}

impl Attr {
    const ALL: [Self; 12] = [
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
    ];

    fn from_name(name: &str) -> Option<Self> {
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
            _ => None,
        }
    }

    fn name(self) -> &'static str {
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
        }
    }

    fn index(self) -> u64 {
        match self {
            Self::Controllers => 0,
            Self::SubtreeControl => 1,
            Self::Procs => 2,
            Self::Threads => 3,
            Self::Events => 4,
            Self::Kind => 5,
            Self::MaxDepth => 6,
            Self::MaxDescendants => 7,
            Self::Stat => 8,
            Self::Kill => 9,
            Self::Freeze => 10,
            Self::Pressure => 11,
        }
    }

    /// Attribute payload for `dir`; `pid` is the current process ID.
    fn content(self, state: &State, dir: usize, pid: u64) -> Vec<u8> {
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
                format!("populated 2\nfrozen {}\n", u8::from(frozen)).into_bytes()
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
        }
    }

    /// Apply a userspace write to this attribute.
    fn write(self, state: &mut State, dir: usize, data: &[u8]) -> KernelResult<()> {
        match self {
            // Controllers are fixed; accepting the write keeps tools that
            // probe the interface working.
            Self::Controllers => Ok(()),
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
                Ok(())
            }
            Self::Procs | Self::Threads => {
                let text = text_of(data)?;
                for token in text.split_whitespace() {
                    let pid = token
                        .parse::<u64>()
                        .map_err(|_| KernelError::InvalidArgument)?;
                    if pid == 0 || !pid_exists(pid) {
                        return Err(KernelError::InvalidArgument);
                    }
                }
                Ok(())
            }
            Self::Freeze => {
                let frozen = match text_of(data)? {
                    "0" => false,
                    "1" => true,
                    _ => return Err(KernelError::InvalidArgument),
                };
                if let Some(node) = state.nodes.get_mut(dir).and_then(Option::as_mut) {
                    node.frozen = frozen;
                }
                Ok(())
            }
            Self::Kill => match text_of(data)? {
                "1" => Ok(()),
                _ => Err(KernelError::InvalidArgument),
            },
            Self::MaxDepth | Self::MaxDescendants => {
                let text = text_of(data)?;
                if text == "max"
                    || (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
                {
                    Ok(())
                } else {
                    Err(KernelError::InvalidArgument)
                }
            }
            Self::Events | Self::Kind | Self::Stat | Self::Pressure => {
                Err(KernelError::Abi(Errno::EROFS))
            }
        }
    }
}

fn text_of(data: &[u8]) -> KernelResult<&str> {
    core::str::from_utf8(data)
        .map(str::trim)
        .map_err(|_| KernelError::InvalidArgument)
}

fn dir_ino(index: usize) -> u64 {
    index as u64 + ROOT_INO
}

fn attr_ino(index: usize, attr: Attr) -> u64 {
    ATTR_INO_BASE + index as u64 * ATTR_INO_STRIDE + attr.index()
}

fn entry(name: &str, ino: u64, file_type: FileType) -> DirEntry {
    DirEntry::new(String::from(name), Ino::new(ino), file_type)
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

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 255
        && !name.contains('/')
        && !name.as_bytes().contains(&0)
}

/// Unified cgroup v2 hierarchy driver.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cgroup2Fs;

impl Cgroup2Fs {
    pub const fn new() -> Self {
        Self
    }
}

impl FileSystem for Cgroup2Fs {
    fn name(&self) -> &'static str {
        "cgroup2"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Ok(Arc::new(CgroupDir {
            inner: Arc::new(Inner::new()),
            index: 0,
        }))
    }
}

/// A directory of the virtual cgroup tree.
struct CgroupDir {
    inner: Arc<Inner>,
    index: usize,
}

impl CgroupDir {
    fn wrap(&self, index: usize) -> InodeRef {
        Arc::new(Self {
            inner: Arc::clone(&self.inner),
            index,
        })
    }
}

impl Inode for CgroupDir {
    fn ino(&self) -> Ino {
        Ino::new(dir_ino(self.index))
    }

    fn mode(&self) -> Mode {
        Mode::new(DIR_MODE)
    }

    fn size(&self) -> u64 {
        0
    }

    fn file_type(&self) -> FileType {
        FileType::Dir
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        if name.is_empty() {
            return Err(KernelError::InvalidArgument);
        }
        if name == "." {
            return Ok(self.wrap(self.index));
        }
        let state = self.inner.state.lock();
        state.node(self.index)?;
        if name == ".." {
            let parent = state.node(self.index)?.parent;
            return Ok(self.wrap(parent));
        }
        if let Some(attr) = Attr::from_name(name) {
            return Ok(Arc::new(CgroupAttr {
                inner: Arc::clone(&self.inner),
                dir: self.index,
                attr,
            }));
        }
        let child = state.child(self.index, name).ok_or(KernelError::NotFound)?;
        Ok(self.wrap(child))
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        let state = self.inner.state.lock();
        let node = state.node(self.index)?;
        let mut entries = Vec::with_capacity(2 + Attr::ALL.len() + node.children.len());
        entries.push(entry(".", dir_ino(self.index), FileType::Dir));
        entries.push(entry("..", dir_ino(node.parent), FileType::Dir));
        for attr in Attr::ALL {
            entries.push(entry(
                attr.name(),
                attr_ino(self.index, attr),
                FileType::File,
            ));
        }
        for child in &node.children {
            if let Some(child_node) = state.nodes.get(*child).and_then(Option::as_ref) {
                entries.push(entry(&child_node.name, dir_ino(*child), FileType::Dir));
            }
        }
        Ok(entries)
    }

    fn mkdir(&self, name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        if !valid_name(name) {
            return Err(KernelError::InvalidArgument);
        }
        if Attr::from_name(name).is_some() {
            return Err(KernelError::AlreadyExists);
        }
        let mut state = self.inner.state.lock();
        state.node(self.index)?;
        if state.child(self.index, name).is_some() {
            return Err(KernelError::AlreadyExists);
        }
        let index = state.nodes.len();
        state
            .nodes
            .push(Some(DirNode::new(String::from(name), self.index)));
        if let Some(node) = state.nodes.get_mut(self.index).and_then(Option::as_mut) {
            node.children.push(index);
        }
        drop(state);
        Ok(self.wrap(index))
    }

    fn unlink(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn rmdir(&self, name: &str) -> KernelResult<()> {
        if name.is_empty() {
            return Err(KernelError::InvalidArgument);
        }
        if Attr::from_name(name).is_some() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        let mut state = self.inner.state.lock();
        let child = state.child(self.index, name).ok_or(KernelError::NotFound)?;
        let node = state.node(child)?;
        if !node.children.is_empty() {
            return Err(KernelError::Abi(Errno::ENOTEMPTY));
        }
        if let Some(parent) = state.nodes.get_mut(self.index).and_then(Option::as_mut) {
            parent.children.retain(|index| *index != child);
        }
        if let Some(slot) = state.nodes.get_mut(child) {
            *slot = None;
        }
        Ok(())
    }

    fn read(&self, _offset: u64, _buf: &mut [u8]) -> KernelResult<usize> {
        Err(KernelError::Abi(Errno::EISDIR))
    }

    fn write(&self, _offset: u64, _data: &[u8]) -> KernelResult<usize> {
        Err(KernelError::Abi(Errno::EISDIR))
    }

    fn create(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn mknod(&self, _name: &str, _mode: Mode, _dev: u64) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn symlink(&self, _name: &str, _target: &str) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn hard_link(&self, _name: &str, _target: &InodeRef) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn take_child(&self, _name: &str) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn put_child(&self, _name: &str, _inode: InodeRef) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn set_mode(&self, _mode: Mode) -> KernelResult<()> {
        // systemd normalizes the mode of the cgroup root and its slices after
        // creating them; cgroupfs accepts the call even though the synthetic
        // tree does not store per-directory modes.
        Ok(())
    }

    fn set_owner(&self, _uid: u32, _gid: u32) -> KernelResult<()> {
        // Same for ownership: every node is owned by 0:0, but the delegation
        // path expects chown(2) to succeed.
        Ok(())
    }

    fn set_times(&self, _atime: Option<Timespec>, _mtime: Option<Timespec>) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn truncate(&self, _size: u64) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }
}

/// A standard attribute file inside one cgroup directory.
struct CgroupAttr {
    inner: Arc<Inner>,
    dir: usize,
    attr: Attr,
}

impl Inode for CgroupAttr {
    fn ino(&self) -> Ino {
        Ino::new(attr_ino(self.dir, self.attr))
    }

    fn mode(&self) -> Mode {
        Mode::new(FILE_MODE)
    }

    fn size(&self) -> u64 {
        let pid = self.current_pid();
        let state = self.inner.state.lock();
        self.attr.content(&state, self.dir, pid).len() as u64
    }

    fn file_type(&self) -> FileType {
        FileType::File
    }

    fn lookup(&self, _name: &str) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::ENOTDIR))
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        Err(KernelError::Abi(Errno::ENOTDIR))
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        let pid = self.current_pid();
        let state = self.inner.state.lock();
        let data = self.attr.content(&state, self.dir, pid);
        Ok(copy_out(&data, offset, buf))
    }

    fn write(&self, _offset: u64, data: &[u8]) -> KernelResult<usize> {
        let mut state = self.inner.state.lock();
        self.attr.write(&mut state, self.dir, data)?;
        Ok(data.len())
    }

    fn create(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn mkdir(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::ENOTDIR))
    }

    fn unlink(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn rmdir(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::ENOTDIR))
    }

    fn set_mode(&self, _mode: Mode) -> KernelResult<()> {
        Ok(())
    }

    fn set_owner(&self, _uid: u32, _gid: u32) -> KernelResult<()> {
        Ok(())
    }

    fn set_times(&self, _atime: Option<Timespec>, _mtime: Option<Timespec>) -> KernelResult<()> {
        Ok(())
    }

    fn truncate(&self, _size: u64) -> KernelResult<()> {
        // Control files are not regular data files; systemd opens them with
        // O_TRUNC, which kernfs accepts and ignores.
        Ok(())
    }
}

impl CgroupAttr {
    fn current_pid(&self) -> u64 {
        match self.attr {
            Attr::Procs | Attr::Threads => current_pid(),
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests;
