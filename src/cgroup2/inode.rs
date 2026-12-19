//! VFS inodes, mount entry points and accounting handles of the cgroup v2
//! hierarchy.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::vfs::{DirEntry, FileSystem, FileType, Inode, InodeRef, S_IFDIR, S_IFREG};

use super::attr::Attr;
use super::hooks::{
    CgroupEventKind, CpuTimes, PendingEvent, cpu_stat_from_hook, emit_events, pid_exists,
};
use super::state::{DirNode, Inner, dir_ino, format_cpu_stat};

/// Base of the synthetic attribute inode range.
const ATTR_INO_BASE: u64 = 1 << 20;
/// Inode numbers reserved per cgroup directory for its attributes.
const ATTR_INO_STRIDE: u64 = 32;
/// Directory mode used by the tests as the default permissions.
#[cfg(test)]
pub(crate) const DIR_MODE: u32 = S_IFDIR | 0o755;
/// Attribute file mode used by the tests as the default permissions.
#[cfg(test)]
pub(crate) const FILE_MODE: u32 = S_IFREG | 0o644;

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

fn root_dir(inner: Arc<Inner>) -> InodeRef {
    Arc::new(CgroupDir { inner, index: 0 })
}

/// Unified cgroup v2 hierarchy driver.
///
/// Every `mount` creates an independent in-memory tree. The kernel can use
/// [`Cgroup2Mount`] instead when it also needs a [`CgroupHandle`] to update
/// CPU accounting on the mounted hierarchy.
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
        Ok(root_dir(Arc::new(Inner::new())))
    }
}

/// Mountable cgroup v2 hierarchy with a stable state handle.
///
/// Unlike [`Cgroup2Fs`], one `Cgroup2Mount` owns a single in-memory hierarchy:
/// `mount` and the handles returned by [`Cgroup2Mount::root`] share the same
/// tree. The kernel scheduler can keep the root handle and call
/// [`CgroupHandle::add_cpu_usage`] or use path lookup to update per-cgroup
/// counters that `cpu.stat` reports.
pub struct Cgroup2Mount {
    inner: Arc<Inner>,
}

impl Cgroup2Mount {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner::new()),
        }
    }

    /// Root handle of this hierarchy (`/`).
    pub fn root(&self) -> CgroupHandle {
        CgroupHandle {
            inner: Arc::clone(&self.inner),
            index: 0,
        }
    }

    /// Resolve a path relative to the hierarchy root.
    pub fn handle(&self, path: &str) -> KernelResult<CgroupHandle> {
        self.root().lookup(path)
    }
}

impl Default for Cgroup2Mount {
    fn default() -> Self {
        Self::new()
    }
}

impl FileSystem for Cgroup2Mount {
    fn name(&self) -> &'static str {
        "cgroup2"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Ok(root_dir(Arc::clone(&self.inner)))
    }
}

/// Handle to one cgroup directory for accounting updates and path lookup.
///
/// Handles are independent of VFS inode lifetimes: after the directory is
/// removed with `rmdir`, operations that touch the node return
/// `KernelError::NotFound`.
#[derive(Clone)]
pub struct CgroupHandle {
    inner: Arc<Inner>,
    index: usize,
}

impl CgroupHandle {
    /// Synthetic directory inode, equal to `Inode::ino` of the directory.
    pub fn ino(&self) -> u64 {
        dir_ino(self.index)
    }

    /// Current absolute path relative to the hierarchy root.
    pub fn path(&self) -> KernelResult<String> {
        let state = self.inner.state.lock();
        state.path_of(self.index).ok_or(KernelError::NotFound)
    }

    /// Resolve a cgroup path (for example `/system.slice/app.scope`) below or
    /// relative to this handle. Empty paths, `.` and `/` select the handle.
    pub fn lookup(&self, path: &str) -> KernelResult<Self> {
        let mut handle = self.clone();
        {
            let state = self.inner.state.lock();
            state.node(handle.index)?;
        }
        for component in path.split('/') {
            if component.is_empty() || component == "." {
                continue;
            }
            if component == ".." || !valid_name(component) {
                return Err(KernelError::InvalidArgument);
            }
            let state = self.inner.state.lock();
            state.node(handle.index)?;
            handle.index = state
                .child(handle.index, component)
                .ok_or(KernelError::NotFound)?;
        }
        Ok(handle)
    }

    /// Return the stored per-node CPU counters without applying any hook.
    pub fn cpu_times(&self) -> KernelResult<CpuTimes> {
        let state = self.inner.state.lock();
        Ok(state.node(self.index)?.cpu.times())
    }

    /// Add `ns` nanoseconds to this node's total CPU usage counter.
    ///
    /// The counters are monotonic and saturate at `u64::MAX`; there is no
    /// reset interface. The update is visible to `cpu.stat` unless a CPU stat
    /// hook overrides it for that read.
    pub fn add_cpu_usage(&self, ns: u64) -> KernelResult<()> {
        let mut state = self.inner.state.lock();
        state.node_mut(self.index)?.cpu.add_usage(ns);
        Ok(())
    }

    /// Add CPU time in nanoseconds to the total, user and system counters.
    pub fn add_cpu_time(&self, usage_ns: u64, user_ns: u64, system_ns: u64) -> KernelResult<()> {
        let mut state = self.inner.state.lock();
        state
            .node_mut(self.index)?
            .cpu
            .add_times(usage_ns, user_ns, system_ns);
        Ok(())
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
        let state = self.inner.state.lock();
        Mode::new(S_IFDIR | state.dir_meta(self.index).perms)
    }

    fn uid(&self) -> u32 {
        let state = self.inner.state.lock();
        state.dir_meta(self.index).uid
    }

    fn gid(&self) -> u32 {
        let state = self.inner.state.lock();
        state.dir_meta(self.index).gid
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

    fn mkdir(&self, name: &str, mode: Mode) -> KernelResult<InodeRef> {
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
        state.nodes.push(Some(DirNode::new(
            String::from(name),
            self.index,
            mode.get() & 0o7777,
        )));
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
        // Phase 1: detach the directory from its parent and snapshot the
        // populated flags that the removal can change. The node slot itself
        // stays alive until the Removed notification has run.
        let (child_index, removed_path, removed_ino, populated_events) = {
            let mut state = self.inner.state.lock();
            let child = state.child(self.index, name).ok_or(KernelError::NotFound)?;
            if !state.node(child)?.children.is_empty() {
                return Err(KernelError::Abi(Errno::ENOTEMPTY));
            }
            let removed_path = state.path_of(child).ok_or(KernelError::NotFound)?;
            let removed_ino = dir_ino(child);
            let before = state.populated_snapshot(self.index);
            if let Some(parent) = state.nodes.get_mut(self.index).and_then(Option::as_mut) {
                parent.children.retain(|index| *index != child);
            }
            let populated_events = state.populated_events(&before);
            (child, removed_path, removed_ino, populated_events)
        };
        // Phase 2: notify DELETE_SELF outside the tree lock while the node
        // state is still retained.
        let removed = PendingEvent::new(removed_path, removed_ino, CgroupEventKind::Removed);
        emit_events(core::slice::from_ref(&removed));
        // Phase 3: drop the node state, then report parent populated changes.
        {
            let mut state = self.inner.state.lock();
            if let Some(slot) = state.nodes.get_mut(child_index) {
                *slot = None;
            }
        }
        emit_events(&populated_events);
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

    fn set_mode(&self, mode: Mode) -> KernelResult<()> {
        let mut state = self.inner.state.lock();
        state.set_dir_mode(self.index, mode.get())
    }

    fn set_owner(&self, uid: u32, gid: u32) -> KernelResult<()> {
        let mut state = self.inner.state.lock();
        state.set_dir_owner(self.index, uid, gid)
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

impl CgroupAttr {
    /// Build the current attribute payload.
    ///
    /// `cgroup.procs` and `cgroup.threads` list the PIDs recorded in this
    /// node, filtering entries whose process already exited. `cpu.stat`
    /// resolves the optional kernel provider without holding the tree lock,
    /// so the hook may read the hierarchy or call back into it.
    fn content(&self) -> Vec<u8> {
        if matches!(self.attr, Attr::Procs | Attr::Threads) {
            let recorded = {
                let state = self.inner.state.lock();
                let Ok(node) = state.node(self.dir) else {
                    return Vec::new();
                };
                if self.attr == Attr::Procs {
                    node.limits.pids.clone()
                } else {
                    node.limits.threads.clone()
                }
            };
            let mut text = String::new();
            for pid in recorded {
                if pid_exists(pid) {
                    text.push_str(&alloc::format!("{pid}\n"));
                }
            }
            return text.into_bytes();
        }
        if self.attr != Attr::CpuStat {
            let state = self.inner.state.lock();
            return self.attr.content(&state, self.dir);
        }
        let (path, stored) = {
            let state = self.inner.state.lock();
            let stored = state
                .node(self.dir)
                .map_or_else(|_| CpuTimes::default(), |node| node.cpu.times());
            (state.path_of(self.dir), stored)
        };
        let times = match path {
            Some(path) => cpu_stat_from_hook(&path, dir_ino(self.dir)).unwrap_or(stored),
            None => stored,
        };
        format_cpu_stat(times)
    }
}

impl Inode for CgroupAttr {
    fn ino(&self) -> Ino {
        Ino::new(attr_ino(self.dir, self.attr))
    }

    fn mode(&self) -> Mode {
        let state = self.inner.state.lock();
        Mode::new(S_IFREG | state.attr_meta(self.dir, self.attr.index() as usize).perms)
    }

    fn uid(&self) -> u32 {
        let state = self.inner.state.lock();
        state.attr_meta(self.dir, self.attr.index() as usize).uid
    }

    fn gid(&self) -> u32 {
        let state = self.inner.state.lock();
        state.attr_meta(self.dir, self.attr.index() as usize).gid
    }

    fn size(&self) -> u64 {
        self.content().len() as u64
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
        let data = self.content();
        Ok(copy_out(&data, offset, buf))
    }

    fn write(&self, _offset: u64, data: &[u8]) -> KernelResult<usize> {
        let events = {
            let mut state = self.inner.state.lock();
            self.attr.write(&mut state, self.dir, data)?
        };
        // Event hooks run after the tree lock is released; they may reenter
        // the hierarchy or replace the hook itself.
        emit_events(&events);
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

    fn set_mode(&self, mode: Mode) -> KernelResult<()> {
        let mut state = self.inner.state.lock();
        state.set_attr_mode(self.dir, self.attr.index() as usize, mode.get())
    }

    fn set_owner(&self, uid: u32, gid: u32) -> KernelResult<()> {
        let mut state = self.inner.state.lock();
        state.set_attr_owner(self.dir, self.attr.index() as usize, uid, gid)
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
