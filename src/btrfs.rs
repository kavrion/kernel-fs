//! btrfs on-disk structures and read-only mount probe.
//!
//! X Linux keeps `/` in `@` and `/home` in `@home`; reading those subvolumes
//! requires chunk/root/extent trees and is not implemented yet. This module
//! decodes the superblock prefix and refuses the mount after validation.

use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::vfs::{FileSystem, InodeRef};

/// btrfs superblock magic string.
pub const BTRFS_MAGIC: [u8; 8] = *b"_BHRfS_M";
/// Primary superblock offset (64 KiB).
pub const BTRFS_SUPERBLOCK_OFFSET: usize = 0x10000;
/// Full on-disk superblock size.
pub const BTRFS_SUPERBLOCK_SIZE: usize = 4096;
/// Magic byte offset inside the superblock.
pub const BTRFS_MAGIC_OFFSET: usize = 64;
/// Minimum sector size accepted.
pub const BTRFS_MIN_SECTOR_SIZE: u32 = 4096;
/// Maximum node size accepted.
pub const BTRFS_MAX_NODE_SIZE: u32 = 65536;

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

/// btrfs superblock prefix (200 bytes of the 4096-byte on-disk block).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BtrfsSuperblock {
    pub csum: [u8; 32],
    pub fsid: [u8; 16],
    pub bytenr: u64,
    pub flags: u64,
    pub magic: [u8; 8],
    pub generation: u64,
    pub root: u64,
    pub chunk_root: u64,
    pub log_root: u64,
    pub log_root_transid: u64,
    pub total_bytes: u64,
    pub bytes_used: u64,
    pub root_dir_objectid: u64,
    pub num_devices: u64,
    pub sectorsize: u32,
    pub nodesize: u32,
    pub leafsize: u32,
    pub stripesize: u32,
    pub sys_chunk_array_size: u32,
    /// Alignment padding present in the on-disk structure.
    pub reserved_pad: u32,
    pub chunk_root_generation: u64,
    pub compat_flags: u64,
    pub compat_ro_flags: u64,
    pub incompat_flags: u64,
}

impl Default for BtrfsSuperblock {
    fn default() -> Self {
        Self {
            csum: [0; 32],
            fsid: [0; 16],
            bytenr: 0,
            flags: 0,
            magic: BTRFS_MAGIC,
            generation: 0,
            root: 0,
            chunk_root: 0,
            log_root: 0,
            log_root_transid: 0,
            total_bytes: 0,
            bytes_used: 0,
            root_dir_objectid: 0,
            num_devices: 0,
            sectorsize: BTRFS_MIN_SECTOR_SIZE,
            nodesize: BTRFS_MIN_SECTOR_SIZE,
            leafsize: BTRFS_MIN_SECTOR_SIZE,
            stripesize: BTRFS_MIN_SECTOR_SIZE,
            sys_chunk_array_size: 0,
            reserved_pad: 0,
            chunk_root_generation: 0,
            compat_flags: 0,
            compat_ro_flags: 0,
            incompat_flags: 0,
        }
    }
}

impl BtrfsSuperblock {
    /// Size of the prefix decoded by this struct.
    pub const SIZE: usize = 200;

    /// Decode a superblock prefix and validate its magic.
    pub fn parse(bytes: &[u8]) -> KernelResult<Self> {
        if bytes.len() < Self::SIZE {
            return Err(KernelError::InvalidArgument);
        }
        if bytes[BTRFS_MAGIC_OFFSET..BTRFS_MAGIC_OFFSET + 8] != BTRFS_MAGIC[..] {
            return Err(KernelError::Corrupted);
        }

        let mut csum = [0u8; 32];
        csum.copy_from_slice(&bytes[0..32]);
        let mut fsid = [0u8; 16];
        fsid.copy_from_slice(&bytes[32..48]);
        let mut magic = [0u8; 8];
        magic.copy_from_slice(&bytes[64..72]);

        Ok(Self {
            csum,
            fsid,
            bytenr: read_u64(bytes, 48),
            flags: read_u64(bytes, 56),
            magic,
            generation: read_u64(bytes, 72),
            root: read_u64(bytes, 80),
            chunk_root: read_u64(bytes, 88),
            log_root: read_u64(bytes, 96),
            log_root_transid: read_u64(bytes, 104),
            total_bytes: read_u64(bytes, 112),
            bytes_used: read_u64(bytes, 120),
            root_dir_objectid: read_u64(bytes, 128),
            num_devices: read_u64(bytes, 136),
            sectorsize: read_u32(bytes, 144),
            nodesize: read_u32(bytes, 148),
            leafsize: read_u32(bytes, 152),
            stripesize: read_u32(bytes, 156),
            sys_chunk_array_size: read_u32(bytes, 160),
            reserved_pad: read_u32(bytes, 164),
            chunk_root_generation: read_u64(bytes, 168),
            compat_flags: read_u64(bytes, 176),
            compat_ro_flags: read_u64(bytes, 184),
            incompat_flags: read_u64(bytes, 192),
        })
    }

    /// Decode the superblock from a whole filesystem image.
    pub fn parse_from_image(image: &[u8]) -> KernelResult<Self> {
        let end = BTRFS_SUPERBLOCK_OFFSET + Self::SIZE;
        if image.len() < end {
            return Err(KernelError::InvalidArgument);
        }
        Self::parse(&image[BTRFS_SUPERBLOCK_OFFSET..end])
    }

    /// Structural sanity checks applied before a mount attempt.
    pub fn validate(&self) -> KernelResult<()> {
        if self.magic != BTRFS_MAGIC {
            return Err(KernelError::Corrupted);
        }
        if self.total_bytes == 0 || self.num_devices == 0 {
            return Err(KernelError::Corrupted);
        }
        if !is_power_of_two(self.sectorsize) || self.sectorsize < BTRFS_MIN_SECTOR_SIZE {
            return Err(KernelError::Corrupted);
        }
        if !is_power_of_two(self.nodesize)
            || self.nodesize < self.sectorsize
            || self.nodesize > BTRFS_MAX_NODE_SIZE
        {
            return Err(KernelError::Corrupted);
        }
        Ok(())
    }

    pub fn sector_size(&self) -> u32 {
        self.sectorsize
    }

    pub fn node_size(&self) -> u32 {
        self.nodesize
    }

    pub fn is_read_only(&self) -> bool {
        self.flags & (1 << 0) != 0
    }
}

fn is_power_of_two(value: u32) -> bool {
    value != 0 && (value & (value - 1)) == 0
}

/// Probe a btrfs superblock.
///
/// The magic and basic geometry are validated first; a valid filesystem then
/// fails with [`KernelError::NotSupported`].
pub fn mount_ro(_source: &str, superblock: &[u8]) -> KernelResult<()> {
    let superblock = BtrfsSuperblock::parse(superblock)?;
    superblock.validate()?;
    Err(KernelError::NotSupported)
}

/// Detect and decode btrfs metadata without mounting.
pub fn probe(image: &[u8]) -> KernelResult<BtrfsSuperblock> {
    let superblock = BtrfsSuperblock::parse_from_image(image)?;
    superblock.validate()?;
    Ok(superblock)
}

/// btrfs driver placeholder.
#[derive(Clone, Copy, Debug, Default)]
pub struct Btrfs;

impl Btrfs {
    pub const fn new() -> Self {
        Self
    }
}

impl FileSystem for Btrfs {
    fn name(&self) -> &'static str {
        "btrfs"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Err(KernelError::NotSupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_superblock() -> [u8; BtrfsSuperblock::SIZE] {
        let mut bytes = [0u8; BtrfsSuperblock::SIZE];
        bytes[64..72].copy_from_slice(&BTRFS_MAGIC);
        bytes[48..56].copy_from_slice(&(BTRFS_SUPERBLOCK_OFFSET as u64).to_le_bytes());
        bytes[112..120].copy_from_slice(&(1024u64 * 1024).to_le_bytes());
        bytes[136..144].copy_from_slice(&1u64.to_le_bytes());
        bytes[144..148].copy_from_slice(&BTRFS_MIN_SECTOR_SIZE.to_le_bytes());
        bytes[148..152].copy_from_slice(&16384u32.to_le_bytes());
        bytes[152..156].copy_from_slice(&16384u32.to_le_bytes());
        bytes[156..160].copy_from_slice(&BTRFS_MIN_SECTOR_SIZE.to_le_bytes());
        bytes
    }

    #[test]
    fn parses_magic() {
        let superblock = BtrfsSuperblock::parse(&valid_superblock()).unwrap();
        assert_eq!(superblock.magic, BTRFS_MAGIC);
        assert_eq!(superblock.bytenr, BTRFS_SUPERBLOCK_OFFSET as u64);
        assert_eq!(superblock.sector_size(), 4096);
        assert_eq!(superblock.node_size(), 16384);
        superblock.validate().unwrap();
    }

    #[test]
    fn rejects_bad_magic() {
        let mut bytes = valid_superblock();
        bytes[64] = b'X';
        assert_eq!(
            BtrfsSuperblock::parse(&bytes).err().unwrap(),
            KernelError::Corrupted
        );
    }

    #[test]
    fn rejects_short_buffer() {
        assert_eq!(
            BtrfsSuperblock::parse(&[0u8; 64]).err().unwrap(),
            KernelError::InvalidArgument
        );
    }

    #[test]
    fn rejects_invalid_geometry() {
        let mut bytes = valid_superblock();
        bytes[144..148].copy_from_slice(&3000u32.to_le_bytes());
        let superblock = BtrfsSuperblock::parse(&bytes).unwrap();
        assert_eq!(superblock.validate().err().unwrap(), KernelError::Corrupted);

        let mut bytes = valid_superblock();
        bytes[112..120].copy_from_slice(&0u64.to_le_bytes());
        let superblock = BtrfsSuperblock::parse(&bytes).unwrap();
        assert_eq!(superblock.validate().err().unwrap(), KernelError::Corrupted);
    }

    #[test]
    fn mount_ro_checks_magic_then_refuses() {
        let bytes = valid_superblock();
        assert_eq!(
            mount_ro("vda", &bytes).err().unwrap(),
            KernelError::NotSupported
        );

        let mut bad = bytes;
        bad[64] = 0;
        assert_eq!(mount_ro("vda", &bad).err().unwrap(), KernelError::Corrupted);
    }

    #[test]
    fn parses_superblock_from_image_offset() {
        let mut image = [0u8; BTRFS_SUPERBLOCK_OFFSET + BtrfsSuperblock::SIZE];
        image[BTRFS_SUPERBLOCK_OFFSET..].copy_from_slice(&valid_superblock());
        let superblock = probe(&image).unwrap();
        assert_eq!(superblock.total_bytes, 1024 * 1024);
        assert_eq!(
            probe(&image[..BTRFS_SUPERBLOCK_OFFSET]).err().unwrap(),
            KernelError::InvalidArgument
        );
    }

    #[test]
    fn abi_layout() {
        assert_eq!(core::mem::size_of::<BtrfsSuperblock>(), 200);
        assert_eq!(
            core::mem::offset_of!(BtrfsSuperblock, magic),
            BTRFS_MAGIC_OFFSET
        );
        assert_eq!(core::mem::offset_of!(BtrfsSuperblock, sectorsize), 144);
        assert_eq!(
            core::mem::offset_of!(BtrfsSuperblock, chunk_root_generation),
            168
        );
    }
}
