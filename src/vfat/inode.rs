//! `Inode` implementation for FAT files and directories.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::vfs::{
    CacheId, DirEntry, FileType, Inode, InodeRef, S_IFDIR, S_IFREG, StatFs, notify_modified,
};

use super::VFatContext;
use super::dir::{
    DirEntryInfo, DirView, EntryTimes, build_short_entry, create_entry, dir_is_empty, entry_abs,
    find_entry, mark_deleted, parse_entries, read_dir_view, read_slot, short_entry_cluster,
    short_entry_is_dir, slot_abs, update_dotdot, update_short_entry,
};
use super::name::{ATTR_ARCHIVE, ATTR_DIRECTORY, ATTR_READ_ONLY, names_equal, validate_name};
use super::{Geometry, VFatState};

/// Mutable metadata of one VFAT inode.
#[derive(Clone, Debug)]
pub(crate) struct VFatMeta {
    pub(crate) ino: u64,
    pub(crate) attr: u8,
    /// First data cluster; `0` for the fixed FAT12/16 root directory.
    pub(crate) first_cluster: u32,
    pub(crate) size: u32,
    /// Storage cluster of the parent directory (`0` = fixed FAT12/16 root).
    pub(crate) parent_cluster: u32,
    pub(crate) entry_linear: u64,
    pub(crate) times: EntryTimes,
    pub(crate) is_root: bool,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
}

impl VFatMeta {
    pub(crate) fn is_dir(&self) -> bool {
        self.attr & ATTR_DIRECTORY != 0
    }

    fn mode(&self) -> Mode {
        let perms = if self.attr & ATTR_READ_ONLY != 0 {
            if self.is_dir() { 0o555 } else { 0o444 }
        } else if self.is_dir() {
            0o755
        } else {
            0o644
        };
        Mode::new(if self.is_dir() { S_IFDIR } else { S_IFREG } | perms)
    }
}

fn now_seconds() -> i64 {
    let monotonic_seconds = kernel_core::arch::monotonic_nanos() / 1_000_000_000;
    kernel_core::time::realtime_seconds(kernel_core::time::realtime_epoch(), monotonic_seconds)
        .max(0)
}

/// Root directory metadata for a new mount.
pub(crate) fn root_meta(ctx: &VFatContext) -> VFatMeta {
    VFatMeta {
        ino: 1,
        attr: ATTR_DIRECTORY,
        first_cluster: ctx.root_cluster,
        size: 0,
        parent_cluster: ctx.root_cluster,
        entry_linear: 0,
        times: EntryTimes::from_now(now_seconds()),
        is_root: true,
        uid: 0,
        gid: 0,
    }
}

fn ino_for_entry_abs(abs: u64) -> KernelResult<u64> {
    abs.checked_div(32)
        .and_then(|slot| slot.checked_add(1))
        .ok_or(KernelError::Corrupted)
}

fn meta_from_entry(
    geom: &Geometry,
    view: &DirView,
    entry: &DirEntryInfo,
) -> KernelResult<VFatMeta> {
    let absolute = slot_abs(geom, view.dir_cluster, &view.chain, entry.entry_linear)?;
    Ok(VFatMeta {
        ino: ino_for_entry_abs(absolute)?,
        attr: entry.attr,
        first_cluster: entry.first_cluster,
        size: entry.size,
        parent_cluster: view.dir_cluster,
        entry_linear: entry.entry_linear,
        times: entry.times,
        is_root: false,
        uid: 0,
        gid: 0,
    })
}

/// One FAT file or directory inode.
pub struct VFatInode {
    ctx: VFatContext,
    meta: SpinLock<VFatMeta>,
}

impl VFatInode {
    pub(crate) fn new(ctx: VFatContext, meta: VFatMeta) -> Self {
        Self {
            ctx,
            meta: SpinLock::new(meta),
        }
    }

    fn snapshot(&self) -> VFatMeta {
        self.meta.lock().clone()
    }

    fn require_writable(&self) -> KernelResult<()> {
        if self.ctx.writable {
            Ok(())
        } else {
            Err(KernelError::Abi(Errno::EROFS))
        }
    }

    fn dir_cluster(&self, meta: &VFatMeta) -> u32 {
        if meta.is_root {
            self.ctx.root_cluster
        } else {
            meta.first_cluster
        }
    }

    fn entry_offset(&self, state: &VFatState, meta: &VFatMeta) -> KernelResult<u64> {
        if meta.is_root {
            return Err(KernelError::Corrupted);
        }
        entry_abs(state, meta.parent_cluster, meta.entry_linear)
    }

    fn update_disk_entry(
        &self,
        state: &VFatState,
        meta: &VFatMeta,
        attr: Option<u8>,
        first_cluster: Option<u32>,
        size: Option<u32>,
        times: Option<EntryTimes>,
    ) -> KernelResult<()> {
        if meta.is_root {
            return Ok(());
        }
        let offset = self.entry_offset(state, meta)?;
        update_short_entry(state, offset, attr, first_cluster, size, times)
    }

    fn child_from_info(
        ctx: &VFatContext,
        geom: &Geometry,
        view: &DirView,
        info: &DirEntryInfo,
    ) -> KernelResult<InodeRef> {
        let meta = meta_from_entry(geom, view, info)?;
        Ok(Arc::new(VFatInode::new(ctx.clone(), meta)) as InodeRef)
    }

    fn make_entry_times(now: i64) -> EntryTimes {
        EntryTimes::from_now(now)
    }
}

impl Inode for VFatInode {
    fn ino(&self) -> Ino {
        Ino::new(self.snapshot().ino)
    }

    fn mode(&self) -> Mode {
        self.snapshot().mode()
    }

    fn size(&self) -> u64 {
        u64::from(self.snapshot().size)
    }

    fn uid(&self) -> u32 {
        self.snapshot().uid
    }

    fn gid(&self) -> u32 {
        self.snapshot().gid
    }

    fn nlink(&self) -> u32 {
        if self.snapshot().is_dir() { 2 } else { 1 }
    }

    fn atime(&self) -> Timespec {
        Timespec::new(self.snapshot().times.atime, 0)
    }

    fn mtime(&self) -> Timespec {
        Timespec::new(self.snapshot().times.mtime, 0)
    }

    fn ctime(&self) -> Timespec {
        Timespec::new(self.snapshot().times.ctime, 0)
    }

    fn cache_id(&self) -> Option<CacheId> {
        None
    }

    fn filesystem_id(&self) -> Option<u64> {
        Some(self.ctx.fs_id)
    }

    fn cache_sharable(&self) -> bool {
        false
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        let meta = self.snapshot();
        if !meta.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        validate_name(name)?;
        let dir_cluster = self.dir_cluster(&meta);
        let state = self.ctx.state.lock();
        let geom = state.geom;
        let view = read_dir_view(&state, dir_cluster)?;
        let entry = find_entry(&state, &view, name)?.ok_or(KernelError::NotFound)?;
        if entry.is_dir() && entry.name == ".." && entry.first_cluster == 0 {
            let mut root = root_meta(&self.ctx);
            root.times = entry.times;
            return Ok(Arc::new(VFatInode::new(self.ctx.clone(), root)) as InodeRef);
        }
        Self::child_from_info(&self.ctx, &geom, &view, &entry)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        let meta = self.snapshot();
        if !meta.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        let dir_cluster = self.dir_cluster(&meta);
        let state = self.ctx.state.lock();
        let geom = state.geom;
        let view = read_dir_view(&state, dir_cluster)?;
        let entries = parse_entries(&state, &view)?;
        let mut result = Vec::new();
        if meta.is_root {
            if result.try_reserve(2).is_err() {
                return Err(KernelError::NoMemory);
            }
            result.push(DirEntry::new(String::from("."), Ino::new(1), FileType::Dir));
            result.push(DirEntry::new(
                String::from(".."),
                Ino::new(1),
                FileType::Dir,
            ));
        }
        for entry in &entries {
            if result.try_reserve(1).is_err() {
                return Err(KernelError::NoMemory);
            }
            let ino = if entry.name == "." {
                self.snapshot().ino
            } else if entry.name == ".." && entry.first_cluster == 0 {
                1
            } else {
                let absolute = slot_abs(&geom, view.dir_cluster, &view.chain, entry.entry_linear)?;
                ino_for_entry_abs(absolute)?
            };
            let kind = if entry.is_dir() {
                FileType::Dir
            } else {
                FileType::File
            };
            result.push(DirEntry::new(entry.name.clone(), Ino::new(ino), kind));
        }
        Ok(result)
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        let meta = self.snapshot();
        if meta.is_dir() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        let size = u64::from(meta.size);
        if buf.is_empty() || offset >= size {
            return Ok(0);
        }
        if meta.first_cluster == 0 {
            return Ok(0);
        }
        let state = self.ctx.state.lock();
        let geom = state.geom;
        let chain = state.cluster_chain(meta.first_cluster)?;
        let cluster_bytes = u64::from(geom.cluster_bytes());
        if cluster_bytes == 0 {
            return Err(KernelError::Corrupted);
        }
        let mut done = 0usize;
        while done < buf.len() {
            let position = offset
                .checked_add(done as u64)
                .ok_or(KernelError::Abi(Errno::EOVERFLOW))?;
            if position >= size {
                break;
            }
            let cluster_index =
                usize::try_from(position / cluster_bytes).map_err(|_| KernelError::Corrupted)?;
            let within = position % cluster_bytes;
            let cluster = *chain.get(cluster_index).ok_or(KernelError::Corrupted)?;
            let sector = geom.cluster_sector(cluster)?;
            let absolute = u64::from(sector)
                .checked_mul(512)
                .and_then(|base| base.checked_add(within))
                .ok_or(KernelError::Corrupted)?;
            let file_left = usize::try_from(size - position).unwrap_or(usize::MAX);
            let cluster_left = usize::try_from(cluster_bytes - within).unwrap_or(usize::MAX);
            let take = core::cmp::min(buf.len() - done, core::cmp::min(file_left, cluster_left));
            let target = buf
                .get_mut(done..done + take)
                .ok_or(KernelError::Corrupted)?;
            state.read_bytes(absolute, target)?;
            done += take;
        }
        Ok(done)
    }

    fn write(&self, offset: u64, data: &[u8]) -> KernelResult<usize> {
        self.require_writable()?;
        let mut meta = self.snapshot();
        if meta.is_dir() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        if data.is_empty() {
            return Ok(0);
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(KernelError::Abi(Errno::EFBIG))?;
        if end > u64::from(u32::MAX) {
            return Err(KernelError::Abi(Errno::EFBIG));
        }
        let now = now_seconds();
        let mut state = self.ctx.state.lock();
        let geom = state.geom;
        let cluster_bytes = u64::from(geom.cluster_bytes());
        if cluster_bytes == 0 {
            return Err(KernelError::Corrupted);
        }
        let needed = end.div_ceil(cluster_bytes);
        let needed = usize::try_from(needed).map_err(|_| KernelError::Abi(Errno::EFBIG))?;
        let mut chain = state.cluster_chain(meta.first_cluster)?;
        while chain.len() < needed {
            let new_cluster = state.allocate_cluster()?;
            state.zero_cluster(new_cluster)?;
            if let Some(last) = chain.last().copied() {
                state.write_fat_entry(last, new_cluster)?;
            } else {
                meta.first_cluster = new_cluster;
            }
            chain.push(new_cluster);
        }
        // Zero the gap between the previous EOF and `offset` when both land
        // inside the same already materialized cluster.
        let old_size = u64::from(meta.size);
        if offset > old_size && old_size != 0 && old_size % cluster_bytes != 0 {
            let cluster_index =
                usize::try_from(old_size / cluster_bytes).map_err(|_| KernelError::Corrupted)?;
            if let Some(cluster) = chain.get(cluster_index).copied() {
                let within = old_size % cluster_bytes;
                let gap = core::cmp::min(offset - old_size, cluster_bytes - within);
                let gap_len = usize::try_from(gap).unwrap_or(0);
                if gap_len > 0 {
                    let sector = geom.cluster_sector(cluster)?;
                    let absolute = u64::from(sector)
                        .checked_mul(512)
                        .and_then(|base| base.checked_add(within))
                        .ok_or(KernelError::Corrupted)?;
                    let zeros = alloc::vec![0u8; gap_len];
                    state.write_bytes(absolute, &zeros)?;
                }
            }
        }
        let mut done = 0usize;
        while done < data.len() {
            let position = offset
                .checked_add(done as u64)
                .ok_or(KernelError::Abi(Errno::EFBIG))?;
            let cluster_index =
                usize::try_from(position / cluster_bytes).map_err(|_| KernelError::Corrupted)?;
            let within = position % cluster_bytes;
            let cluster = *chain.get(cluster_index).ok_or(KernelError::Corrupted)?;
            let sector = geom.cluster_sector(cluster)?;
            let absolute = u64::from(sector)
                .checked_mul(512)
                .and_then(|base| base.checked_add(within))
                .ok_or(KernelError::Corrupted)?;
            let cluster_left = usize::try_from(cluster_bytes - within).unwrap_or(usize::MAX);
            let take = core::cmp::min(data.len() - done, cluster_left);
            let source = data.get(done..done + take).ok_or(KernelError::Corrupted)?;
            state.write_bytes(absolute, source)?;
            done += take;
        }
        if end > u64::from(meta.size) {
            meta.size = u32::try_from(end).map_err(|_| KernelError::Abi(Errno::EFBIG))?;
        }
        meta.attr |= ATTR_ARCHIVE;
        meta.times.mtime = now;
        meta.times.atime = now;
        meta.times.ctime = now;
        self.update_disk_entry(
            &state,
            &meta,
            Some(meta.attr),
            Some(meta.first_cluster),
            Some(meta.size),
            Some(meta.times),
        )?;
        state.flush()?;
        *self.meta.lock() = meta;
        drop(state);
        notify_modified((self.ctx.fs_id, self.meta.lock().ino));
        Ok(data.len())
    }

    fn truncate(&self, size: u64) -> KernelResult<()> {
        self.require_writable()?;
        let mut meta = self.snapshot();
        if meta.is_dir() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        if size > u64::from(u32::MAX) {
            return Err(KernelError::Abi(Errno::EFBIG));
        }
        let now = now_seconds();
        let mut state = self.ctx.state.lock();
        let geom = state.geom;
        let cluster_bytes = u64::from(geom.cluster_bytes());
        if cluster_bytes == 0 {
            return Err(KernelError::Corrupted);
        }
        let old_size = u64::from(meta.size);
        if size == old_size {
            meta.times.mtime = now;
            meta.times.ctime = now;
            self.update_disk_entry(&state, &meta, None, None, None, Some(meta.times))?;
            state.flush()?;
            *self.meta.lock() = meta;
            return Ok(());
        }
        let needed = usize::try_from(size.div_ceil(cluster_bytes))
            .map_err(|_| KernelError::Abi(Errno::EFBIG))?;
        let mut chain = state.cluster_chain(meta.first_cluster)?;
        if size < old_size {
            if needed == 0 {
                state.free_clusters_for_chain(meta.first_cluster)?;
                meta.first_cluster = 0;
                chain.clear();
            } else {
                if chain.len() > needed {
                    let tail: Vec<u32> = chain.get(needed..).unwrap_or(&[]).to_vec();
                    if let Some(last) = chain.get(needed - 1).copied() {
                        let eoc = geom.eoc();
                        state.write_fat_entry(last, eoc)?;
                    }
                    state.release_cluster_entries(&tail)?;
                }
                if !size.is_multiple_of(cluster_bytes)
                    && let Some(cluster) = chain.get(needed - 1).copied()
                {
                    let sector = geom.cluster_sector(cluster)?;
                    let absolute = u64::from(sector)
                        .checked_mul(512)
                        .and_then(|base| base.checked_add(size % cluster_bytes))
                        .ok_or(KernelError::Corrupted)?;
                    let zero_len =
                        usize::try_from(cluster_bytes - (size % cluster_bytes)).unwrap_or(0);
                    let zeros = alloc::vec![0u8; zero_len];
                    state.write_bytes(absolute, &zeros)?;
                }
            }
        } else {
            while chain.len() < needed {
                let new_cluster = state.allocate_cluster()?;
                state.zero_cluster(new_cluster)?;
                if let Some(last) = chain.last().copied() {
                    state.write_fat_entry(last, new_cluster)?;
                } else {
                    meta.first_cluster = new_cluster;
                }
                chain.push(new_cluster);
            }
            if !old_size.is_multiple_of(cluster_bytes)
                && let Some(cluster) = chain.get((old_size / cluster_bytes) as usize).copied()
            {
                let sector = geom.cluster_sector(cluster)?;
                let absolute = u64::from(sector)
                    .checked_mul(512)
                    .and_then(|base| base.checked_add(old_size % cluster_bytes))
                    .ok_or(KernelError::Corrupted)?;
                let zero_len =
                    usize::try_from(cluster_bytes - (old_size % cluster_bytes)).unwrap_or(0);
                let zeros = alloc::vec![0u8; zero_len];
                state.write_bytes(absolute, &zeros)?;
            }
        }
        meta.size = u32::try_from(size).map_err(|_| KernelError::Abi(Errno::EFBIG))?;
        meta.times.mtime = now;
        meta.times.ctime = now;
        self.update_disk_entry(
            &state,
            &meta,
            None,
            Some(meta.first_cluster),
            Some(meta.size),
            Some(meta.times),
        )?;
        state.flush()?;
        *self.meta.lock() = meta;
        Ok(())
    }

    fn create(&self, name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        self.require_writable()?;
        let meta = self.snapshot();
        if !meta.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        validate_name(name)?;
        let dir_cluster = self.dir_cluster(&meta);
        let now = now_seconds();
        let mut state = self.ctx.state.lock();
        let geom = state.geom;
        let mut view = read_dir_view(&state, dir_cluster)?;
        if find_entry(&state, &view, name)?.is_some() {
            return Err(KernelError::AlreadyExists);
        }
        let (info, _short) = create_entry(
            &mut state,
            &mut view,
            name,
            ATTR_ARCHIVE,
            0,
            0,
            Self::make_entry_times(now),
        )?;
        state.flush()?;
        Self::child_from_info(&self.ctx, &geom, &view, &info)
    }

    fn mkdir(&self, name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        self.require_writable()?;
        let meta = self.snapshot();
        if !meta.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        validate_name(name)?;
        let dir_cluster = self.dir_cluster(&meta);
        let parent_dotdot = if meta.is_root { 0 } else { meta.first_cluster };
        let now = now_seconds();
        let mut state = self.ctx.state.lock();
        let geom = state.geom;
        let mut view = read_dir_view(&state, dir_cluster)?;
        if find_entry(&state, &view, name)?.is_some() {
            return Err(KernelError::AlreadyExists);
        }
        let new_cluster = state.allocate_cluster()?;
        if let Err(error) = state.zero_cluster(new_cluster) {
            let _ = state.release_cluster_entries(&[new_cluster]);
            return Err(error);
        }
        let times = Self::make_entry_times(now);
        let mut dot = [b' '; 11];
        dot[0] = b'.';
        let mut dotdot = [b' '; 11];
        dotdot[0] = b'.';
        dotdot[1] = b'.';
        let dot_slot = build_short_entry(&dot, ATTR_DIRECTORY, new_cluster, 0, times);
        let dotdot_slot = build_short_entry(&dotdot, ATTR_DIRECTORY, parent_dotdot, 0, times);
        let base = u64::from(geom.cluster_sector(new_cluster)?) * 512;
        if let Err(error) = state
            .write_bytes(base, &dot_slot)
            .and_then(|()| state.write_bytes(base + 32, &dotdot_slot))
        {
            let _ = state.release_cluster_entries(&[new_cluster]);
            return Err(error);
        }
        let (info, _short) = match create_entry(
            &mut state,
            &mut view,
            name,
            ATTR_DIRECTORY,
            new_cluster,
            0,
            times,
        ) {
            Ok(value) => value,
            Err(error) => {
                let _ = state.release_cluster_entries(&[new_cluster]);
                return Err(error);
            }
        };
        state.flush()?;
        Self::child_from_info(&self.ctx, &geom, &view, &info)
    }

    fn unlink(&self, name: &str) -> KernelResult<()> {
        self.require_writable()?;
        let meta = self.snapshot();
        if !meta.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        validate_name(name)?;
        let dir_cluster = self.dir_cluster(&meta);
        let mut state = self.ctx.state.lock();
        let view = read_dir_view(&state, dir_cluster)?;
        let entry = find_entry(&state, &view, name)?.ok_or(KernelError::NotFound)?;
        if entry.is_dir() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        mark_deleted(&mut state, &view, &entry)?;
        if entry.first_cluster != 0 {
            state.free_clusters_for_chain(entry.first_cluster)?;
        }
        state.flush()?;
        Ok(())
    }

    fn rmdir(&self, name: &str) -> KernelResult<()> {
        self.require_writable()?;
        let meta = self.snapshot();
        if !meta.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        validate_name(name)?;
        let dir_cluster = self.dir_cluster(&meta);
        let mut state = self.ctx.state.lock();
        let view = read_dir_view(&state, dir_cluster)?;
        let entry = find_entry(&state, &view, name)?.ok_or(KernelError::NotFound)?;
        if !entry.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        if entry.is_dot() {
            return Err(KernelError::Abi(Errno::EINVAL));
        }
        if !dir_is_empty(&state, entry.first_cluster)? {
            return Err(KernelError::Abi(Errno::ENOTEMPTY));
        }
        mark_deleted(&mut state, &view, &entry)?;
        state.free_clusters_for_chain(entry.first_cluster)?;
        state.flush()?;
        Ok(())
    }

    fn rename(&self, old_name: &str, new_parent: &InodeRef, new_name: &str) -> KernelResult<()> {
        self.require_writable()?;
        let meta = self.snapshot();
        if !meta.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        validate_name(old_name)?;
        validate_name(new_name)?;
        if new_parent.filesystem_id() != Some(self.ctx.fs_id) {
            return Err(KernelError::Abi(Errno::EXDEV));
        }
        let old_dir_cluster = self.dir_cluster(&meta);
        let new_parent_ino = new_parent.ino().get();
        let mut state = self.ctx.state.lock();
        let geom = state.geom;
        let new_dir_cluster = if new_parent_ino == 1 {
            geom.root_data_cluster()
        } else {
            let offset = new_parent_ino
                .checked_sub(1)
                .and_then(|slot| slot.checked_mul(32))
                .ok_or(KernelError::Corrupted)?;
            let slot = read_slot(&state, offset)?;
            if !short_entry_is_dir(&slot) {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
            let cluster = short_entry_cluster(&slot, geom.fat_bits);
            if cluster == 0 {
                geom.root_data_cluster()
            } else {
                cluster
            }
        };
        let same_parent = new_dir_cluster == old_dir_cluster;
        let old_view = read_dir_view(&state, old_dir_cluster)?;
        let source = find_entry(&state, &old_view, old_name)?.ok_or(KernelError::NotFound)?;
        if source.name == "." || source.name == ".." {
            return Err(KernelError::Abi(Errno::EINVAL));
        }
        if same_parent && names_equal(old_name, new_name) {
            if old_name == new_name {
                return Ok(());
            }
            // Case-only rename: remove and recreate the entry below.
        } else if same_parent && names_equal(&source.name, new_name) {
            return Ok(());
        } else {
            // Check for a replacement target.
            let target = if same_parent {
                find_entry(&state, &old_view, new_name)?
            } else {
                let new_view = read_dir_view(&state, new_dir_cluster)?;
                find_entry(&state, &new_view, new_name)?
            };
            if let Some(target) = target {
                if target.is_dot() {
                    return Err(KernelError::Abi(Errno::EINVAL));
                }
                if target.is_dir() != source.is_dir() {
                    return Err(if source.is_dir() {
                        KernelError::Abi(Errno::ENOTDIR)
                    } else {
                        KernelError::Abi(Errno::EISDIR)
                    });
                }
                if target.is_dir() && !dir_is_empty(&state, target.first_cluster)? {
                    return Err(KernelError::Abi(Errno::ENOTEMPTY));
                }
                if same_parent {
                    mark_deleted(&mut state, &old_view, &target)?;
                } else {
                    let new_view = read_dir_view(&state, new_dir_cluster)?;
                    mark_deleted(&mut state, &new_view, &target)?;
                }
                if target.first_cluster != 0 {
                    state.free_clusters_for_chain(target.first_cluster)?;
                }
            }
        }
        if source.is_dir() {
            // Refuse moving a directory into itself or one of its descendants.
            let mut cursor = new_dir_cluster;
            if cursor == source.first_cluster && source.first_cluster != 0 {
                return Err(KernelError::Abi(Errno::EINVAL));
            }
            let mut depth = 0usize;
            while cursor != 0 && depth < 64 {
                let view = read_dir_view(&state, cursor)?;
                let entries = parse_entries(&state, &view)?;
                let Some(parent_entry) = entries.iter().find(|entry| entry.name == "..") else {
                    break;
                };
                if parent_entry.first_cluster == 0 {
                    break;
                }
                if parent_entry.first_cluster == source.first_cluster {
                    return Err(KernelError::Abi(Errno::EINVAL));
                }
                cursor = parent_entry.first_cluster;
                depth += 1;
            }
        }
        let source_times = source.times;
        let source_attr = source.attr;
        // Re-read the destination directory after removals before inserting.
        let mut new_view = read_dir_view(&state, new_dir_cluster)?;
        let _ = create_entry(
            &mut state,
            &mut new_view,
            new_name,
            source_attr,
            source.first_cluster,
            source.size,
            source_times,
        )?;
        if source.is_dir() && new_dir_cluster != old_dir_cluster {
            let dotdot = if new_parent_ino == 1 || new_dir_cluster == geom.root_data_cluster() {
                0
            } else {
                new_dir_cluster
            };
            if source.first_cluster != 0 {
                update_dotdot(&mut state, source.first_cluster, dotdot)?;
            }
        }
        let old_view = read_dir_view(&state, old_dir_cluster)?;
        mark_deleted(&mut state, &old_view, &source)?;
        state.flush()?;
        Ok(())
    }

    fn set_mode(&self, mode: Mode) -> KernelResult<()> {
        self.require_writable()?;
        let mut meta = self.snapshot();
        let read_only = mode.get() & 0o222 == 0;
        let mut attr = meta.attr & !ATTR_READ_ONLY;
        if read_only {
            attr |= ATTR_READ_ONLY;
        }
        let state = self.ctx.state.lock();
        self.update_disk_entry(&state, &meta, Some(attr), None, None, None)?;
        meta.attr = attr;
        drop(state);
        *self.meta.lock() = meta;
        Ok(())
    }

    fn set_owner(&self, uid: u32, gid: u32) -> KernelResult<()> {
        self.require_writable()?;
        let mut meta = self.meta.lock();
        meta.uid = uid;
        meta.gid = gid;
        Ok(())
    }

    fn set_times(&self, atime: Option<Timespec>, mtime: Option<Timespec>) -> KernelResult<()> {
        self.require_writable()?;
        let mut meta = self.snapshot();
        let now = now_seconds();
        if let Some(atime) = atime {
            meta.times.atime = atime.tv_sec.max(0);
        }
        if let Some(mtime) = mtime {
            meta.times.mtime = mtime.tv_sec.max(0);
        }
        meta.times.ctime = now;
        let mut state = self.ctx.state.lock();
        self.update_disk_entry(&state, &meta, None, None, None, Some(meta.times))?;
        state.flush()?;
        drop(state);
        *self.meta.lock() = meta;
        Ok(())
    }

    fn sync(&self) -> KernelResult<()> {
        self.ctx.state.lock().flush()
    }

    fn statfs(&self) -> KernelResult<StatFs> {
        self.ctx.state.lock().statfs()
    }
}
