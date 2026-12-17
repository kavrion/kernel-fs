//! VFS inode backed by an ext4 inode number and filesystem path.
//!
//! Each handle keeps a shared [`InodeSlot`] from the mount-wide cache, so
//! reads reuse the parsed `ext4_ro::Inode` and every handle of the same inode
//! sees `write`/`truncate` updates to its extents, size and timestamps.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::vfs::{CacheId, DirEntry, FileType, Inode, InodeRef, notify_modified};
use ext4_ro::{CreateOptions, Ext4 as Ext4Reader, FileType as Ext4FileType, MAX_PATH_LEN};

use super::dir_cache::{DirCache, DirLookup};
use super::inode_cache::{self, InodeCache, InodeSlot};
use super::meta::{self, MetaOverrides};
use super::{Ext4Device, map_error, map_write_error};

/// Shared per-mount handles passed to every ext4 inode.
#[derive(Clone)]
pub(super) struct MountContext {
    pub(super) state: Arc<SpinLock<Ext4Reader<Ext4Device>>>,
    pub(super) meta: MetaOverrides,
    pub(super) inodes: InodeCache,
    pub(super) dirs: DirCache,
    pub(super) fs_id: u64,
    pub(super) writable: bool,
}

/// One VFS inode backed by an ext4 inode number and filesystem path.
///
/// `path` is absolute inside the mounted filesystem (`/` is the mount root);
/// it is exactly what the path-based `ext4-ro` mutation API expects, so the
/// adapter never needs to strip a VFS mount prefix.
pub(super) struct Ext4Inode {
    ctx: MountContext,
    path: String,
    ino: u32,
    file_type: FileType,
    slot: Arc<InodeSlot>,
}

impl Ext4Inode {
    pub(super) fn from_inode(ctx: MountContext, path: String, inode: &ext4_ro::Inode) -> Self {
        let file_type = inode
            .file_type()
            .map(map_file_type)
            .unwrap_or(FileType::Unknown);
        let slot = inode_cache::acquire(&ctx.inodes, inode);
        Self {
            ctx,
            path,
            ino: inode.ino,
            file_type,
            slot,
        }
    }

    fn from_slot(ctx: MountContext, path: String, slot: Arc<InodeSlot>) -> Self {
        let file_type = FileType::from_mode(Mode::new(slot.mode()));
        let ino = slot.ino();
        Self {
            ctx,
            path,
            ino,
            file_type,
            slot,
        }
    }

    /// Build a VFS inode for a child created or looked up in this directory.
    pub(super) fn child(&self, path: String, inode: &ext4_ro::Inode) -> InodeRef {
        Arc::new(Self::from_inode(self.ctx.clone(), path, inode))
    }

    fn child_slot(&self, path: String, slot: Arc<InodeSlot>) -> InodeRef {
        Arc::new(Self::from_slot(self.ctx.clone(), path, slot))
    }

    fn require_writable(&self) -> KernelResult<()> {
        if self.ctx.writable {
            Ok(())
        } else {
            Err(KernelError::Abi(Errno::EROFS))
        }
    }

    fn modified(&self) {
        notify_modified((self.ctx.fs_id, u64::from(self.ino)));
    }
}

impl Drop for Ext4Inode {
    fn drop(&mut self) {
        inode_cache::release(&self.ctx.inodes, self.ino, &self.slot);
    }
}

impl Inode for Ext4Inode {
    fn ino(&self) -> Ino {
        Ino::new(u64::from(self.ino))
    }

    fn mode(&self) -> Mode {
        Mode::new(meta::effective_mode(
            &self.ctx.meta,
            self.ino,
            self.slot.mode(),
        ))
    }

    fn uid(&self) -> u32 {
        meta::effective_uid(&self.ctx.meta, self.ino, self.slot.uid())
    }

    fn gid(&self) -> u32 {
        meta::effective_gid(&self.ctx.meta, self.ino, self.slot.gid())
    }

    fn atime(&self) -> Timespec {
        let base = Timespec::new(i64::from(self.slot.atime()), 0);
        meta::effective_atime(&self.ctx.meta, self.ino, base)
    }

    fn mtime(&self) -> Timespec {
        let base = Timespec::new(i64::from(self.slot.mtime()), 0);
        meta::effective_mtime(&self.ctx.meta, self.ino, base)
    }

    fn ctime(&self) -> Timespec {
        Timespec::new(i64::from(self.slot.ctime()), 0)
    }

    fn size(&self) -> u64 {
        self.slot.size()
    }

    fn file_type(&self) -> FileType {
        self.file_type
    }

    fn cache_id(&self) -> Option<CacheId> {
        Some((self.ctx.fs_id, u64::from(self.ino)))
    }

    fn cache_sharable(&self) -> bool {
        // A writable mount must keep private copies until mappings can be
        // invalidated atomically; read-only mounts stay shareable.
        !self.ctx.writable
    }

    fn relative_path(&self) -> Option<&str> {
        Some(&self.path)
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        let path = child_path(&self.path, name);
        match self.ctx.dirs.lookup(self.ino, name) {
            Some(DirLookup::Hit(slot)) => return Ok(self.child_slot(path, slot)),
            Some(DirLookup::Absent) => return Err(KernelError::NotFound),
            None => {}
        }
        let parsed = {
            let mut filesystem = self.ctx.state.lock();
            let entries = filesystem.readdir_inode(self.ino).map_err(map_error)?;
            let mut parsed = Vec::new();
            parsed
                .try_reserve(entries.len())
                .map_err(|_| KernelError::NoMemory)?;
            for entry in entries {
                let name = entry.name_str().map_err(|_| KernelError::Corrupted)?;
                let inode = filesystem.inode(entry.inode).map_err(map_error)?;
                parsed.push((String::from(name), inode));
            }
            parsed
        };
        let mut cached = BTreeMap::new();
        for (name, inode) in parsed {
            let slot = inode_cache::acquire(&self.ctx.inodes, &inode);
            cached.insert(name, slot);
        }
        let found = cached.get(name).cloned();
        self.ctx.dirs.insert(self.ino, cached);
        match found {
            Some(slot) => Ok(self.child_slot(path, slot)),
            None => Err(KernelError::NotFound),
        }
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        let entries = self
            .ctx
            .state
            .lock()
            .readdir(&self.path)
            .map_err(map_error)?;
        let mut output = Vec::new();
        output
            .try_reserve(entries.len())
            .map_err(|_| KernelError::NoMemory)?;
        for entry in entries {
            let name = entry.name_str().map_err(|_| KernelError::Corrupted)?;
            output.push(DirEntry::new(
                String::from(name),
                Ino::new(u64::from(entry.inode)),
                map_file_type(entry.file_type),
            ));
        }
        Ok(output)
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        let mut filesystem = self.ctx.state.lock();
        if self.file_type == FileType::Symlink {
            let target = filesystem.readlink(&self.path).map_err(map_error)?;
            return copy_range(&target, offset, buf);
        }
        let inode = self.slot.snapshot();
        filesystem.read_at(&inode, offset, buf).map_err(map_error)
    }

    fn write(&self, offset: u64, data: &[u8]) -> KernelResult<usize> {
        self.require_writable()?;
        if data.is_empty() {
            return Ok(0);
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(KernelError::InvalidArgument)?;
        let time = now_seconds();
        let mut filesystem = self.ctx.state.lock();
        let inode = self.slot.snapshot();
        if !inode.is_regular() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        let old_size = inode.size;
        let new_len = usize::try_from(old_size.max(end)).map_err(|_| KernelError::NoMemory)?;
        let mut contents = Vec::new();
        contents
            .try_reserve_exact(new_len)
            .map_err(|_| KernelError::NoMemory)?;
        contents.resize(new_len, 0);
        if old_size > 0 {
            let old_len = usize::try_from(old_size).map_err(|_| KernelError::NoMemory)?;
            let prefix = contents.get_mut(..old_len).ok_or(KernelError::Corrupted)?;
            filesystem.read_at(&inode, 0, prefix).map_err(map_error)?;
        }
        let start = usize::try_from(offset).map_err(|_| KernelError::InvalidArgument)?;
        let write_end = start
            .checked_add(data.len())
            .ok_or(KernelError::InvalidArgument)?;
        contents
            .get_mut(start..write_end)
            .ok_or(KernelError::InvalidArgument)?
            .copy_from_slice(data);
        // The library only rewrites empty files, so reuse `set_len(0)` to
        // release the old map before writing the spliced contents.
        if old_size > 0 {
            let cleared = filesystem
                .set_len(self.ino, 0, time)
                .map_err(map_write_error)?;
            self.slot.update(&cleared);
        }
        let updated = filesystem
            .write_file_data(self.ino, &contents, time)
            .map_err(map_write_error)?;
        self.slot.update(&updated);
        drop(filesystem);
        self.modified();
        Ok(data.len())
    }

    fn create(&self, name: &str, mode: Mode) -> KernelResult<InodeRef> {
        self.require_writable()?;
        let path = child_path(&self.path, name);
        let options = create_options(mode);
        let inode = self
            .ctx
            .state
            .lock()
            .create_file(&path, &options)
            .map_err(map_write_error)?;
        self.ctx.dirs.invalidate(self.ino);
        Ok(self.child(path, &inode))
    }

    fn mkdir(&self, name: &str, mode: Mode) -> KernelResult<InodeRef> {
        self.require_writable()?;
        let path = child_path(&self.path, name);
        let options = create_options(mode);
        let inode = self
            .ctx
            .state
            .lock()
            .mkdir(&path, &options)
            .map_err(map_write_error)?;
        self.ctx.dirs.invalidate(self.ino);
        Ok(self.child(path, &inode))
    }

    fn unlink(&self, name: &str) -> KernelResult<()> {
        self.require_writable()?;
        let path = child_path(&self.path, name);
        let time = now_seconds();
        self.ctx
            .state
            .lock()
            .unlink(&path, time)
            .map_err(map_write_error)?;
        self.ctx.dirs.invalidate(self.ino);
        self.modified();
        Ok(())
    }

    fn rmdir(&self, name: &str) -> KernelResult<()> {
        self.require_writable()?;
        let path = child_path(&self.path, name);
        let time = now_seconds();
        self.ctx
            .state
            .lock()
            .rmdir(&path, time)
            .map_err(map_write_error)?;
        self.ctx.dirs.invalidate(self.ino);
        self.modified();
        Ok(())
    }

    fn symlink(&self, name: &str, target: &str) -> KernelResult<InodeRef> {
        self.require_writable()?;
        let path = child_path(&self.path, name);
        let options = create_options(Mode::new(0o777));
        let inode = self
            .ctx
            .state
            .lock()
            .symlink(&path, target, &options)
            .map_err(map_write_error)?;
        self.ctx.dirs.invalidate(self.ino);
        Ok(self.child(path, &inode))
    }

    fn hard_link(&self, name: &str, target: &InodeRef) -> KernelResult<()> {
        self.require_writable()?;
        if target.filesystem_id() != Some(self.ctx.fs_id) {
            return Err(KernelError::Abi(Errno::EXDEV));
        }
        let existing = target
            .relative_path()
            .ok_or(KernelError::Abi(Errno::EXDEV))?;
        let new_path = child_path(&self.path, name);
        let time = now_seconds();
        let mut filesystem = self.ctx.state.lock();
        let updated = filesystem
            .hardlink(existing, &new_path, time)
            .map_err(map_write_error)?;
        inode_cache::store(&self.ctx.inodes, &updated);
        drop(filesystem);
        self.ctx.dirs.invalidate(self.ino);
        self.modified();
        Ok(())
    }

    fn rename(&self, old_name: &str, new_parent: &InodeRef, new_name: &str) -> KernelResult<()> {
        self.require_writable()?;
        if new_parent.filesystem_id() != Some(self.ctx.fs_id) {
            return Err(KernelError::Abi(Errno::EXDEV));
        }
        let new_directory = new_parent
            .relative_path()
            .ok_or(KernelError::Abi(Errno::EXDEV))?;
        let old_path = child_path(&self.path, old_name);
        let new_path = child_path(new_directory, new_name);
        let time = now_seconds();
        self.ctx
            .state
            .lock()
            .rename(&old_path, &new_path, time)
            .map_err(map_write_error)?;
        self.ctx.dirs.invalidate(self.ino);
        if let Ok(parent_ino) = u32::try_from(new_parent.ino().get()) {
            self.ctx.dirs.invalidate(parent_ino);
        }
        self.modified();
        Ok(())
    }

    fn truncate(&self, size: u64) -> KernelResult<()> {
        self.require_writable()?;
        let time = now_seconds();
        let mut filesystem = self.ctx.state.lock();
        let updated = filesystem
            .set_len(self.ino, size, time)
            .map_err(map_write_error)?;
        self.slot.update(&updated);
        drop(filesystem);
        self.modified();
        Ok(())
    }

    fn set_mode(&self, mode: Mode) -> KernelResult<()> {
        self.require_writable()?;
        meta::set_mode(&self.ctx.meta, self.ino, self.slot.mode(), mode.get());
        Ok(())
    }

    fn set_owner(&self, uid: u32, gid: u32) -> KernelResult<()> {
        self.require_writable()?;
        meta::set_owner(&self.ctx.meta, self.ino, uid, gid);
        Ok(())
    }

    fn set_times(&self, atime: Option<Timespec>, mtime: Option<Timespec>) -> KernelResult<()> {
        self.require_writable()?;
        meta::set_times(&self.ctx.meta, self.ino, atime, mtime);
        Ok(())
    }
}

/// Current wall-clock time truncated to ext4's second-resolution timestamps.
fn now_seconds() -> u32 {
    let epoch = kernel_core::time::realtime_epoch();
    u32::try_from(epoch.max(0)).unwrap_or(u32::MAX)
}

/// Build library creation options from a VFS mode.
fn create_options(mode: Mode) -> CreateOptions {
    CreateOptions {
        mode: (mode.get() & 0o7777) as u16,
        uid: 0,
        gid: 0,
        time: now_seconds(),
    }
}

/// Copy an in-memory symlink target into a caller buffer.
fn copy_range(source: &[u8], offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
    if buf.is_empty() || offset >= source.len() as u64 {
        return Ok(0);
    }
    let start = usize::try_from(offset).map_err(|_| KernelError::InvalidArgument)?;
    let count = (source.len() - start).min(buf.len());
    let end = start.checked_add(count).ok_or(KernelError::Corrupted)?;
    let src = source.get(start..end).ok_or(KernelError::Corrupted)?;
    let dst = buf.get_mut(..count).ok_or(KernelError::Corrupted)?;
    dst.copy_from_slice(src);
    Ok(count)
}

pub(super) fn child_path(parent: &str, name: &str) -> String {
    let length = parent.len().saturating_add(name.len()).saturating_add(2);
    let mut path = String::with_capacity(length.min(MAX_PATH_LEN));
    if parent == "/" {
        path.push('/');
    } else {
        path.push_str(parent);
        path.push('/');
    }
    path.push_str(name);
    path
}

const fn map_file_type(file_type: Ext4FileType) -> FileType {
    match file_type {
        Ext4FileType::Regular => FileType::File,
        Ext4FileType::Directory => FileType::Dir,
        Ext4FileType::Symlink => FileType::Symlink,
        Ext4FileType::Character => FileType::CharDevice,
        Ext4FileType::Block => FileType::BlockDevice,
        Ext4FileType::Fifo => FileType::Fifo,
        Ext4FileType::Socket => FileType::Socket,
        Ext4FileType::Unknown => FileType::Unknown,
    }
}
