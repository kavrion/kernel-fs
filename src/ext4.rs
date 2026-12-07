//! ext4 on-disk structures and read-only mount probe.
//!
//! Only the metadata needed to identify and describe a filesystem is decoded.
//! Actually walking inodes, extents and directories is the next phase; until
//! then [`mount_ro`] validates the superblock and returns
//! [`KernelError::NotSupported`].

use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::vfs::{FileSystem, InodeRef};

/// ext4 superblock magic at byte offset 56 of the superblock.
pub const EXT4_SUPER_MAGIC: u16 = 0xEF53;
/// Byte offset of the superblock inside the filesystem.
pub const EXT4_SUPERBLOCK_OFFSET: usize = 1024;
/// Full superblock size (the struct below decodes a 104-byte prefix).
pub const EXT4_SUPERBLOCK_SIZE: usize = 1024;
/// Root inode number.
pub const EXT4_ROOT_INO: u32 = 2;
/// Magic of an extent tree node.
pub const EXT4_EXTENT_MAGIC: u16 = 0xF30A;
/// Maximum extent tree depth supported by ext4.
pub const EXT4_MAX_EXTENT_DEPTH: u16 = 5;

/// ext4 superblock prefix: offsets 0..104 of the 1024-byte on-disk block.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ext4Superblock {
    pub inodes_count: u32,
    pub blocks_count_lo: u32,
    pub reserved_blocks_count_lo: u32,
    pub free_blocks_count_lo: u32,
    pub free_inodes_count: u32,
    pub first_data_block: u32,
    pub log_block_size: u32,
    pub log_cluster_size: u32,
    pub blocks_per_group: u32,
    pub clusters_per_group: u32,
    pub inodes_per_group: u32,
    pub mount_time: u32,
    pub write_time: u32,
    pub mount_count: u16,
    pub max_mount_count: u16,
    pub magic: u16,
    pub state: u16,
    pub errors: u16,
    pub minor_rev_level: u16,
    pub last_check: u32,
    pub check_interval: u32,
    pub creator_os: u32,
    pub rev_level: u32,
    pub def_resuid: u16,
    pub def_resgid: u16,
    pub first_ino: u32,
    pub inode_size: u16,
    pub block_group_nr: u16,
    pub feature_compat: u32,
    pub feature_incompat: u32,
    pub feature_ro_compat: u32,
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

impl Ext4Superblock {
    /// Size of the prefix decoded by this struct.
    pub const SIZE: usize = 104;

    /// Decode a superblock prefix and validate its magic.
    pub fn parse(bytes: &[u8]) -> KernelResult<Self> {
        if bytes.len() < Self::SIZE {
            return Err(KernelError::InvalidArgument);
        }
        let superblock = Self {
            inodes_count: read_u32(bytes, 0),
            blocks_count_lo: read_u32(bytes, 4),
            reserved_blocks_count_lo: read_u32(bytes, 8),
            free_blocks_count_lo: read_u32(bytes, 12),
            free_inodes_count: read_u32(bytes, 16),
            first_data_block: read_u32(bytes, 20),
            log_block_size: read_u32(bytes, 24),
            log_cluster_size: read_u32(bytes, 28),
            blocks_per_group: read_u32(bytes, 32),
            clusters_per_group: read_u32(bytes, 36),
            inodes_per_group: read_u32(bytes, 40),
            mount_time: read_u32(bytes, 44),
            write_time: read_u32(bytes, 48),
            mount_count: read_u16(bytes, 52),
            max_mount_count: read_u16(bytes, 54),
            magic: read_u16(bytes, 56),
            state: read_u16(bytes, 58),
            errors: read_u16(bytes, 60),
            minor_rev_level: read_u16(bytes, 62),
            last_check: read_u32(bytes, 64),
            check_interval: read_u32(bytes, 68),
            creator_os: read_u32(bytes, 72),
            rev_level: read_u32(bytes, 76),
            def_resuid: read_u16(bytes, 80),
            def_resgid: read_u16(bytes, 82),
            first_ino: read_u32(bytes, 84),
            inode_size: read_u16(bytes, 88),
            block_group_nr: read_u16(bytes, 90),
            feature_compat: read_u32(bytes, 92),
            feature_incompat: read_u32(bytes, 96),
            feature_ro_compat: read_u32(bytes, 100),
        };
        if superblock.magic != EXT4_SUPER_MAGIC {
            return Err(KernelError::Corrupted);
        }
        Ok(superblock)
    }

    /// Decode the superblock from a whole filesystem image.
    pub fn parse_from_image(image: &[u8]) -> KernelResult<Self> {
        let end = EXT4_SUPERBLOCK_OFFSET + Self::SIZE;
        if image.len() < end {
            return Err(KernelError::InvalidArgument);
        }
        Self::parse(&image[EXT4_SUPERBLOCK_OFFSET..end])
    }

    /// Structural sanity checks applied before a mount attempt.
    pub fn validate(&self) -> KernelResult<()> {
        if self.inodes_count == 0
            || self.blocks_count_lo == 0
            || self.blocks_per_group == 0
            || self.inodes_per_group == 0
        {
            return Err(KernelError::Corrupted);
        }
        self.block_size()?;
        if self.inode_size() < 128 {
            return Err(KernelError::Corrupted);
        }
        Ok(())
    }

    /// Block size in bytes (`1024 << s_log_block_size`).
    pub fn block_size(&self) -> KernelResult<u32> {
        if self.log_block_size > 6 {
            return Err(KernelError::Corrupted);
        }
        Ok(1024u32 << self.log_block_size)
    }

    /// Inode size, defaulting to 128 for revision 0 filesystems.
    pub fn inode_size(&self) -> u32 {
        if self.rev_level == 0 {
            128
        } else {
            u32::from(self.inode_size)
        }
    }
}

/// ext4 inode prefix (160 bytes of the on-disk 256-byte inode).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ext4Inode {
    pub mode: u16,
    pub uid: u16,
    pub size_lo: u32,
    pub atime: u32,
    pub ctime: u32,
    pub mtime: u32,
    pub dtime: u32,
    pub gid: u16,
    pub links_count: u16,
    pub blocks_lo: u32,
    pub flags: u32,
    pub osd1: u32,
    pub block: [u8; 60],
    pub generation: u32,
    pub file_acl_lo: u32,
    pub size_high: u32,
    pub obso_faddr: u32,
    pub osd2: [u8; 12],
    pub extra_isize: u16,
    pub checksum_hi: u16,
    pub ctime_extra: u32,
    pub mtime_extra: u32,
    pub atime_extra: u32,
    pub crtime: u32,
    pub crtime_extra: u32,
    pub version_hi: u32,
    pub projid: u32,
}

impl Ext4Inode {
    pub const SIZE: usize = 160;

    pub fn parse(bytes: &[u8]) -> KernelResult<Self> {
        if bytes.len() < Self::SIZE {
            return Err(KernelError::InvalidArgument);
        }
        let mut block = [0u8; 60];
        block.copy_from_slice(&bytes[40..100]);
        let mut osd2 = [0u8; 12];
        osd2.copy_from_slice(&bytes[116..128]);
        Ok(Self {
            mode: read_u16(bytes, 0),
            uid: read_u16(bytes, 2),
            size_lo: read_u32(bytes, 4),
            atime: read_u32(bytes, 8),
            ctime: read_u32(bytes, 12),
            mtime: read_u32(bytes, 16),
            dtime: read_u32(bytes, 20),
            gid: read_u16(bytes, 24),
            links_count: read_u16(bytes, 26),
            blocks_lo: read_u32(bytes, 28),
            flags: read_u32(bytes, 32),
            osd1: read_u32(bytes, 36),
            block,
            generation: read_u32(bytes, 100),
            file_acl_lo: read_u32(bytes, 104),
            size_high: read_u32(bytes, 108),
            obso_faddr: read_u32(bytes, 112),
            osd2,
            extra_isize: read_u16(bytes, 128),
            checksum_hi: read_u16(bytes, 130),
            ctime_extra: read_u32(bytes, 132),
            mtime_extra: read_u32(bytes, 136),
            atime_extra: read_u32(bytes, 140),
            crtime: read_u32(bytes, 144),
            crtime_extra: read_u32(bytes, 148),
            version_hi: read_u32(bytes, 152),
            projid: read_u32(bytes, 156),
        })
    }

    pub fn size(&self) -> u64 {
        (u64::from(self.size_high) << 32) | u64::from(self.size_lo)
    }

    pub fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }

    pub fn is_regular(&self) -> bool {
        self.mode & 0o170000 == 0o100000
    }

    pub fn is_symlink(&self) -> bool {
        self.mode & 0o170000 == 0o120000
    }
}

/// Extent tree node header.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ext4ExtentHeader {
    pub magic: u16,
    pub entries: u16,
    pub max: u16,
    pub depth: u16,
    pub generation: u32,
}

impl Ext4ExtentHeader {
    pub const SIZE: usize = 12;

    pub fn parse(bytes: &[u8]) -> KernelResult<Self> {
        if bytes.len() < Self::SIZE {
            return Err(KernelError::InvalidArgument);
        }
        let header = Self {
            magic: read_u16(bytes, 0),
            entries: read_u16(bytes, 2),
            max: read_u16(bytes, 4),
            depth: read_u16(bytes, 6),
            generation: read_u32(bytes, 8),
        };
        if header.magic != EXT4_EXTENT_MAGIC {
            return Err(KernelError::Corrupted);
        }
        if header.entries > header.max || header.depth > EXT4_MAX_EXTENT_DEPTH {
            return Err(KernelError::Corrupted);
        }
        Ok(header)
    }

    pub fn is_leaf(&self) -> bool {
        self.depth == 0
    }
}

/// Leaf extent: maps a logical block range to a physical start.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ext4Extent {
    pub block: u32,
    pub len: u16,
    pub start_hi: u16,
    pub start_lo: u32,
}

impl Ext4Extent {
    pub const SIZE: usize = 12;

    pub fn parse(bytes: &[u8]) -> KernelResult<Self> {
        if bytes.len() < Self::SIZE {
            return Err(KernelError::InvalidArgument);
        }
        let extent = Self {
            block: read_u32(bytes, 0),
            len: read_u16(bytes, 4),
            start_hi: read_u16(bytes, 6),
            start_lo: read_u32(bytes, 8),
        };
        if extent.len_count() == 0 {
            return Err(KernelError::Corrupted);
        }
        Ok(extent)
    }

    /// Number of blocks covered, masking the uninitialized-extent bit.
    pub fn len_count(&self) -> u32 {
        u32::from(self.len & 0x7fff)
    }

    pub fn is_uninitialized(&self) -> bool {
        self.len > 0x8000
    }

    pub fn start(&self) -> u64 {
        (u64::from(self.start_hi) << 32) | u64::from(self.start_lo)
    }
}

/// Interior extent tree entry.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ext4ExtentIndex {
    pub block: u32,
    pub leaf_lo: u32,
    pub leaf_hi: u16,
    pub unused: u16,
}

impl Ext4ExtentIndex {
    pub const SIZE: usize = 12;

    pub fn parse(bytes: &[u8]) -> KernelResult<Self> {
        if bytes.len() < Self::SIZE {
            return Err(KernelError::InvalidArgument);
        }
        Ok(Self {
            block: read_u32(bytes, 0),
            leaf_lo: read_u32(bytes, 4),
            leaf_hi: read_u16(bytes, 8),
            unused: read_u16(bytes, 10),
        })
    }

    pub fn leaf(&self) -> u64 {
        (u64::from(self.leaf_hi) << 32) | u64::from(self.leaf_lo)
    }
}

/// Probe an ext4 superblock.
///
/// The magic and basic geometry are validated first; a valid filesystem then
/// fails with [`KernelError::NotSupported`] because read-only traversal is not
/// implemented yet.
pub fn mount_ro(_source: &str, superblock: &[u8]) -> KernelResult<()> {
    let superblock = Ext4Superblock::parse(superblock)?;
    superblock.validate()?;
    Err(KernelError::NotSupported)
}

/// Detect and decode ext4 metadata without mounting.
pub fn probe(image: &[u8]) -> KernelResult<Ext4Superblock> {
    let superblock = Ext4Superblock::parse_from_image(image)?;
    superblock.validate()?;
    Ok(superblock)
}

/// ext4 driver placeholder.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ext4;

impl Ext4 {
    pub const fn new() -> Self {
        Self
    }
}

impl FileSystem for Ext4 {
    fn name(&self) -> &'static str {
        "ext4"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Err(KernelError::NotSupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_superblock() -> [u8; Ext4Superblock::SIZE] {
        let mut bytes = [0u8; Ext4Superblock::SIZE];
        bytes[0..4].copy_from_slice(&16u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&128u32.to_le_bytes());
        bytes[24..28].copy_from_slice(&0u32.to_le_bytes());
        bytes[32..36].copy_from_slice(&8u32.to_le_bytes());
        bytes[40..44].copy_from_slice(&16u32.to_le_bytes());
        bytes[56..58].copy_from_slice(&EXT4_SUPER_MAGIC.to_le_bytes());
        bytes[76..80].copy_from_slice(&1u32.to_le_bytes());
        bytes[88..90].copy_from_slice(&128u16.to_le_bytes());
        bytes
    }

    #[test]
    fn parses_magic_and_geometry() {
        let superblock = Ext4Superblock::parse(&valid_superblock()).unwrap();
        assert_eq!(superblock.magic, EXT4_SUPER_MAGIC);
        assert_eq!(superblock.block_size().unwrap(), 1024);
        assert_eq!(superblock.inode_size(), 128);
        superblock.validate().unwrap();
    }

    #[test]
    fn rejects_bad_magic() {
        let mut bytes = valid_superblock();
        bytes[56..58].copy_from_slice(&0x1234u16.to_le_bytes());
        assert_eq!(
            Ext4Superblock::parse(&bytes).err().unwrap(),
            KernelError::Corrupted
        );
    }

    #[test]
    fn rejects_short_buffer() {
        assert_eq!(
            Ext4Superblock::parse(&[0u8; 16]).err().unwrap(),
            KernelError::InvalidArgument
        );
    }

    #[test]
    fn mount_ro_checks_magic_then_refuses() {
        let bytes = valid_superblock();
        assert_eq!(
            mount_ro("vda", &bytes).err().unwrap(),
            KernelError::NotSupported
        );

        let mut bad = bytes;
        bad[56..58].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(mount_ro("vda", &bad).err().unwrap(), KernelError::Corrupted);
    }

    #[test]
    fn parses_superblock_from_image_offset() {
        let mut image = [0u8; 4096];
        image[EXT4_SUPERBLOCK_OFFSET..EXT4_SUPERBLOCK_OFFSET + Ext4Superblock::SIZE]
            .copy_from_slice(&valid_superblock());
        let superblock = probe(&image).unwrap();
        assert_eq!(superblock.blocks_count_lo, 128);
        assert_eq!(
            probe(&image[..1100]).err().unwrap(),
            KernelError::InvalidArgument
        );
    }

    #[test]
    fn extent_header_and_extent_layout() {
        let mut header = [0u8; Ext4ExtentHeader::SIZE];
        header[0..2].copy_from_slice(&EXT4_EXTENT_MAGIC.to_le_bytes());
        header[2..4].copy_from_slice(&1u16.to_le_bytes());
        header[4..6].copy_from_slice(&4u16.to_le_bytes());
        header[6..8].copy_from_slice(&0u16.to_le_bytes());
        let parsed = Ext4ExtentHeader::parse(&header).unwrap();
        assert!(parsed.is_leaf());
        assert_eq!(parsed.entries, 1);

        let mut extent = [0u8; Ext4Extent::SIZE];
        extent[0..4].copy_from_slice(&9u32.to_le_bytes());
        extent[4..6].copy_from_slice(&2u16.to_le_bytes());
        extent[6..8].copy_from_slice(&1u16.to_le_bytes());
        extent[8..12].copy_from_slice(&0xdead_beefu32.to_le_bytes());
        let parsed = Ext4Extent::parse(&extent).unwrap();
        assert_eq!(parsed.len_count(), 2);
        assert_eq!(parsed.start(), 0x1_dead_beef);
    }

    #[test]
    fn abi_layout() {
        assert_eq!(core::mem::size_of::<Ext4Superblock>(), 104);
        assert_eq!(core::mem::offset_of!(Ext4Superblock, magic), 56);
        assert_eq!(core::mem::size_of::<Ext4Inode>(), 160);
        assert_eq!(core::mem::size_of::<Ext4ExtentHeader>(), 12);
        assert_eq!(core::mem::size_of::<Ext4Extent>(), 12);
        assert_eq!(core::mem::size_of::<Ext4ExtentIndex>(), 12);
    }
}
