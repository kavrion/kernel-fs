//! `Inode` implementation and directory-record decoding for ISO9660.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};

use crate::vfs::{CacheId, DirEntry, FileType, Inode, InodeRef};

use super::{IsoContext, IsoMeta, SECTOR_BYTES};

/// One ISO9660 file, directory or symlink inode.
pub struct IsoInode {
    ctx: Arc<IsoContext>,
    meta: IsoMeta,
}

impl IsoInode {
    pub(crate) fn new(ctx: Arc<IsoContext>, meta: IsoMeta) -> Self {
        Self { ctx, meta }
    }

    fn require_dir(&self) -> KernelResult<()> {
        if self.meta.is_dir() {
            Ok(())
        } else {
            Err(KernelError::Abi(Errno::ENOTDIR))
        }
    }

    fn parse_directory(&self) -> KernelResult<Vec<IsoMeta>> {
        self.require_dir()?;
        let data = self
            .ctx
            .read_metadata(self.meta.extent * SECTOR_BYTES as u64, self.meta.size)?;
        let mut entries = Vec::new();
        let mut offset = 0usize;
        while offset + 34 <= data.len() {
            let record_len = data[offset] as usize;
            if record_len == 0 {
                let next = (offset / SECTOR_BYTES + 1) * SECTOR_BYTES;
                if next <= offset {
                    break;
                }
                offset = next;
                continue;
            }
            if record_len < 34 || offset + record_len > data.len() {
                return Err(KernelError::Corrupted);
            }
            let record = &data[offset..offset + record_len];
            if let Some(meta) = self.ctx.parse_record(record, false)? {
                entries.push(meta);
            }
            offset += record_len;
        }
        Ok(entries)
    }

    fn child_inode(&self, meta: IsoMeta) -> InodeRef {
        Arc::new(IsoInode::new(Arc::clone(&self.ctx), meta)) as InodeRef
    }
}

impl Inode for IsoInode {
    fn ino(&self) -> Ino {
        Ino::new(self.meta.ino)
    }

    fn mode(&self) -> Mode {
        Mode::new(self.meta.mode)
    }

    fn size(&self) -> u64 {
        match self.meta.file_type() {
            FileType::Symlink => self
                .meta
                .symlink
                .as_ref()
                .map_or(0, |target| target.len() as u64),
            _ => self.meta.size,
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

    fn atime(&self) -> Timespec {
        Timespec::new(self.meta.atime, 0)
    }

    fn mtime(&self) -> Timespec {
        Timespec::new(self.meta.mtime, 0)
    }

    fn ctime(&self) -> Timespec {
        Timespec::new(self.meta.ctime, 0)
    }

    fn file_type(&self) -> FileType {
        self.meta.file_type()
    }

    fn cache_id(&self) -> Option<CacheId> {
        if self.meta.file_type() == FileType::File {
            Some((self.ctx.fs_id, self.meta.ino))
        } else {
            None
        }
    }

    fn cache_sharable(&self) -> bool {
        self.meta.file_type() == FileType::File
    }

    fn filesystem_id(&self) -> Option<u64> {
        Some(self.ctx.fs_id)
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        self.require_dir()?;
        if name == "." {
            return Ok(
                Arc::new(IsoInode::new(Arc::clone(&self.ctx), self.meta.clone())) as InodeRef,
            );
        }
        let entries = self.parse_directory()?;
        for entry in entries {
            if entry.name == name {
                return Ok(self.child_inode(entry));
            }
        }
        Err(KernelError::NotFound)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        let entries = self.parse_directory()?;
        let mut result = Vec::with_capacity(entries.len());
        let mut have_dot = false;
        let mut have_dotdot = false;
        for entry in entries {
            let kind = entry.file_type();
            let ino = entry.ino;
            let name = entry.name;
            if name == "." {
                have_dot = true;
            } else if name == ".." {
                have_dotdot = true;
            }
            result.push(DirEntry::new(name, Ino::new(ino), kind));
        }
        if !have_dot {
            result.push(DirEntry::new(
                String::from("."),
                Ino::new(self.meta.ino),
                FileType::Dir,
            ));
        }
        if !have_dotdot {
            result.push(DirEntry::new(
                String::from(".."),
                Ino::new(self.meta.ino),
                FileType::Dir,
            ));
        }
        Ok(result)
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        match self.meta.file_type() {
            FileType::Dir => Err(KernelError::Abi(Errno::EISDIR)),
            FileType::Symlink => {
                let target = self.meta.symlink.as_deref().ok_or(KernelError::Corrupted)?;
                let bytes = target.as_bytes();
                if offset >= bytes.len() as u64 || buf.is_empty() {
                    return Ok(0);
                }
                let start = offset as usize;
                let count = core::cmp::min(buf.len(), bytes.len() - start);
                buf[..count].copy_from_slice(&bytes[start..start + count]);
                Ok(count)
            }
            FileType::File => {
                if buf.is_empty() || offset >= self.meta.size {
                    return Ok(0);
                }
                let start = self.meta.extent * SECTOR_BYTES as u64 + offset;
                let end = self.meta.extent * SECTOR_BYTES as u64 + self.meta.size;
                self.ctx.read_range(start, buf, Some(end))
            }
            _ => Err(KernelError::NotSupported),
        }
    }
}
