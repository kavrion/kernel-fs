use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::path;
use crate::vfs::{CacheId, DirEntry, FileType, Inode, InodeRef, S_IFIFO, S_IFMT, S_IFREG};

use super::proto::*;

/// One 9P inode identified by its path below the mount root.
pub struct NinePInode {
    state: Arc<NinePState>,
    path: String,
    qid: Qid,
    meta: SpinLock<Meta>,
}

/// Mutable metadata reported by `Tgetattr` and updated by `Tsetattr`.
#[derive(Clone, Copy)]
struct Meta {
    mode: Mode,
    size: u64,
    uid: u32,
    gid: u32,
    nlink: u32,
    atime: Timespec,
    mtime: Timespec,
    ctime: Timespec,
}

impl Meta {
    fn from_attr(attr: &Attr) -> Self {
        Self {
            mode: Mode::new(attr.mode),
            size: attr.size,
            uid: attr.uid,
            gid: attr.gid,
            nlink: attr.nlink,
            atime: attr.atime,
            mtime: attr.mtime,
            ctime: attr.ctime,
        }
    }
}

impl NinePInode {
    /// Qid returned by the attach or getattr that produced this inode.
    pub fn qid(&self) -> Qid {
        self.qid
    }

    /// Relative path below the mount root (empty for the root).
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Filesystem instance identifier shared with [`NinePFs`].
    pub fn fs_id(&self) -> u64 {
        self.state.fs_id()
    }

    pub(super) fn new(state: &Arc<NinePState>, path: String, attr: Attr) -> Self {
        Self {
            state: Arc::clone(state),
            path,
            qid: attr.qid,
            meta: SpinLock::new(Meta::from_attr(&attr)),
        }
    }

    fn readlink(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let target = self.state.readlink(&self.path)?;
        let bytes = target.as_bytes();
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(bytes.len());
        let count = core::cmp::min(buf.len(), bytes.len() - start);
        let dst = buf.get_mut(..count).ok_or(KernelError::Corrupted)?;
        dst.copy_from_slice(&bytes[start..start + count]);
        Ok(count)
    }
}

impl Inode for NinePInode {
    fn ino(&self) -> Ino {
        Ino::new(self.qid.path)
    }

    fn mode(&self) -> Mode {
        self.meta.lock().mode
    }

    fn size(&self) -> u64 {
        self.meta.lock().size
    }

    fn file_type(&self) -> FileType {
        FileType::from_mode(self.mode())
    }

    fn uid(&self) -> u32 {
        self.meta.lock().uid
    }

    fn gid(&self) -> u32 {
        self.meta.lock().gid
    }

    fn nlink(&self) -> u32 {
        self.meta.lock().nlink
    }

    fn atime(&self) -> Timespec {
        self.meta.lock().atime
    }

    fn mtime(&self) -> Timespec {
        self.meta.lock().mtime
    }

    fn ctime(&self) -> Timespec {
        self.meta.lock().ctime
    }

    fn cache_id(&self) -> Option<CacheId> {
        None
    }

    fn filesystem_id(&self) -> Option<u64> {
        Some(self.state.fs_id())
    }

    fn relative_path(&self) -> Option<&str> {
        Some(&self.path)
    }

    fn cache_sharable(&self) -> bool {
        false
    }

    fn sync(&self) -> KernelResult<()> {
        self.state.fsync(ROOT_FID, 0)
    }

    fn statfs(&self) -> KernelResult<crate::vfs::StatFs> {
        self.state.statfs()
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        if !self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        path::validate_name(name)?;
        let child = join_path(&self.path, name);
        let attr = self.state.walk_attr(&child)?;
        Ok(Arc::new(Self::new(&self.state, child, attr)))
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        if !self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        let fid = self.state.walk_path(&self.path)?;
        self.state.open(fid.fid(), O_RDONLY)?;
        let max = self.state.max_read();
        let mut offset = 0u64;
        let mut entries = Vec::new();
        loop {
            let data = self.state.readdir_chunk(fid.fid(), offset, max)?;
            if data.is_empty() {
                break;
            }
            let Some(next) = parse_dirents(&data, &mut entries)? else {
                break;
            };
            if next == offset {
                return Err(KernelError::Corrupted);
            }
            offset = next;
        }
        Ok(entries)
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        let kind = self.file_type();
        if kind.is_dir() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        if kind == FileType::Symlink {
            return self.readlink(offset, buf);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let fid = self.state.walk_path(&self.path)?;
        self.state.open(fid.fid(), O_RDONLY)?;
        let max = self.state.max_read() as usize;
        let mut total = 0usize;
        while total < buf.len() {
            let off = offset
                .checked_add(total as u64)
                .ok_or(KernelError::Abi(Errno::EOVERFLOW))?;
            let want = core::cmp::min(buf.len() - total, max);
            let data = self.state.read_chunk(fid.fid(), off, want as u32)?;
            if data.is_empty() {
                break;
            }
            let dst = buf
                .get_mut(total..total + data.len())
                .ok_or(KernelError::Corrupted)?;
            dst.copy_from_slice(&data);
            total += data.len();
        }
        Ok(total)
    }

    fn write(&self, offset: u64, data: &[u8]) -> KernelResult<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        match self.file_type() {
            FileType::Dir => return Err(KernelError::Abi(Errno::EISDIR)),
            FileType::Symlink => return Err(KernelError::Abi(Errno::EINVAL)),
            _ => {}
        }
        let fid = self.state.walk_path(&self.path)?;
        self.state.open(fid.fid(), O_WRONLY)?;
        let max = self.state.max_write() as usize;
        let mut total = 0usize;
        while total < data.len() {
            let off = offset
                .checked_add(total as u64)
                .ok_or(KernelError::Abi(Errno::EOVERFLOW))?;
            let end = core::cmp::min(total.saturating_add(max), data.len());
            let written = self.state.write_chunk(fid.fid(), off, &data[total..end])? as usize;
            if written == 0 {
                break;
            }
            total += written;
        }
        if total > 0 {
            let end = offset
                .checked_add(total as u64)
                .ok_or(KernelError::Abi(Errno::EOVERFLOW))?;
            let mut meta = self.meta.lock();
            if end > meta.size {
                meta.size = end;
            }
        }
        Ok(total)
    }

    fn truncate(&self, size: u64) -> KernelResult<()> {
        if self.file_type() != FileType::File {
            return Err(KernelError::Abi(Errno::EINVAL));
        }
        self.state.setattr(
            &self.path,
            SETATTR_SIZE,
            0,
            0,
            0,
            size,
            Timespec::ZERO,
            Timespec::ZERO,
        )?;
        self.meta.lock().size = size;
        Ok(())
    }

    fn create(&self, name: &str, mode: Mode) -> KernelResult<InodeRef> {
        if !self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        path::validate_name(name)?;
        let child = join_path(&self.path, name);
        let mode = FileType::File.to_mode() | (mode.get() & 0o7777);
        let attr = self
            .state
            .lcreate(&self.path, name, O_WRONLY | O_CREAT, mode, 0)?;
        Ok(Arc::new(Self::new(&self.state, child, attr)))
    }

    fn mkdir(&self, name: &str, mode: Mode) -> KernelResult<InodeRef> {
        if !self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        path::validate_name(name)?;
        let child = join_path(&self.path, name);
        let mode = FileType::Dir.to_mode() | (mode.get() & 0o7777);
        let attr = self.state.mkdir(&self.path, name, mode, 0)?;
        Ok(Arc::new(Self::new(&self.state, child, attr)))
    }

    fn mknod(&self, name: &str, mode: Mode, _dev: u64) -> KernelResult<InodeRef> {
        if !self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        if !matches!(mode.get() & S_IFMT, S_IFREG | S_IFIFO) {
            return Err(KernelError::Abi(Errno::EOPNOTSUPP));
        }
        path::validate_name(name)?;
        let child = join_path(&self.path, name);
        let attr = self.state.mknod(&self.path, name, mode.get(), 0, 0, 0)?;
        Ok(Arc::new(Self::new(&self.state, child, attr)))
    }

    fn unlink(&self, name: &str) -> KernelResult<()> {
        if !self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        path::validate_name(name)?;
        self.state.unlinkat(&self.path, name, 0)
    }

    fn rmdir(&self, name: &str) -> KernelResult<()> {
        if !self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        path::validate_name(name)?;
        self.state.unlinkat(&self.path, name, AT_REMOVEDIR)
    }

    fn symlink(&self, name: &str, target: &str) -> KernelResult<InodeRef> {
        if !self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        path::validate_name(name)?;
        if target.is_empty() || target.len() > path::MAX_PATH_LEN || target.as_bytes().contains(&0)
        {
            return Err(KernelError::InvalidArgument);
        }
        let child = join_path(&self.path, name);
        let attr = self.state.symlink(&self.path, name, target, 0)?;
        Ok(Arc::new(Self::new(&self.state, child, attr)))
    }

    fn hard_link(&self, name: &str, target: &InodeRef) -> KernelResult<()> {
        if !self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        path::validate_name(name)?;
        let Some(target_path) = target.relative_path() else {
            return Err(KernelError::Abi(Errno::EXDEV));
        };
        if target.filesystem_id() != Some(self.state.fs_id()) {
            return Err(KernelError::Abi(Errno::EXDEV));
        }
        if target.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::EPERM));
        }
        self.state.link(target_path, &self.path, name)
    }

    fn rename(&self, old_name: &str, new_parent: &InodeRef, new_name: &str) -> KernelResult<()> {
        if !self.file_type().is_dir() || !new_parent.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        path::validate_name(old_name)?;
        path::validate_name(new_name)?;
        let Some(new_path) = new_parent.relative_path() else {
            return Err(KernelError::Abi(Errno::EXDEV));
        };
        if new_parent.filesystem_id() != Some(self.state.fs_id()) {
            return Err(KernelError::Abi(Errno::EXDEV));
        }
        self.state
            .renameat(&self.path, old_name, new_path, new_name)
    }

    fn set_mode(&self, mode: Mode) -> KernelResult<()> {
        let current = self.mode();
        let mode = (current.get() & S_IFMT) | (mode.get() & 0o7777);
        self.state.setattr(
            &self.path,
            SETATTR_MODE,
            mode,
            0,
            0,
            0,
            Timespec::ZERO,
            Timespec::ZERO,
        )?;
        self.meta.lock().mode = Mode::new(mode);
        Ok(())
    }

    fn set_owner(&self, uid: u32, gid: u32) -> KernelResult<()> {
        self.state.setattr(
            &self.path,
            SETATTR_UID | SETATTR_GID,
            0,
            uid,
            gid,
            0,
            Timespec::ZERO,
            Timespec::ZERO,
        )?;
        let mut meta = self.meta.lock();
        meta.uid = uid;
        meta.gid = gid;
        Ok(())
    }

    fn set_times(&self, atime: Option<Timespec>, mtime: Option<Timespec>) -> KernelResult<()> {
        let mut valid = 0;
        if atime.is_some() {
            valid |= SETATTR_ATIME | SETATTR_ATIME_SET;
        }
        if mtime.is_some() {
            valid |= SETATTR_MTIME | SETATTR_MTIME_SET;
        }
        let atime_arg = atime.unwrap_or(Timespec::ZERO);
        let mtime_arg = mtime.unwrap_or(Timespec::ZERO);
        self.state
            .setattr(&self.path, valid, 0, 0, 0, 0, atime_arg, mtime_arg)?;
        let mut meta = self.meta.lock();
        if let Some(atime) = atime {
            meta.atime = atime;
        }
        if let Some(mtime) = mtime {
            meta.mtime = mtime;
            meta.ctime = mtime;
        }
        Ok(())
    }

    fn get_xattr(&self, _name: &str) -> KernelResult<Arc<[u8]>> {
        Err(KernelError::NotSupported)
    }

    fn set_xattr(&self, _name: &str, _value: &[u8], _flags: u32) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }

    fn list_xattrs(&self) -> KernelResult<Vec<String>> {
        Err(KernelError::NotSupported)
    }

    fn remove_xattr(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }
}
