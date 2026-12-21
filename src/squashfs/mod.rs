//! Read-only SquashFS 4.0 filesystem driver.
//!
//! Supports gzip (zlib/DEFLATE) and lz4 compressed metadata and data blocks,
//! basic and extended inodes, fragments, id tables and compressed metadata
//! streams spanning multiple 8 KiB metadata blocks. The implementation is
//! intentionally read-only: the live medium is immutable and all writes land
//! in the overlay upper layer. Unsupported compressors (lzma, lzo, xz, zstd)
//! are rejected with `NotSupported` instead of misdecoded.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::block::{self, BlockDevice};
use crate::vfs::{FileSystem, InodeRef, StatFs, next_fs_id};

mod deflate;
mod inode;
mod lz4;

#[cfg(test)]
mod tests;

pub use inode::SquashFsInode;

/// On-disk superblock size in bytes.
const SUPERBLOCK_SIZE: usize = 96;
/// SquashFS 4.0 little-endian magic ("hsqs").
const MAGIC: u32 = 0x7371_7368;
/// Uncompressed metadata block size.
pub(crate) const METADATA_SIZE: usize = 8192;
/// Metadata header bit: block stored uncompressed when set.
const META_UNCOMPRESSED: u16 = 1 << 15;
/// Data block list bit: block stored uncompressed when set.
pub(crate) const DATA_UNCOMPRESSED: u32 = 1 << 24;
/// Fragment sentinel meaning "no fragment".
pub(crate) const NO_FRAGMENT: u32 = 0xffff_ffff;
/// Compression identifiers.
const COMP_GZIP: u16 = 1;
const COMP_LZ4: u16 = 5;
/// Maximum cached metadata blocks (8 MiB) and fragment blocks.
const META_CACHE_BLOCKS: usize = 1024;
const FRAGMENT_CACHE_BLOCKS: usize = 32;
/// Maximum cached directory entry lists.
const DIR_CACHE_ENTRIES: usize = 1024;
/// Maximum directory listing bytes accepted for one directory.
const MAX_DIRECTORY_BYTES: u64 = 16 * 1024 * 1024;
/// File type / permission bits shared with the VFS layer.
pub(crate) const S_IFDIR: u32 = 0o040000;
pub(crate) const S_IFREG: u32 = 0o100000;
pub(crate) const S_IFLNK: u32 = 0o120000;
pub(crate) const S_IFBLK: u32 = 0o060000;
pub(crate) const S_IFCHR: u32 = 0o020000;
pub(crate) const S_IFIFO: u32 = 0o010000;
pub(crate) const S_IFSOCK: u32 = 0o140000;

struct CachedBlock {
    data: Arc<Vec<u8>>,
    next: u64,
}

struct MetaCache {
    map: BTreeMap<u64, CachedBlock>,
    order: VecDeque<u64>,
}

impl MetaCache {
    fn new() -> Self {
        Self {
            map: BTreeMap::new(),
            order: VecDeque::new(),
        }
    }
}

struct DirCache {
    map: BTreeMap<(u32, u16), Arc<Vec<ChildEntry>>>,
    order: VecDeque<(u32, u16)>,
}

impl DirCache {
    fn new() -> Self {
        Self {
            map: BTreeMap::new(),
            order: VecDeque::new(),
        }
    }
}

struct FragmentCache {
    map: BTreeMap<u32, Arc<Vec<u8>>>,
    order: VecDeque<u32>,
}

impl FragmentCache {
    fn new() -> Self {
        Self {
            map: BTreeMap::new(),
            order: VecDeque::new(),
        }
    }
}

/// Shared immutable state for every inode of one SquashFS mount.
pub(crate) struct SquashContext {
    pub(crate) device: Arc<dyn BlockDevice>,
    pub(crate) fs_id: u64,
    pub(crate) block_size: u32,
    pub(crate) compression: u16,
    pub(crate) inode_table: u64,
    pub(crate) dir_table: u64,
    pub(crate) fragment_table: u64,
    pub(crate) id_table: u64,
    pub(crate) fragment_count: u32,
    pub(crate) id_count: u16,
    pub(crate) bytes_used: u64,
    /// Preloaded uid/gid table entries (indexed by inode uid/gid index).
    ids: Vec<u32>,
    /// Preloaded absolute metadata block pointers of the fragment table.
    fragment_pointers: Vec<u64>,
    meta_cache: SpinLock<MetaCache>,
    fragment_cache: SpinLock<FragmentCache>,
    dir_cache: SpinLock<DirCache>,
}

impl SquashContext {
    /// Read `out.len()` raw image bytes at arbitrary byte offset.
    pub(crate) fn read_image(&self, offset: u64, out: &mut [u8]) -> KernelResult<()> {
        if out.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(out.len() as u64)
            .ok_or(KernelError::InvalidArgument)?;
        if end > self.bytes_used {
            return Err(KernelError::Corrupted);
        }
        let within = (offset % 512) as usize;
        if within == 0 && out.len().is_multiple_of(512) {
            return block::read_sectors(self.device.as_ref(), offset / 512, out);
        }
        let total = within + out.len();
        let sectors = total.div_ceil(512);
        let mut scratch = Vec::new();
        scratch
            .try_reserve_exact(sectors * 512)
            .map_err(|_| KernelError::NoMemory)?;
        scratch.resize(sectors * 512, 0);
        block::read_sectors(self.device.as_ref(), offset / 512, &mut scratch)?;
        out.copy_from_slice(&scratch[within..within + out.len()]);
        Ok(())
    }

    fn decompress(&self, input: &[u8], max_out: usize) -> KernelResult<Vec<u8>> {
        match self.compression {
            COMP_GZIP => deflate::decompress_zlib(input, max_out),
            COMP_LZ4 => lz4::decompress_lz4(input, max_out),
            _ => Err(KernelError::NotSupported),
        }
    }

    /// Load and decompress one metadata block stored at absolute `offset`.
    pub(crate) fn load_metadata_block(&self, offset: u64) -> KernelResult<(Arc<Vec<u8>>, u64)> {
        {
            let cache = self.meta_cache.lock();
            if let Some(entry) = cache.map.get(&offset) {
                return Ok((Arc::clone(&entry.data), entry.next));
            }
        }
        let mut header_bytes = [0u8; 2];
        self.read_image(offset, &mut header_bytes)?;
        let header = u16::from_le_bytes(header_bytes);
        let raw_len = usize::from(header & 0x7fff);
        if raw_len == 0 || raw_len > METADATA_SIZE {
            return Err(KernelError::Corrupted);
        }
        let mut raw = Vec::new();
        raw.try_reserve_exact(raw_len)
            .map_err(|_| KernelError::NoMemory)?;
        raw.resize(raw_len, 0);
        self.read_image(offset + 2, &mut raw)?;
        let data = if header & META_UNCOMPRESSED != 0 {
            raw
        } else {
            let decompressed = self.decompress(&raw, METADATA_SIZE)?;
            if decompressed.is_empty() || decompressed.len() > METADATA_SIZE {
                return Err(KernelError::Corrupted);
            }
            decompressed
        };
        let data = Arc::new(data);
        let next = offset + 2 + raw_len as u64;
        let mut cache = self.meta_cache.lock();
        if !cache.map.contains_key(&offset) {
            while cache.map.len() >= META_CACHE_BLOCKS {
                if let Some(victim) = cache.order.pop_front() {
                    cache.map.remove(&victim);
                } else {
                    break;
                }
            }
            cache.order.push_back(offset);
            cache.map.insert(
                offset,
                CachedBlock {
                    data: Arc::clone(&data),
                    next,
                },
            );
        }
        Ok((data, next))
    }

    /// Look up one uid/gid index in the id table.
    pub(crate) fn lookup_id(&self, index: u16) -> KernelResult<u32> {
        self.ids
            .get(usize::from(index))
            .copied()
            .ok_or(KernelError::Corrupted)
    }

    fn fragment_entry(&self, index: u32) -> KernelResult<(u64, u32)> {
        if index >= self.fragment_count {
            return Err(KernelError::Corrupted);
        }
        let per_block = METADATA_SIZE / 16;
        let pointer_index = index as usize / per_block;
        let block_pointer = *self
            .fragment_pointers
            .get(pointer_index)
            .ok_or(KernelError::Corrupted)?;
        let (block, _) = self.load_metadata_block(block_pointer)?;
        let entry = index as usize % per_block;
        let start = entry * 16;
        let bytes = block.get(start..start + 16).ok_or(KernelError::Corrupted)?;
        let data_block = u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let size = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        Ok((data_block, size))
    }

    /// Read and decompress the data of fragment `index`.
    pub(crate) fn read_fragment(&self, index: u32) -> KernelResult<Arc<Vec<u8>>> {
        {
            let cache = self.fragment_cache.lock();
            if let Some(data) = cache.map.get(&index) {
                return Ok(Arc::clone(data));
            }
        }
        let (start, size_field) = self.fragment_entry(index)?;
        let raw_len =
            usize::try_from(size_field & 0x00ff_ffff).map_err(|_| KernelError::Corrupted)?;
        if raw_len == 0 || raw_len as u64 > self.block_size as u64 * 2 {
            return Err(KernelError::Corrupted);
        }
        let mut raw = Vec::new();
        raw.try_reserve_exact(raw_len)
            .map_err(|_| KernelError::NoMemory)?;
        raw.resize(raw_len, 0);
        self.read_image(start, &mut raw)?;
        let data = if size_field & DATA_UNCOMPRESSED != 0 {
            if raw_len > self.block_size as usize {
                return Err(KernelError::Corrupted);
            }
            raw
        } else {
            let decompressed = self.decompress(&raw, self.block_size as usize)?;
            if decompressed.is_empty() || decompressed.len() > self.block_size as usize {
                return Err(KernelError::Corrupted);
            }
            decompressed
        };
        let data = Arc::new(data);
        let mut cache = self.fragment_cache.lock();
        if !cache.map.contains_key(&index) {
            while cache.map.len() >= FRAGMENT_CACHE_BLOCKS {
                if let Some(victim) = cache.order.pop_front() {
                    cache.map.remove(&victim);
                } else {
                    break;
                }
            }
            cache.order.push_back(index);
            cache.map.insert(index, Arc::clone(&data));
        }
        Ok(data)
    }

    /// Read a data block given its compressed location and block-list entry.
    pub(crate) fn read_data_block(&self, offset: u64, size_field: u32) -> KernelResult<Vec<u8>> {
        let raw_len =
            usize::try_from(size_field & 0x00ff_ffff).map_err(|_| KernelError::Corrupted)?;
        if raw_len == 0 {
            return Ok(vec![0u8; self.block_size as usize]);
        }
        let mut raw = Vec::new();
        raw.try_reserve_exact(raw_len)
            .map_err(|_| KernelError::NoMemory)?;
        raw.resize(raw_len, 0);
        self.read_image(offset, &mut raw)?;
        let data = if size_field & DATA_UNCOMPRESSED != 0 {
            if raw_len > self.block_size as usize {
                return Err(KernelError::Corrupted);
            }
            raw
        } else {
            let decompressed = self.decompress(&raw, self.block_size as usize)?;
            if decompressed.is_empty() || decompressed.len() > self.block_size as usize {
                return Err(KernelError::Corrupted);
            }
            decompressed
        };
        Ok(data)
    }
}

/// Cursor over a SquashFS metadata stream spanning metadata blocks.
pub(crate) struct MetaStream<'a> {
    ctx: &'a SquashContext,
    block_abs: u64,
    next_abs: u64,
    offset: usize,
    block: Option<Arc<Vec<u8>>>,
}

impl<'a> MetaStream<'a> {
    pub(crate) fn new(ctx: &'a SquashContext, block_abs: u64, offset: usize) -> Self {
        Self {
            ctx,
            block_abs,
            next_abs: block_abs,
            offset,
            block: None,
        }
    }

    fn ensure(&mut self) -> KernelResult<&[u8]> {
        if self.block.is_none() {
            let (data, next) = self.ctx.load_metadata_block(self.block_abs)?;
            self.next_abs = next;
            self.block = Some(data);
        }
        let current = self.block.as_ref().ok_or(KernelError::Corrupted)?;
        Ok(current.as_slice())
    }

    pub(crate) fn read_exact(&mut self, mut out: &mut [u8]) -> KernelResult<()> {
        while !out.is_empty() {
            let current_len = self.ensure()?.len();
            if self.offset >= current_len {
                return Err(KernelError::Corrupted);
            }
            let available = current_len - self.offset;
            let take = core::cmp::min(available, out.len());
            let data = self.block.as_ref().ok_or(KernelError::Corrupted)?;
            let source = data
                .get(self.offset..self.offset + take)
                .ok_or(KernelError::Corrupted)?;
            out[..take].copy_from_slice(source);
            out = &mut out[take..];
            self.offset += take;
            if self.offset >= current_len {
                self.block_abs = self.next_abs;
                self.offset = 0;
                self.block = None;
            }
        }
        Ok(())
    }

    pub(crate) fn read_vec(&mut self, length: usize) -> KernelResult<Vec<u8>> {
        let mut data = Vec::new();
        data.try_reserve_exact(length)
            .map_err(|_| KernelError::NoMemory)?;
        data.resize(length, 0);
        self.read_exact(&mut data)?;
        Ok(data)
    }
}

fn load_ids(ctx: &SquashContext) -> KernelResult<Vec<u32>> {
    let count = usize::from(ctx.id_count);
    if count == 0 {
        return Ok(Vec::new());
    }
    let per_block = METADATA_SIZE / 4;
    let blocks = count.div_ceil(per_block);
    let mut pointers = Vec::new();
    pointers
        .try_reserve_exact(blocks * 8)
        .map_err(|_| KernelError::NoMemory)?;
    pointers.resize(blocks * 8, 0);
    ctx.read_image(ctx.id_table, &mut pointers)?;
    let mut ids = Vec::new();
    ids.try_reserve_exact(count)
        .map_err(|_| KernelError::NoMemory)?;
    for block_index in 0..blocks {
        let at = block_index * 8;
        let pointer = u64::from_le_bytes([
            pointers[at],
            pointers[at + 1],
            pointers[at + 2],
            pointers[at + 3],
            pointers[at + 4],
            pointers[at + 5],
            pointers[at + 6],
            pointers[at + 7],
        ]);
        if pointer >= ctx.bytes_used {
            return Err(KernelError::Corrupted);
        }
        let (block, _) = ctx.load_metadata_block(pointer)?;
        let take = core::cmp::min(per_block, count - ids.len());
        for entry in 0..take {
            let start = entry * 4;
            let bytes = block.get(start..start + 4).ok_or(KernelError::Corrupted)?;
            ids.push(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
        }
    }
    Ok(ids)
}

fn load_fragment_pointers(ctx: &SquashContext) -> KernelResult<Vec<u64>> {
    let count = ctx.fragment_count as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let per_block = METADATA_SIZE / 16;
    let blocks = count.div_ceil(per_block);
    let mut raw = Vec::new();
    raw.try_reserve_exact(blocks * 8)
        .map_err(|_| KernelError::NoMemory)?;
    raw.resize(blocks * 8, 0);
    ctx.read_image(ctx.fragment_table, &mut raw)?;
    let mut pointers = Vec::new();
    pointers
        .try_reserve_exact(blocks)
        .map_err(|_| KernelError::NoMemory)?;
    for index in 0..blocks {
        let at = index * 8;
        let pointer = u64::from_le_bytes([
            raw[at],
            raw[at + 1],
            raw[at + 2],
            raw[at + 3],
            raw[at + 4],
            raw[at + 5],
            raw[at + 6],
            raw[at + 7],
        ]);
        if pointer >= ctx.bytes_used {
            return Err(KernelError::Corrupted);
        }
        pointers.push(pointer);
    }
    Ok(pointers)
}

fn u16_at(bytes: &[u8], offset: usize) -> KernelResult<u16> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or(KernelError::Corrupted)?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> KernelResult<u32> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or(KernelError::Corrupted)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn u64_at(bytes: &[u8], offset: usize) -> KernelResult<u64> {
    let slice = bytes
        .get(offset..offset + 8)
        .ok_or(KernelError::Corrupted)?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

/// Parsed inode kinds used by [`SquashFsInode`].
#[derive(Clone, Debug)]
pub(crate) enum InodeKind {
    Dir(DirData),
    File(FileData),
    Symlink(String),
    Device { rdev: u64 },
    Other,
}

#[derive(Clone, Debug)]
pub(crate) struct DirData {
    pub(crate) start_block: u32,
    pub(crate) offset: u16,
    pub(crate) payload_bytes: u64,
    pub(crate) parent: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct FileData {
    pub(crate) start_block: u64,
    pub(crate) size: u64,
    pub(crate) fragment: Option<u32>,
    pub(crate) fragment_offset: u32,
    pub(crate) blocks: Vec<u32>,
    pub(crate) block_offsets: Vec<u64>,
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedInode {
    pub(crate) inode_number: u32,
    pub(crate) mode: u32,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) nlink: u32,
    pub(crate) mtime: i64,
    pub(crate) kind: InodeKind,
}

/// One directory entry as stored in the SquashFS directory stream.
#[derive(Clone, Debug)]
pub(crate) struct ChildEntry {
    pub(crate) name: alloc::string::String,
    pub(crate) reference: u64,
    pub(crate) inode_number: u32,
    pub(crate) file_type_bits: u32,
}

impl SquashContext {
    /// Parse an inode at `(block_offset << 16) | offset`.
    pub(crate) fn parse_inode(&self, reference: u64) -> KernelResult<ParsedInode> {
        let block_rel = reference >> 16;
        let offset = (reference & 0xffff) as usize;
        let block_abs = self
            .inode_table
            .checked_add(block_rel)
            .ok_or(KernelError::Corrupted)?;
        let mut stream = MetaStream::new(self, block_abs, offset);
        let mut header = [0u8; 16];
        stream.read_exact(&mut header)?;
        let inode_type = u16_at(&header, 0)?;
        let permissions = u32::from(u16_at(&header, 2)? & 0o7777);
        let uid_index = u16_at(&header, 4)?;
        let gid_index = u16_at(&header, 6)?;
        let mtime = i64::from(u32_at(&header, 8)?);
        let inode_number = u32_at(&header, 12)?;
        let uid = self.lookup_id(uid_index)?;
        let gid = self.lookup_id(gid_index)?;

        let (type_bits, nlink, kind) = match inode_type {
            1 | 8 => {
                let (start_block, file_size, dir_offset, parent, nlink) = if inode_type == 1 {
                    let mut fields = [0u8; 16];
                    stream.read_exact(&mut fields)?;
                    (
                        u32_at(&fields, 0)?,
                        u64::from(u16_at(&fields, 8)?),
                        u16_at(&fields, 10)?,
                        u32_at(&fields, 12)?,
                        u32_at(&fields, 4)?,
                    )
                } else {
                    let mut fields = [0u8; 24];
                    stream.read_exact(&mut fields)?;
                    (
                        u32_at(&fields, 8)?,
                        u64::from(u32_at(&fields, 4)?),
                        u16_at(&fields, 18)?,
                        u32_at(&fields, 12)?,
                        u32_at(&fields, 0)?,
                    )
                };
                let payload_bytes = file_size.saturating_sub(3);
                if payload_bytes > MAX_DIRECTORY_BYTES {
                    return Err(KernelError::Corrupted);
                }
                let nlink = if nlink == 0 { 2 } else { nlink };
                (
                    S_IFDIR,
                    nlink,
                    InodeKind::Dir(DirData {
                        start_block,
                        offset: dir_offset,
                        payload_bytes,
                        parent,
                    }),
                )
            }
            2 | 9 => {
                let (start_block, file_size, fragment, fragment_offset, nlink, block_fields) =
                    if inode_type == 2 {
                        let mut fields = [0u8; 16];
                        stream.read_exact(&mut fields)?;
                        (
                            u64::from(u32_at(&fields, 0)?),
                            u64::from(u32_at(&fields, 12)?),
                            u32_at(&fields, 4)?,
                            u32_at(&fields, 8)?,
                            1u32,
                            0usize,
                        )
                    } else {
                        // Extended regular inode: 8+8+8+4+4+4+4 = 40 bytes of
                        // fields before the block list.
                        let mut fields = [0u8; 40];
                        stream.read_exact(&mut fields)?;
                        (
                            u64_at(&fields, 0)?,
                            u64_at(&fields, 8)?,
                            u32_at(&fields, 28)?,
                            u32_at(&fields, 32)?,
                            u32_at(&fields, 24)?,
                            0usize,
                        )
                    };
                let _ = block_fields;
                let block_size = u64::from(self.block_size);
                let total_blocks = if file_size == 0 {
                    0u64
                } else {
                    file_size.div_ceil(block_size)
                };
                let fragment = if fragment == NO_FRAGMENT {
                    None
                } else {
                    Some(fragment)
                };
                let data_blocks = total_blocks - u64::from(fragment.is_some());
                if data_blocks > 1_000_000 {
                    return Err(KernelError::Corrupted);
                }
                let block_count =
                    usize::try_from(data_blocks).map_err(|_| KernelError::Corrupted)?;
                let mut blocks = Vec::new();
                blocks
                    .try_reserve_exact(block_count)
                    .map_err(|_| KernelError::NoMemory)?;
                for _ in 0..block_count {
                    let mut word = [0u8; 4];
                    stream.read_exact(&mut word)?;
                    blocks.push(u32::from_le_bytes(word));
                }
                let mut block_offsets = Vec::new();
                block_offsets
                    .try_reserve_exact(block_count)
                    .map_err(|_| KernelError::NoMemory)?;
                let mut offset = 0u64;
                for &field in &blocks {
                    block_offsets.push(offset);
                    offset = offset
                        .checked_add(u64::from(field & 0x00ff_ffff))
                        .ok_or(KernelError::Corrupted)?;
                }
                (
                    S_IFREG,
                    if nlink == 0 { 1 } else { nlink },
                    InodeKind::File(FileData {
                        start_block,
                        size: file_size,
                        fragment,
                        fragment_offset,
                        blocks,
                        block_offsets,
                    }),
                )
            }
            3 | 10 => {
                let mut fields = [0u8; 8];
                stream.read_exact(&mut fields)?;
                let nlink = u32_at(&fields, 0)?;
                let size = u32_at(&fields, 4)?;
                if size > 4096 {
                    return Err(KernelError::Corrupted);
                }
                let target_bytes = stream.read_vec(size as usize)?;
                let target = String::from_utf8(target_bytes).map_err(|_| KernelError::Corrupted)?;
                (
                    S_IFLNK,
                    if nlink == 0 { 1 } else { nlink },
                    InodeKind::Symlink(target),
                )
            }
            4 | 5 => {
                let mut fields = [0u8; 8];
                stream.read_exact(&mut fields)?;
                let nlink = u32_at(&fields, 0)?;
                let rdev = u32_at(&fields, 4)?;
                let bits = if inode_type == 4 { S_IFBLK } else { S_IFCHR };
                (
                    bits,
                    if nlink == 0 { 1 } else { nlink },
                    InodeKind::Device {
                        rdev: u64::from(rdev),
                    },
                )
            }
            6 | 7 => {
                let mut fields = [0u8; 4];
                stream.read_exact(&mut fields)?;
                let nlink = u32_at(&fields, 0)?;
                let bits = if inode_type == 6 { S_IFIFO } else { S_IFSOCK };
                (bits, if nlink == 0 { 1 } else { nlink }, InodeKind::Other)
            }
            _ => return Err(KernelError::NotSupported),
        };
        Ok(ParsedInode {
            inode_number,
            mode: type_bits | permissions,
            uid,
            gid,
            nlink,
            mtime,
            kind,
        })
    }

    /// Parse (or reuse) the directory entry list of a directory inode.
    pub(crate) fn read_dir_entries(&self, dir: &DirData) -> KernelResult<Arc<Vec<ChildEntry>>> {
        let key = (dir.start_block, dir.offset);
        {
            let cache = self.dir_cache.lock();
            if let Some(entries) = cache.map.get(&key) {
                return Ok(Arc::clone(entries));
            }
        }
        if dir.payload_bytes == 0 {
            return Ok(Arc::new(Vec::new()));
        }
        let block_abs = self
            .dir_table
            .checked_add(u64::from(dir.start_block))
            .ok_or(KernelError::Corrupted)?;
        let mut stream = MetaStream::new(self, block_abs, usize::from(dir.offset));
        let mut remaining = dir.payload_bytes;
        let mut entries = Vec::new();
        while remaining > 0 {
            if remaining < 12 {
                return Err(KernelError::Corrupted);
            }
            let mut header = [0u8; 12];
            stream.read_exact(&mut header)?;
            remaining -= 12;
            let count = u32_at(&header, 0)?;
            let start_block = u32_at(&header, 4)?;
            let inode_base = u32_at(&header, 8)?;
            if count > 65_535 {
                return Err(KernelError::Corrupted);
            }
            for _ in 0..=count {
                if remaining < 8 {
                    return Err(KernelError::Corrupted);
                }
                let mut entry = [0u8; 8];
                stream.read_exact(&mut entry)?;
                remaining -= 8;
                let offset = u16_at(&entry, 0)?;
                let delta = i16::from_le_bytes([entry[2], entry[3]]);
                let entry_type = u16_at(&entry, 4)?;
                let name_size = usize::from(u16_at(&entry, 6)?) + 1;
                if name_size == 0 || name_size > 256 || remaining < name_size as u64 {
                    return Err(KernelError::Corrupted);
                }
                let name_bytes = stream.read_vec(name_size)?;
                remaining -= name_size as u64;
                let name = String::from_utf8(name_bytes).map_err(|_| KernelError::Corrupted)?;
                let inode_number_i64 = i64::from(inode_base) + i64::from(delta);
                if inode_number_i64 <= 0 || inode_number_i64 > i64::from(u32::MAX) {
                    return Err(KernelError::Corrupted);
                }
                let file_type_bits = match entry_type {
                    1 | 8 => S_IFDIR,
                    2 | 9 => S_IFREG,
                    3 | 10 => S_IFLNK,
                    4 | 11 => S_IFBLK,
                    5 | 12 => S_IFCHR,
                    6 | 13 => S_IFIFO,
                    7 | 14 => S_IFSOCK,
                    _ => return Err(KernelError::Corrupted),
                };
                entries.push(ChildEntry {
                    name,
                    reference: (u64::from(start_block) << 16) | u64::from(offset),
                    inode_number: inode_number_i64 as u32,
                    file_type_bits,
                });
            }
        }
        let entries = Arc::new(entries);
        let mut cache = self.dir_cache.lock();
        if !cache.map.contains_key(&key) {
            while cache.map.len() >= DIR_CACHE_ENTRIES {
                if let Some(victim) = cache.order.pop_front() {
                    cache.map.remove(&victim);
                } else {
                    break;
                }
            }
            cache.order.push_back(key);
            cache.map.insert(key, Arc::clone(&entries));
        }
        Ok(entries)
    }
}

/// A mounted SquashFS 4.0 filesystem.
pub struct SquashFs {
    ctx: Arc<SquashContext>,
    root: InodeRef,
}

impl SquashFs {
    /// Mount the SquashFS image stored in `device`.
    pub fn new(device: Arc<dyn BlockDevice>) -> KernelResult<Self> {
        let fs_id = next_fs_id();
        let mut bootstrap = [0u8; 512];
        block::read_sectors(device.as_ref(), 0, &mut bootstrap)?;
        let mut superblock = [0u8; SUPERBLOCK_SIZE];
        superblock.copy_from_slice(&bootstrap[..SUPERBLOCK_SIZE]);
        if u32_at(&superblock, 0)? != MAGIC {
            return Err(KernelError::Corrupted);
        }
        let block_size = u32_at(&superblock, 12)?;
        let compression = u16_at(&superblock, 20)?;
        let block_log = u16_at(&superblock, 22)?;
        let id_count = u16_at(&superblock, 26)?;
        let major = u16_at(&superblock, 28)?;
        if major != 4 {
            return Err(KernelError::NotSupported);
        }
        if compression != COMP_GZIP && compression != COMP_LZ4 {
            return Err(KernelError::NotSupported);
        }
        if block_size == 0
            || !block_size.is_power_of_two()
            || (1u32 << block_log) != block_size
            || !(4096..=1024 * 1024).contains(&block_size)
        {
            return Err(KernelError::Corrupted);
        }
        let root_ref = u64_at(&superblock, 32)?;
        let bytes_used = u64_at(&superblock, 40)?;
        let id_table = u64_at(&superblock, 48)?;
        let inode_table = u64_at(&superblock, 64)?;
        let dir_table = u64_at(&superblock, 72)?;
        let fragment_table = u64_at(&superblock, 80)?;
        let fragment_count = u32_at(&superblock, 16)?;
        if bytes_used < SUPERBLOCK_SIZE as u64
            || bytes_used > 1 << 50
            || inode_table >= bytes_used
            || dir_table >= bytes_used
        {
            return Err(KernelError::Corrupted);
        }
        if fragment_count > 0 && (fragment_table == 0 || fragment_table >= bytes_used) {
            return Err(KernelError::Corrupted);
        }
        if id_count > 0 && (id_table == 0 || id_table >= bytes_used) {
            return Err(KernelError::Corrupted);
        }
        let mut ctx = SquashContext {
            device,
            fs_id,
            block_size,
            compression,
            inode_table,
            dir_table,
            fragment_table,
            id_table,
            fragment_count,
            id_count,
            bytes_used,
            ids: Vec::new(),
            fragment_pointers: Vec::new(),
            meta_cache: SpinLock::new(MetaCache::new()),
            fragment_cache: SpinLock::new(FragmentCache::new()),
            dir_cache: SpinLock::new(DirCache::new()),
        };
        ctx.ids = load_ids(&ctx)?;
        ctx.fragment_pointers = load_fragment_pointers(&ctx)?;
        let ctx = Arc::new(ctx);
        let parsed = ctx.parse_inode(root_ref)?;
        if !matches!(parsed.kind, InodeKind::Dir(_)) {
            return Err(KernelError::Corrupted);
        }
        let root = Arc::new(SquashFsInode::new(Arc::clone(&ctx), parsed)) as InodeRef;
        Ok(Self { ctx, root })
    }

    /// Mounted root inode.
    pub fn root(&self) -> InodeRef {
        Arc::clone(&self.root)
    }

    /// Filesystem instance identifier.
    pub fn fs_id(&self) -> u64 {
        self.ctx.fs_id
    }

    /// Logical data block size.
    pub fn block_size(&self) -> u32 {
        self.ctx.block_size
    }
}

impl FileSystem for SquashFs {
    fn name(&self) -> &'static str {
        "squashfs"
    }

    fn mount(&self, _source: &str, flags: crate::mount::MountFlags) -> KernelResult<InodeRef> {
        if !flags.contains(crate::mount::MountFlags::RDONLY) {
            return Err(KernelError::Abi(Errno::EROFS));
        }
        Ok(Arc::clone(&self.root))
    }

    fn statfs(&self) -> KernelResult<StatFs> {
        Ok(StatFs {
            block_size: self.ctx.block_size,
            blocks: self.ctx.bytes_used.div_ceil(u64::from(self.ctx.block_size)),
            blocks_free: 0,
            blocks_available: 0,
            files: 0,
            files_free: 0,
            name_len: 255,
        })
    }
}
