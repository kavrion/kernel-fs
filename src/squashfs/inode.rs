//! `Inode` implementation for SquashFS files, directories and symlinks.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};

use crate::vfs::{CacheId, DirEntry, FileType, Inode, InodeRef};

use super::{DirData, InodeKind, ParsedInode, SquashContext};

/// One SquashFS inode.
pub struct SquashFsInode {
    ctx: Arc<SquashContext>,
    meta: ParsedInode,
}

impl SquashFsInode {
    pub(crate) fn new(ctx: Arc<SquashContext>, meta: ParsedInode) -> Self {
        Self { ctx, meta }
    }

    fn dir(&self) -> KernelResult<&DirData> {
        match &self.meta.kind {
            InodeKind::Dir(dir) => Ok(dir),
            _ => Err(KernelError::Abi(Errno::ENOTDIR)),
        }
    }

    fn child(&self, parsed: ParsedInode) -> InodeRef {
        Arc::new(SquashFsInode::new(Arc::clone(&self.ctx), parsed)) as InodeRef
    }
}

impl Inode for SquashFsInode {
    fn ino(&self) -> Ino {
        Ino::new(u64::from(self.meta.inode_number))
    }

    fn mode(&self) -> Mode {
        Mode::new(self.meta.mode)
    }

    fn size(&self) -> u64 {
        match &self.meta.kind {
            InodeKind::File(file) => file.size,
            InodeKind::Symlink(target) => target.len() as u64,
            InodeKind::Dir(dir) => dir.payload_bytes,
            _ => 0,
        }
    }

    fn uid(&self) -> u32 {
        self.meta.uid
    }

    fn gid(&self) -> u32 {
        self.meta.gid
    }

    fn nlink(&self) -> u32 {
        self.meta.nlink
    }

    fn mtime(&self) -> Timespec {
        Timespec::new(self.meta.mtime, 0)
    }

    fn atime(&self) -> Timespec {
        Timespec::new(self.meta.mtime, 0)
    }

    fn ctime(&self) -> Timespec {
        Timespec::new(self.meta.mtime, 0)
    }

    fn rdev(&self) -> u64 {
        match &self.meta.kind {
            InodeKind::Device { rdev } => *rdev,
            _ => 0,
        }
    }

    fn file_type(&self) -> FileType {
        FileType::from_mode(self.mode())
    }

    fn cache_id(&self) -> Option<CacheId> {
        if matches!(self.meta.kind, InodeKind::File(_)) {
            Some((self.ctx.fs_id, u64::from(self.meta.inode_number)))
        } else {
            None
        }
    }

    fn cache_sharable(&self) -> bool {
        matches!(self.meta.kind, InodeKind::File(_))
    }

    fn filesystem_id(&self) -> Option<u64> {
        Some(self.ctx.fs_id)
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        let dir = self.dir()?;
        if name == "." {
            return Ok(self.child(self.meta.clone()));
        }
        if name == ".." {
            return Err(KernelError::NotFound);
        }
        let entries = self.ctx.read_dir_entries(dir)?;
        for entry in entries.iter() {
            if entry.name == name {
                let parsed = self.ctx.parse_inode(entry.reference)?;
                return Ok(self.child(parsed));
            }
        }
        Err(KernelError::NotFound)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        let dir = self.dir()?;
        let entries = self.ctx.read_dir_entries(dir)?;
        let mut result = Vec::new();
        result
            .try_reserve(entries.len() + 2)
            .map_err(|_| KernelError::NoMemory)?;
        result.push(DirEntry::new(
            String::from("."),
            Ino::new(u64::from(self.meta.inode_number)),
            FileType::Dir,
        ));
        result.push(DirEntry::new(
            String::from(".."),
            Ino::new(u64::from(dir.parent.max(1))),
            FileType::Dir,
        ));
        for entry in entries.iter() {
            let kind = FileType::from_mode(Mode::new(entry.file_type_bits));
            result.push(DirEntry::new(
                entry.name.clone(),
                Ino::new(u64::from(entry.inode_number)),
                kind,
            ));
        }
        Ok(result)
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        match &self.meta.kind {
            InodeKind::Dir(_) => Err(KernelError::Abi(Errno::EISDIR)),
            InodeKind::Symlink(target) => {
                let bytes = target.as_bytes();
                if buf.is_empty() || offset >= bytes.len() as u64 {
                    return Ok(0);
                }
                let start = offset as usize;
                let count = core::cmp::min(buf.len(), bytes.len() - start);
                buf[..count].copy_from_slice(&bytes[start..start + count]);
                Ok(count)
            }
            InodeKind::File(file) => self.read_file(file, offset, buf),
            _ => Err(KernelError::NotSupported),
        }
    }
}

impl SquashFsInode {
    fn read_file(
        &self,
        file: &super::FileData,
        offset: u64,
        buf: &mut [u8],
    ) -> KernelResult<usize> {
        if buf.is_empty() || offset >= file.size {
            return Ok(0);
        }
        let block_size = u64::from(self.ctx.block_size);
        let data_region = (file.blocks.len() as u64)
            .checked_mul(block_size)
            .ok_or(KernelError::Corrupted)?;
        let mut done = 0usize;
        let mut position = offset;
        while done < buf.len() && position < file.size {
            let remaining_file = file.size - position;
            let remaining_buf = buf.len() - done;
            let take_total = usize::try_from(core::cmp::min(remaining_file, remaining_buf as u64))
                .map_err(|_| KernelError::InvalidArgument)?;
            if position < data_region {
                let block_index = usize::try_from(position / block_size)
                    .map_err(|_| KernelError::Corrupted)?;
                let within = (position % block_size) as usize;
                let block_take = usize::try_from(block_size)
                    .map_err(|_| KernelError::Corrupted)?
                    .saturating_sub(within)
                    .min(take_total);
                let size_field = *file
                    .blocks
                    .get(block_index)
                    .ok_or(KernelError::Corrupted)?;
                let block_offset = file
                    .block_offsets
                    .get(block_index)
                    .copied()
                    .ok_or(KernelError::Corrupted)?;
                let absolute = file
                    .start_block
                    .checked_add(block_offset)
                    .ok_or(KernelError::Corrupted)?;
                let data = if size_field & 0x00ff_ffff == 0 {
                    let mut zeros = Vec::new();
                    zeros
                        .try_reserve_exact(block_take)
                        .map_err(|_| KernelError::NoMemory)?;
                    zeros.resize(block_take.min(block_size as usize), 0);
                    zeros
                } else {
                    self.ctx.read_data_block(absolute, size_field)?
                };
                let slice = data.get(within..within + block_take).ok_or_else(|| {
                    if within >= data.len() {
                        KernelError::Corrupted
                    } else {
                        KernelError::Corrupted
                    }
                })?;
                buf[done..done + block_take].copy_from_slice(slice);
                done += block_take;
                position += block_take as u64;
            } else {
                let fragment = file.fragment.ok_or(KernelError::Corrupted)?;
                let fragment_data = self.ctx.read_fragment(fragment)?;
                let within_fragment = u64::from(file.fragment_offset)
                    .checked_add(position - data_region)
                    .ok_or(KernelError::Corrupted)?;
                let start = usize::try_from(within_fragment).map_err(|_| KernelError::Corrupted)?;
                let available = fragment_data.len().saturating_sub(start);
                let take = take_total.min(available);
                if take == 0 {
                    return Err(KernelError::Corrupted);
                }
                buf[done..done + take]
                    .copy_from_slice(&fragment_data[start..start + take]);
                done += take;
                position += take as u64;
            }
        }
        Ok(done)
    }
}
