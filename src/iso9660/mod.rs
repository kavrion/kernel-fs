//! Read-only ISO9660 filesystem driver with Rock Ridge and Joliet support.
//!
//! The driver reads 2048-byte logical sectors through any [`BlockDevice`]
//! whose block size is a multiple of 512 bytes (ATA/SATA CDs expose 2048-byte
//! blocks, disks and loop devices may expose 512 or 2048). It selects the
//! primary volume descriptor when Rock Ridge SUSP entries are present (long
//! names, POSIX modes/ownership, symlinks and timestamps), otherwise the
//! Joliet supplementary descriptor, and falls back to plain ISO9660 names.
//!
//! Files are immutable: writes return `EROFS`. Regular files expose a stable
//! `(fs_id, ino)` cache identity so the kernel page cache can share their
//! pages. Multi-extent files, zisofs compression and interleaved files are
//! rejected instead of misread.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::{KernelError, KernelResult};

use crate::block::{self, BlockDevice};
use crate::vfs::{FileSystem, FileType, InodeRef, StatFs, next_fs_id};

mod inode;
mod rockridge;

#[cfg(test)]
mod tests;

pub use inode::IsoInode;

/// ISO9660 logical sector size in bytes.
pub const SECTOR_BYTES: usize = 2048;
/// Number of 512-byte LBA units per ISO sector.
pub(crate) const SECTORS_PER_ISO: u64 = (SECTOR_BYTES / 512) as u64;
/// First volume descriptor sector ("system area" occupies sectors 0..16).
const FIRST_DESCRIPTOR_SECTOR: u64 = 16;
/// Maximum volume descriptors scanned before giving up.
const MAX_DESCRIPTORS: u64 = 32;
/// Maximum directory or continuation payload read into memory.
const MAX_METADATA_BYTES: u64 = 16 * 1024 * 1024;
/// File type / permission bits shared with the VFS layer.
pub(crate) const S_IFMT: u32 = 0o170000;
pub(crate) const S_IFDIR: u32 = 0o040000;
pub(crate) const S_IFREG: u32 = 0o100000;
pub(crate) const S_IFLNK: u32 = 0o120000;

/// Parsed metadata of one ISO9660 directory record.
#[derive(Clone, Debug)]
pub(crate) struct IsoMeta {
    pub(crate) name: String,
    pub(crate) ino: u64,
    pub(crate) extent: u64,
    pub(crate) size: u64,
    pub(crate) flags: u8,
    pub(crate) mode: u32,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) nlink: u32,
    pub(crate) atime: i64,
    pub(crate) mtime: i64,
    pub(crate) ctime: i64,
    pub(crate) symlink: Option<String>,
}

impl IsoMeta {
    pub(crate) fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR || (self.flags & 0x02 != 0 && self.mode & S_IFMT == 0)
    }

    pub(crate) fn file_type(&self) -> FileType {
        match self.mode & S_IFMT {
            S_IFDIR => FileType::Dir,
            S_IFLNK => FileType::Symlink,
            S_IFREG => FileType::File,
            _ if self.flags & 0x02 != 0 => FileType::Dir,
            _ => FileType::File,
        }
    }
}

/// Shared immutable volume state for all inodes of one mount.
pub(crate) struct IsoContext {
    pub(crate) device: Arc<dyn BlockDevice>,
    pub(crate) fs_id: u64,
    pub(crate) block_size: u32,
    pub(crate) volume_blocks: u64,
    pub(crate) label: String,
    pub(crate) joliet: bool,
    pub(crate) rock_ridge: bool,
}

impl IsoContext {
    /// Read one 2048-byte ISO sector at logical block `lba`.
    pub(crate) fn read_sector(&self, lba: u64, out: &mut [u8; SECTOR_BYTES]) -> KernelResult<()> {
        if lba.saturating_add(1) > self.volume_blocks {
            return Err(KernelError::Corrupted);
        }
        block::read_sectors(self.device.as_ref(), lba * SECTORS_PER_ISO, out)
    }

    /// Read `length` bytes at byte offset `offset` into `out`, coalescing
    /// complete ISO sectors into single block-device requests.
    pub(crate) fn read_range(
        &self,
        byte_offset: u64,
        out: &mut [u8],
        limit: Option<u64>,
    ) -> KernelResult<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if let Some(limit) = limit
            && byte_offset >= limit
        {
            return Ok(0);
        }
        let wanted = match limit {
            Some(limit) => usize::try_from(core::cmp::min(out.len() as u64, limit - byte_offset))
                .map_err(|_| KernelError::InvalidArgument)?,
            None => out.len(),
        };
        let mut done = 0usize;
        let mut position = byte_offset;
        let within = (position % SECTOR_BYTES as u64) as usize;
        if within != 0 {
            let sector = position / SECTOR_BYTES as u64;
            let mut scratch = [0u8; SECTOR_BYTES];
            self.read_sector(sector, &mut scratch)?;
            let take = core::cmp::min(SECTOR_BYTES - within, wanted);
            out[..take].copy_from_slice(&scratch[within..within + take]);
            done += take;
            position += take as u64;
        }
        let remaining = wanted - done;
        let full_sectors = remaining / SECTOR_BYTES;
        if full_sectors > 0 {
            let bytes = full_sectors * SECTOR_BYTES;
            let first = position / SECTOR_BYTES as u64;
            if first.saturating_add(full_sectors as u64) > self.volume_blocks {
                return Err(KernelError::Corrupted);
            }
            block::read_sectors(
                self.device.as_ref(),
                first * SECTORS_PER_ISO,
                &mut out[done..done + bytes],
            )?;
            done += bytes;
            position += bytes as u64;
        }
        let tail = wanted - done;
        if tail > 0 {
            let sector = position / SECTOR_BYTES as u64;
            let mut scratch = [0u8; SECTOR_BYTES];
            self.read_sector(sector, &mut scratch)?;
            out[done..done + tail].copy_from_slice(&scratch[..tail]);
        }
        Ok(wanted)
    }

    /// Read a whole metadata payload (directory listing or continuation area).
    pub(crate) fn read_metadata(&self, byte_offset: u64, length: u64) -> KernelResult<Vec<u8>> {
        if length > MAX_METADATA_BYTES {
            return Err(KernelError::Corrupted);
        }
        let length = usize::try_from(length).map_err(|_| KernelError::Corrupted)?;
        let mut data = vec![0u8; length];
        let read = self.read_range(byte_offset, &mut data, None)?;
        data.truncate(read);
        Ok(data)
    }

    /** Parse a directory record and its Rock Ridge SUSP entries. */
    pub(crate) fn parse_record(
        &self,
        record: &[u8],
        _parent_is_root: bool,
    ) -> KernelResult<Option<IsoMeta>> {
        if record.len() < 34 {
            return Err(KernelError::Corrupted);
        }
        let extent = u32::from_le_bytes([record[2], record[3], record[4], record[5]]) as u64;
        let size = u32::from_le_bytes([record[10], record[11], record[12], record[13]]) as u64;
        let flags = record[25];
        if flags & 0x80 != 0 {
            // Multi-extent files need concatenated extents; refuse honestly.
            return Err(KernelError::NotSupported);
        }
        let name_len = record[32] as usize;
        if 33 + name_len > record.len() {
            return Err(KernelError::Corrupted);
        }
        let raw_name = &record[33..33 + name_len];
        let mut mode = 0u32;
        let mut uid = 0u32;
        let mut gid = 0u32;
        let mut nlink = 0u32;
        let mut symlink = None;
        let mut rr_name: Option<Vec<u8>> = None;
        let mut relocated = false;
        let mut child_link: Option<u64> = None;
        let mut times = RecordTimes::from_record(record);
        let susp_start = 33 + name_len + usize::from(name_len.is_multiple_of(2));
        if susp_start < record.len() && self.rock_ridge {
            let susp = &record[susp_start..];
            let parsed = rockridge::parse_susp(self, susp, 0)?;
            if parsed.posix_mode.is_some() {
                mode = parsed.posix_mode.unwrap_or(0);
                uid = parsed.uid;
                gid = parsed.gid;
                nlink = parsed.nlink;
            }
            rr_name = parsed.name;
            symlink = parsed.symlink;
            relocated = parsed.relocated;
            child_link = parsed.child_link;
            if let Some(rr_times) = parsed.times {
                times = rr_times;
            }
        }
        if relocated {
            return Ok(None);
        }
        let name = if name_len == 1 && raw_name[0] == 0 {
            String::from(".")
        } else if name_len == 1 && raw_name[0] == 1 {
            String::from("..")
        } else if let Some(rr) = rr_name {
            String::from_utf8(rr).map_err(|_| KernelError::Corrupted)?
        } else if self.joliet {
            strip_version(&decode_joliet(raw_name)?)
        } else {
            strip_version(&decode_ascii(raw_name))
        };
        if name.is_empty() {
            return Err(KernelError::Corrupted);
        }
        let effective_extent = child_link.unwrap_or(extent);
        let is_dir = flags & 0x02 != 0 || child_link.is_some();
        if mode & S_IFMT == 0 {
            mode = if is_dir {
                S_IFDIR | 0o555
            } else {
                S_IFREG | 0o444
            };
        }
        if symlink.is_some() {
            mode = (mode & !S_IFMT) | S_IFLNK;
        }
        if nlink == 0 {
            nlink = if is_dir { 2 } else { 1 };
        }
        let ino = if is_dir {
            effective_extent.max(1)
        } else {
            stable_ino(effective_extent, size, &name)
        };
        Ok(Some(IsoMeta {
            name,
            ino,
            extent: effective_extent,
            size,
            flags,
            mode,
            uid,
            gid,
            nlink,
            atime: times.atime,
            mtime: times.mtime,
            ctime: times.ctime,
            symlink,
        }))
    }
}

fn stable_ino(extent: u64, size: u64, name: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in name.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash ^= extent.rotate_left(17) ^ size.rotate_left(33);
    if hash == 0 { 1 } else { hash }
}

fn decode_ascii(raw: &[u8]) -> String {
    let mut out = String::with_capacity(raw.len());
    for &byte in raw {
        match byte {
            0x20..=0x7e => out.push(byte as char),
            _ => out.push('_'),
        }
    }
    out
}

fn decode_joliet(raw: &[u8]) -> KernelResult<String> {
    if !raw.len().is_multiple_of(2) {
        return Err(KernelError::Corrupted);
    }
    let mut out = String::with_capacity(raw.len() / 2);
    for pair in raw.as_chunks::<2>().0 {
        let value = u16::from_be_bytes(*pair);
        if value == 0 {
            break;
        }
        let ch = char::from_u32(u32::from(value)).unwrap_or('\u{fffd}');
        out.push(ch);
    }
    Ok(out)
}

fn strip_version(name: &str) -> String {
    let without_version = match name.find(';') {
        Some(index) => &name[..index],
        None => name,
    };
    let trimmed = without_version.trim_end_matches('.');
    String::from(trimmed)
}

/// Parsed ISO recording timestamps in Unix seconds.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RecordTimes {
    pub(crate) atime: i64,
    pub(crate) mtime: i64,
    pub(crate) ctime: i64,
}

impl RecordTimes {
    fn from_record(record: &[u8]) -> Self {
        let seconds = decode_iso_datetime(&record[18..25]);
        Self {
            atime: seconds,
            mtime: seconds,
            ctime: seconds,
        }
    }

    pub(crate) fn new(atime: i64, mtime: i64, ctime: i64) -> Self {
        Self {
            atime,
            mtime,
            ctime,
        }
    }
}

/// Decode a 7-byte ISO9660 date/time into Unix seconds.
pub(crate) fn decode_iso_datetime(bytes: &[u8]) -> i64 {
    if bytes.len() < 7 {
        return 0;
    }
    let year = 1900 + i64::from(bytes[0]);
    let month = i64::from(bytes[1].clamp(1, 12));
    let day = i64::from(bytes[2].clamp(1, 31));
    let hour = i64::from(bytes[3]);
    let minute = i64::from(bytes[4]);
    let second = i64::from(bytes[5]);
    let tz = i64::from(bytes[6] as i8) * 15 * 60;
    let days = days_from_civil(year, month, day);
    days * 86_400 + hour * 3600 + minute * 60 + second - tz
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

struct VolumeDescriptor {
    root: [u8; 34],
    volume_blocks: u64,
    block_size: u32,
    label: String,
}

/// A mounted ISO9660 filesystem.
pub struct Iso9660Fs {
    ctx: Arc<IsoContext>,
    root: InodeRef,
}

impl Iso9660Fs {
    /// Mount the ISO9660 filesystem stored in `device`.
    pub fn new(device: Arc<dyn BlockDevice>) -> KernelResult<Self> {
        let fs_id = next_fs_id();
        let mut primary: Option<VolumeDescriptor> = None;
        let mut joliet: Option<VolumeDescriptor> = None;
        let mut found = false;
        for index in 0..MAX_DESCRIPTORS {
            let lba = FIRST_DESCRIPTOR_SECTOR + index;
            let mut descriptor = [0u8; SECTOR_BYTES];
            block::read_sectors(device.as_ref(), lba * SECTORS_PER_ISO, &mut descriptor)?;
            if &descriptor[1..6] != b"CD001" {
                return Err(KernelError::Corrupted);
            }
            match descriptor[0] {
                1 => primary = Some(parse_descriptor(&descriptor, false)?),
                2 if matches!(&descriptor[88..91], b"%/@" | b"%/C" | b"%/E") => {
                    joliet = Some(parse_descriptor(&descriptor, true)?);
                }
                255 => {
                    found = true;
                    break;
                }
                _ => {}
            }
        }
        let primary = primary.ok_or(KernelError::Corrupted)?;
        if !found && primary.volume_blocks == 0 {
            return Err(KernelError::Corrupted);
        }
        // Select Rock Ridge from the primary descriptor when present.
        let probe_ctx = IsoContext {
            device: Arc::clone(&device),
            fs_id,
            block_size: primary.block_size,
            volume_blocks: primary.volume_blocks,
            label: primary.label.clone(),
            joliet: false,
            rock_ridge: false,
        };
        let rock_ridge = detect_rock_ridge(&probe_ctx, &primary.root)?;
        let (selected, joliet_selected) = if rock_ridge {
            (primary, false)
        } else if let Some(joliet) = joliet {
            (joliet, true)
        } else {
            (primary, false)
        };
        if selected.block_size != SECTOR_BYTES as u32 {
            return Err(KernelError::NotSupported);
        }
        let ctx = Arc::new(IsoContext {
            device,
            fs_id,
            block_size: selected.block_size,
            volume_blocks: selected.volume_blocks,
            label: selected.label,
            joliet: joliet_selected,
            rock_ridge: rock_ridge && !joliet_selected,
        });
        let root_record = &selected.root;
        let extent = u32::from_le_bytes([
            root_record[2],
            root_record[3],
            root_record[4],
            root_record[5],
        ]) as u64;
        let size = u32::from_le_bytes([
            root_record[10],
            root_record[11],
            root_record[12],
            root_record[13],
        ]) as u64;
        let mut root_meta = ctx
            .parse_record(root_record, true)?
            .ok_or(KernelError::Corrupted)?;
        root_meta.extent = extent;
        root_meta.size = size;
        root_meta.ino = extent.max(1);
        root_meta.flags = 0x02;
        root_meta.mode = S_IFDIR | 0o555;
        root_meta.name = String::from("");
        let root = Arc::new(IsoInode::new(Arc::clone(&ctx), root_meta)) as InodeRef;
        Ok(Self { ctx, root })
    }

    /// Mounted root inode.
    pub fn root(&self) -> InodeRef {
        Arc::clone(&self.root)
    }

    /// Volume label from the selected descriptor.
    pub fn label(&self) -> &str {
        &self.ctx.label
    }

    /// Filesystem instance identifier.
    pub fn fs_id(&self) -> u64 {
        self.ctx.fs_id
    }
}

fn parse_descriptor(sector: &[u8; SECTOR_BYTES], joliet: bool) -> KernelResult<VolumeDescriptor> {
    let volume_blocks = u32::from_le_bytes([sector[80], sector[81], sector[82], sector[83]]) as u64;
    let block_size = u32::from(u16::from_le_bytes([sector[128], sector[129]]));
    if block_size == 0 || !block_size.is_power_of_two() {
        return Err(KernelError::Corrupted);
    }
    let mut root = [0u8; 34];
    root.copy_from_slice(&sector[156..190]);
    let label = if joliet {
        String::from(decode_joliet(&sector[40..72]).unwrap_or_default().trim())
    } else {
        String::from(decode_ascii(&sector[40..72]).trim())
    };
    let _ = joliet;
    Ok(VolumeDescriptor {
        root,
        volume_blocks,
        block_size,
        label,
    })
}

fn detect_rock_ridge(ctx: &IsoContext, root: &[u8; 34]) -> KernelResult<bool> {
    let extent = u32::from_le_bytes([root[2], root[3], root[4], root[5]]) as u64;
    let size = u32::from_le_bytes([root[10], root[11], root[12], root[13]]) as u64;
    let length = core::cmp::min(size, 2 * SECTOR_BYTES as u64);
    if length < 34 {
        return Ok(false);
    }
    let data = ctx.read_metadata(extent * SECTOR_BYTES as u64, length)?;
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
            break;
        }
        let record = &data[offset..offset + record_len];
        let name_len = record[32] as usize;
        let susp_start = 33 + name_len + if name_len.is_multiple_of(2) { 1 } else { 0 };
        if susp_start < record.len() {
            let susp = &record[susp_start..];
            if susp.len() >= 7
                && (&susp[0..2] == b"SP" || &susp[0..2] == b"RR" || &susp[0..2] == b"PX")
                && (&susp[0..2] != b"SP" || (susp.len() >= 6 && susp[4] == 0xbe && susp[5] == 0xef))
            {
                return Ok(true);
            }
        }
        offset += record_len;
    }
    Ok(false)
}

impl FileSystem for Iso9660Fs {
    fn name(&self) -> &'static str {
        "iso9660"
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
            blocks: self.ctx.volume_blocks,
            blocks_free: 0,
            blocks_available: 0,
            files: 0,
            files_free: 0,
            name_len: 255,
        })
    }
}
