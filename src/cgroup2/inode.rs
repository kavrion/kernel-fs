//! VFS inodes and mount entry point of the cgroup v2 hierarchy.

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
use super::hooks::current_pid;
use super::state::Inner;

/// Inode number of the root cgroup directory.
pub(crate) const ROOT_INO: u64 = 1;
/// Base of the synthetic attribute inode range.
const ATTR_INO_BASE: u64 = 1 << 20;
/// Inode numbers reserved per cgroup directory for its attributes.
const ATTR_INO_STRIDE: u64 = 32;
/// Directory mode: owner/group/other read and execute.
pub(crate) const DIR_MODE: u32 = S_IFDIR | 0o755;
/// Attribute file mode: owner write, everyone read.
pub(crate) const FILE_MODE: u32 = S_IFREG | 0o644;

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
        state.nodes.push(Some(super::state::DirNode::new(
            String::from(name),
            self.index,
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
