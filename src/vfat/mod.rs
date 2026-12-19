//! Read/write FAT12, FAT16 and FAT32 filesystem driver.
//!
//! The driver supports long file names, subdirectories, file creation and
//! deletion, rename, cluster allocation/free, FAT mirror updates and sector
//! flush. It talks to a [`BlockDevice`] through 512-byte sectors and keeps no
//! dirty cache between calls: metadata and data are written through to the
//! device and `flush` updates the FAT32 FSInfo sector and issues the device
//! barrier.

use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::block::{self, BlockDevice};
use crate::vfs::{InodeRef, StatFs, next_fs_id};

mod dir;
mod inode;
mod name;

pub use inode::VFatInode;

#[cfg(test)]
mod tests;

/// One FAT sector is always 512 bytes in this driver.
pub(crate) const SECTOR_BYTES: usize = 512;
/// Boot-sector signature at offset 510.
const BOOT_SIGNATURE: u16 = 0xAA55;
/// FAT32 FSInfo signatures.
const FSINFO_LEAD_SIGNATURE: u32 = 0x4161_5252;
const FSINFO_STRUCT_SIGNATURE: u32 = 0x6141_7272;
const FSINFO_TRAIL_SIGNATURE: u32 = 0xAA55_0000;

/// Decoded BPB geometry of a mounted FAT volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Geometry {
    pub(crate) fat_bits: u8,
    pub(crate) sectors_per_cluster: u32,
    pub(crate) reserved_sectors: u32,
    pub(crate) num_fats: u32,
    pub(crate) root_entries: u32,
    pub(crate) total_sectors: u32,
    pub(crate) fat_size_sectors: u32,
    pub(crate) root_dir_sectors: u32,
    pub(crate) first_fat_sector: u32,
    pub(crate) first_root_sector: u32,
    pub(crate) first_data_sector: u32,
    pub(crate) cluster_count: u32,
    pub(crate) root_cluster: u32,
    pub(crate) fsinfo_sector: Option<u32>,
}

impl Geometry {
    fn parse(boot: &[u8; SECTOR_BYTES]) -> KernelResult<Self> {
        let signature = u16::from_le_bytes([boot[510], boot[511]]);
        if signature != BOOT_SIGNATURE {
            return Err(KernelError::Corrupted);
        }
        let bytes_per_sector = u16::from_le_bytes([boot[11], boot[12]]);
        if bytes_per_sector != 512 {
            return Err(KernelError::NotSupported);
        }
        let spc_raw = boot[13];
        if spc_raw == 0 || !spc_raw.is_power_of_two() || spc_raw > 128 {
            return Err(KernelError::Corrupted);
        }
        let sectors_per_cluster = u32::from(spc_raw);
        let reserved_sectors = u32::from(u16::from_le_bytes([boot[14], boot[15]]));
        if reserved_sectors == 0 {
            return Err(KernelError::Corrupted);
        }
        let num_fats = u32::from(boot[16]);
        if !(1..=4).contains(&num_fats) {
            return Err(KernelError::Corrupted);
        }
        let root_entries = u32::from(u16::from_le_bytes([boot[17], boot[18]]));
        let total16 = u32::from(u16::from_le_bytes([boot[19], boot[20]]));
        let total32 = u32::from_le_bytes([boot[32], boot[33], boot[34], boot[35]]);
        let total_sectors = if total16 != 0 { total16 } else { total32 };
        if total_sectors == 0 {
            return Err(KernelError::Corrupted);
        }
        let fat16 = u32::from(u16::from_le_bytes([boot[22], boot[23]]));
        let fat32 = u32::from_le_bytes([boot[36], boot[37], boot[38], boot[39]]);
        let fat_size_sectors = if fat16 != 0 { fat16 } else { fat32 };
        if fat_size_sectors == 0 {
            return Err(KernelError::Corrupted);
        }
        let root_cluster = if fat16 == 0 {
            u32::from_le_bytes([boot[44], boot[45], boot[46], boot[47]]) & 0x0FFF_FFFF
        } else {
            0
        };
        let root_dir_sectors = root_entries
            .checked_mul(32)
            .and_then(|bytes| bytes.checked_add(511))
            .map(|bytes| bytes / 512)
            .ok_or(KernelError::Corrupted)?;
        let first_fat_sector = reserved_sectors;
        let first_root_sector = first_fat_sector
            .checked_add(
                num_fats
                    .checked_mul(fat_size_sectors)
                    .ok_or(KernelError::Corrupted)?,
            )
            .ok_or(KernelError::Corrupted)?;
        let first_data_sector = first_root_sector
            .checked_add(root_dir_sectors)
            .ok_or(KernelError::Corrupted)?;
        if first_data_sector >= total_sectors {
            return Err(KernelError::Corrupted);
        }
        let data_sectors = total_sectors - first_data_sector;
        let cluster_count = data_sectors / sectors_per_cluster;
        if cluster_count == 0 {
            return Err(KernelError::Corrupted);
        }
        let fat_bits = if cluster_count < 4085 {
            12u8
        } else if cluster_count < 65525 {
            16u8
        } else {
            32u8
        };
        if fat_bits == 32 && (fat16 != 0 || root_cluster < 2) {
            return Err(KernelError::Corrupted);
        }
        if fat_bits != 32 && root_entries == 0 {
            return Err(KernelError::Corrupted);
        }
        let fat_bytes = u64::from(fat_size_sectors) * 512;
        let max_cluster = u64::from(cluster_count) + 1;
        let needed = match fat_bits {
            12 => (max_cluster + 2) * 3 / 2,
            16 => (max_cluster + 2) * 2,
            _ => (max_cluster + 2) * 4,
        };
        if needed > fat_bytes {
            return Err(KernelError::Corrupted);
        }
        let fsinfo_raw = u16::from_le_bytes([boot[48], boot[49]]);
        let fsinfo_sector = if fat_bits == 32
            && fsinfo_raw != 0
            && fsinfo_raw != 0xFFFF
            && u32::from(fsinfo_raw) < reserved_sectors
        {
            Some(u32::from(fsinfo_raw))
        } else {
            None
        };
        Ok(Self {
            fat_bits,
            sectors_per_cluster,
            reserved_sectors,
            num_fats,
            root_entries,
            total_sectors,
            fat_size_sectors,
            root_dir_sectors,
            first_fat_sector,
            first_root_sector,
            first_data_sector,
            cluster_count,
            root_cluster,
            fsinfo_sector,
        })
    }

    pub(crate) const fn max_cluster(&self) -> u32 {
        self.cluster_count + 1
    }

    pub(crate) const fn cluster_bytes(&self) -> u32 {
        self.sectors_per_cluster * 512
    }

    /// First sector of a data cluster (clusters start at 2).
    pub(crate) fn cluster_sector(&self, cluster: u32) -> KernelResult<u32> {
        if cluster < 2 || cluster > self.max_cluster() {
            return Err(KernelError::Corrupted);
        }
        let offset = cluster - 2;
        let sector = self
            .first_data_sector
            .checked_add(
                offset
                    .checked_mul(self.sectors_per_cluster)
                    .ok_or(KernelError::Corrupted)?,
            )
            .ok_or(KernelError::Corrupted)?;
        if sector >= self.total_sectors {
            return Err(KernelError::Corrupted);
        }
        Ok(sector)
    }

    /// Number of slots in the fixed FAT12/16 root directory.
    pub(crate) const fn fixed_root_slots(&self) -> u32 {
        self.root_entries
    }

    /// True when the root directory is stored as a fixed sector region.
    pub(crate) const fn fixed_root(&self) -> bool {
        self.fat_bits != 32
    }

    /// Cluster used at the start of the root directory data (FAT32 only).
    pub(crate) const fn root_data_cluster(&self) -> u32 {
        if self.fat_bits == 32 {
            self.root_cluster
        } else {
            0
        }
    }

    /// End-of-chain marker for a cluster value of this FAT width.
    pub(crate) const fn eoc(&self) -> u32 {
        match self.fat_bits {
            12 => 0xFFF,
            16 => 0xFFFF,
            _ => 0x0FFF_FFFF,
        }
    }

    /// Whether a raw FAT entry marks the end of a cluster chain.
    pub(crate) const fn is_eoc(&self, value: u32) -> bool {
        match self.fat_bits {
            12 => value >= 0xFF8,
            16 => value >= 0xFFF8,
            _ => value >= 0x0FFF_FFF8,
        }
    }

    /// Whether a raw FAT entry marks a bad cluster.
    pub(crate) const fn is_bad(&self, value: u32) -> bool {
        match self.fat_bits {
            12 => value == 0xFF7,
            16 => value == 0xFFF7,
            _ => value == 0x0FFF_FFF7,
        }
    }
}

/// Shared mutable state of one mounted FAT volume.
pub(crate) struct VFatState {
    pub(crate) device: Arc<dyn BlockDevice>,
    pub(crate) geom: Geometry,
    pub(crate) writable: bool,
    next_free: u32,
    free_clusters: Option<u32>,
}

impl VFatState {
    fn mount(device: Arc<dyn BlockDevice>) -> KernelResult<Self> {
        let writable = device.is_writable();
        let mut boot = [0u8; SECTOR_BYTES];
        block::read_sectors(device.as_ref(), 0, &mut boot)?;
        let geom = Geometry::parse(&boot)?;
        Ok(Self {
            device,
            geom,
            writable,
            next_free: 2,
            free_clusters: None,
        })
    }

    pub(crate) fn require_writable(&self) -> KernelResult<()> {
        if self.writable {
            Ok(())
        } else {
            Err(KernelError::Abi(Errno::EROFS))
        }
    }

    fn read_sector(&self, sector: u32, buf: &mut [u8; SECTOR_BYTES]) -> KernelResult<()> {
        if sector >= self.geom.total_sectors {
            return Err(KernelError::Corrupted);
        }
        block::read_sectors(self.device.as_ref(), u64::from(sector), buf)
            .map_err(|_| KernelError::Io)
    }

    fn write_sector(&self, sector: u32, buf: &[u8; SECTOR_BYTES]) -> KernelResult<()> {
        self.require_writable()?;
        if sector >= self.geom.total_sectors {
            return Err(KernelError::Corrupted);
        }
        block::write_sectors(self.device.as_ref(), u64::from(sector), buf).map_err(|error| {
            match error {
                KernelError::Abi(Errno::EROFS) => KernelError::Abi(Errno::EROFS),
                _ => KernelError::Io,
            }
        })
    }

    pub(crate) fn read_bytes(&self, offset: u64, out: &mut [u8]) -> KernelResult<()> {
        let mut done = 0usize;
        while done < out.len() {
            let absolute = offset
                .checked_add(done as u64)
                .ok_or(KernelError::Corrupted)?;
            let sector = u32::try_from(absolute / 512).map_err(|_| KernelError::Corrupted)?;
            let within = (absolute % 512) as usize;
            let take = core::cmp::min(SECTOR_BYTES - within, out.len() - done);
            let mut buffer = [0u8; SECTOR_BYTES];
            self.read_sector(sector, &mut buffer)?;
            let source = buffer
                .get(within..within + take)
                .ok_or(KernelError::Corrupted)?;
            let target = out
                .get_mut(done..done + take)
                .ok_or(KernelError::Corrupted)?;
            target.copy_from_slice(source);
            done += take;
        }
        Ok(())
    }

    pub(crate) fn write_bytes(&self, offset: u64, data: &[u8]) -> KernelResult<()> {
        self.require_writable()?;
        let mut done = 0usize;
        while done < data.len() {
            let absolute = offset
                .checked_add(done as u64)
                .ok_or(KernelError::Corrupted)?;
            let sector = u32::try_from(absolute / 512).map_err(|_| KernelError::Corrupted)?;
            let within = (absolute % 512) as usize;
            let take = core::cmp::min(SECTOR_BYTES - within, data.len() - done);
            let source = data.get(done..done + take).ok_or(KernelError::Corrupted)?;
            if within == 0 && take == SECTOR_BYTES {
                let mut buffer = [0u8; SECTOR_BYTES];
                buffer.copy_from_slice(source);
                self.write_sector(sector, &buffer)?;
            } else {
                let mut buffer = [0u8; SECTOR_BYTES];
                self.read_sector(sector, &mut buffer)?;
                let target = buffer
                    .get_mut(within..within + take)
                    .ok_or(KernelError::Corrupted)?;
                target.copy_from_slice(source);
                self.write_sector(sector, &buffer)?;
            }
            done += take;
        }
        Ok(())
    }

    fn fat_byte_offset(&self, cluster: u32) -> KernelResult<u64> {
        if cluster < 2 || cluster > self.geom.max_cluster() {
            return Err(KernelError::Corrupted);
        }
        let offset = match self.geom.fat_bits {
            12 => u64::from(cluster) + u64::from(cluster / 2),
            16 => u64::from(cluster) * 2,
            _ => u64::from(cluster) * 4,
        };
        let fat_bytes = u64::from(self.geom.fat_size_sectors) * 512;
        if offset >= fat_bytes {
            return Err(KernelError::Corrupted);
        }
        Ok(offset)
    }

    fn fat_absolute(&self, fat_index: u32, byte_offset: u64) -> KernelResult<u64> {
        let sector = self
            .geom
            .first_fat_sector
            .checked_add(
                fat_index
                    .checked_mul(self.geom.fat_size_sectors)
                    .ok_or(KernelError::Corrupted)?,
            )
            .ok_or(KernelError::Corrupted)?;
        let base = u64::from(sector)
            .checked_mul(512)
            .ok_or(KernelError::Corrupted)?;
        base.checked_add(byte_offset).ok_or(KernelError::Corrupted)
    }

    pub(crate) fn read_fat_entry(&self, cluster: u32) -> KernelResult<u32> {
        let offset = self.fat_byte_offset(cluster)?;
        let absolute = self.fat_absolute(0, offset)?;
        match self.geom.fat_bits {
            12 => {
                let mut bytes = [0u8; 2];
                self.read_bytes(absolute, &mut bytes)?;
                let raw = u16::from_le_bytes(bytes);
                Ok(if cluster & 1 == 0 {
                    u32::from(raw & 0x0FFF)
                } else {
                    u32::from(raw >> 4)
                })
            }
            16 => {
                let mut bytes = [0u8; 2];
                self.read_bytes(absolute, &mut bytes)?;
                Ok(u32::from(u16::from_le_bytes(bytes)))
            }
            _ => {
                let mut bytes = [0u8; 4];
                self.read_bytes(absolute, &mut bytes)?;
                Ok(u32::from_le_bytes(bytes) & 0x0FFF_FFFF)
            }
        }
    }

    pub(crate) fn write_fat_entry(&mut self, cluster: u32, value: u32) -> KernelResult<()> {
        self.require_writable()?;
        let offset = self.fat_byte_offset(cluster)?;
        let mask = match self.geom.fat_bits {
            12 => 0x0FFF,
            16 => 0xFFFF,
            _ => 0x0FFF_FFFF,
        };
        let value = value & mask;
        for fat_index in 0..self.geom.num_fats {
            let absolute = self.fat_absolute(fat_index, offset)?;
            match self.geom.fat_bits {
                12 => {
                    let mut bytes = [0u8; 2];
                    self.read_bytes(absolute, &mut bytes)?;
                    let mut raw = u16::from_le_bytes(bytes);
                    if cluster & 1 == 0 {
                        raw = (raw & 0xF000) | (value as u16 & 0x0FFF);
                    } else {
                        raw = (raw & 0x000F) | ((value as u16 & 0x0FFF) << 4);
                    }
                    self.write_bytes(absolute, &raw.to_le_bytes())?;
                }
                16 => {
                    let raw = u16::try_from(value).map_err(|_| KernelError::Corrupted)?;
                    self.write_bytes(absolute, &raw.to_le_bytes())?;
                }
                _ => {
                    let mut bytes = [0u8; 4];
                    self.read_bytes(absolute, &mut bytes)?;
                    let old = u32::from_le_bytes(bytes);
                    let raw = (old & 0xF000_0000) | value;
                    self.write_bytes(absolute, &raw.to_le_bytes())?;
                }
            }
        }
        Ok(())
    }

    /// Return the next cluster in a chain, or `None` at end-of-chain.
    pub(crate) fn next_cluster(&self, cluster: u32) -> KernelResult<Option<u32>> {
        let value = self.read_fat_entry(cluster)?;
        if self.geom.is_eoc(value) {
            return Ok(None);
        }
        if value == 0 || self.geom.is_bad(value) || value < 2 || value > self.geom.max_cluster() {
            return Err(KernelError::Corrupted);
        }
        Ok(Some(value))
    }

    pub(crate) fn cluster_chain(&self, start: u32) -> KernelResult<Vec<u32>> {
        let mut chain = Vec::new();
        if start == 0 {
            return Ok(chain);
        }
        if start < 2 || start > self.geom.max_cluster() {
            return Err(KernelError::Corrupted);
        }
        let limit = usize::try_from(self.geom.cluster_count).unwrap_or(usize::MAX);
        let mut current = start;
        while chain.len() <= limit {
            if chain.try_reserve(1).is_err() {
                return Err(KernelError::NoMemory);
            }
            chain.push(current);
            match self.next_cluster(current)? {
                Some(next) => current = next,
                None => return Ok(chain),
            }
        }
        Err(KernelError::Corrupted)
    }

    pub(crate) fn free_clusters_for_chain(&mut self, start: u32) -> KernelResult<()> {
        if start == 0 {
            return Ok(());
        }
        let chain = self.cluster_chain(start)?;
        self.release_cluster_entries(&chain)
    }

    /// Free an explicit list of cluster numbers.
    pub(crate) fn release_cluster_entries(&mut self, clusters: &[u32]) -> KernelResult<()> {
        let mut freed = 0u32;
        for cluster in clusters {
            self.write_fat_entry(*cluster, 0)?;
            freed = freed.saturating_add(1);
            if *cluster < self.next_free {
                self.next_free = *cluster;
            }
        }
        if let Some(count) = self.free_clusters.as_mut() {
            *count = count.saturating_add(freed);
        }
        Ok(())
    }

    pub(crate) fn allocate_cluster(&mut self) -> KernelResult<u32> {
        self.require_writable()?;
        let min = 2u32;
        let max = self.geom.max_cluster();
        let start = if self.next_free < min || self.next_free > max {
            min
        } else {
            self.next_free
        };
        let mut scan = start;
        let total = max - min + 1;
        for _ in 0..total {
            if self.read_fat_entry(scan)? == 0 {
                let eoc = self.geom.eoc();
                self.write_fat_entry(scan, eoc)?;
                self.next_free = if scan >= max { min } else { scan + 1 };
                if let Some(count) = self.free_clusters.as_mut() {
                    *count = count.saturating_sub(1);
                }
                return Ok(scan);
            }
            scan = if scan >= max { min } else { scan + 1 };
        }
        Err(KernelError::Abi(Errno::ENOSPC))
    }

    pub(crate) fn zero_cluster(&mut self, cluster: u32) -> KernelResult<()> {
        let sector = self.geom.cluster_sector(cluster)?;
        let zero = [0u8; SECTOR_BYTES];
        for index in 0..self.geom.sectors_per_cluster {
            let target = sector.checked_add(index).ok_or(KernelError::Corrupted)?;
            self.write_sector(target, &zero)?;
        }
        Ok(())
    }

    pub(crate) fn count_free_clusters(&mut self) -> KernelResult<u32> {
        if let Some(count) = self.free_clusters {
            return Ok(count);
        }
        let fat_bytes = usize::try_from(self.geom.fat_size_sectors)
            .ok()
            .and_then(|sectors| sectors.checked_mul(512))
            .ok_or(KernelError::Corrupted)?;
        let mut fat = Vec::new();
        if fat.try_reserve_exact(fat_bytes).is_err() {
            return Err(KernelError::NoMemory);
        }
        fat.resize(fat_bytes, 0);
        block::read_sectors(
            self.device.as_ref(),
            u64::from(self.geom.first_fat_sector),
            &mut fat,
        )?;
        let mut free = 0u32;
        for cluster in 2..=self.geom.max_cluster() {
            let value = match self.geom.fat_bits {
                12 => {
                    let offset = (cluster + cluster / 2) as usize;
                    let low = *fat.get(offset).ok_or(KernelError::Corrupted)?;
                    let high = *fat.get(offset + 1).ok_or(KernelError::Corrupted)?;
                    let raw = u16::from_le_bytes([low, high]);
                    if cluster & 1 == 0 {
                        u32::from(raw & 0x0FFF)
                    } else {
                        u32::from(raw >> 4)
                    }
                }
                16 => {
                    let offset = (cluster as usize)
                        .checked_mul(2)
                        .ok_or(KernelError::Corrupted)?;
                    let bytes = fat.get(offset..offset + 2).ok_or(KernelError::Corrupted)?;
                    u32::from(u16::from_le_bytes([bytes[0], bytes[1]]))
                }
                _ => {
                    let offset = (cluster as usize)
                        .checked_mul(4)
                        .ok_or(KernelError::Corrupted)?;
                    let bytes = fat.get(offset..offset + 4).ok_or(KernelError::Corrupted)?;
                    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) & 0x0FFF_FFFF
                }
            };
            if value == 0 {
                free = free.saturating_add(1);
            }
        }
        self.free_clusters = Some(free);
        Ok(free)
    }

    fn fsinfo_commit(&mut self) -> KernelResult<()> {
        let Some(sector) = self.geom.fsinfo_sector else {
            return Ok(());
        };
        if sector >= self.geom.reserved_sectors {
            return Ok(());
        }
        let free = self.count_free_clusters()?;
        let mut buffer = [0u8; SECTOR_BYTES];
        self.read_sector(sector, &mut buffer)?;
        let lead = u32::from_le_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]);
        let struc = u32::from_le_bytes([buffer[484], buffer[485], buffer[486], buffer[487]]);
        let trail = u32::from_le_bytes([buffer[508], buffer[509], buffer[510], buffer[511]]);
        if lead != FSINFO_LEAD_SIGNATURE
            || struc != FSINFO_STRUCT_SIGNATURE
            || trail != FSINFO_TRAIL_SIGNATURE
        {
            return Ok(());
        }
        buffer[488..492].copy_from_slice(&free.to_le_bytes());
        buffer[492..496].copy_from_slice(&self.next_free.to_le_bytes());
        self.write_sector(sector, &buffer)
    }

    pub(crate) fn flush(&mut self) -> KernelResult<()> {
        if !self.writable {
            return Ok(());
        }
        if self.geom.fat_bits == 32 {
            self.fsinfo_commit()?;
        }
        self.device.flush()
    }

    pub(crate) fn statfs(&mut self) -> KernelResult<StatFs> {
        let free = self.count_free_clusters()?;
        let spc = u64::from(self.geom.sectors_per_cluster);
        let blocks = u64::from(self.geom.cluster_count).saturating_mul(spc);
        let free_blocks = u64::from(free).saturating_mul(spc);
        Ok(StatFs {
            block_size: 512,
            blocks,
            blocks_free: free_blocks,
            blocks_available: free_blocks,
            files: 0,
            files_free: 0,
            name_len: 255,
        })
    }
}

/// Shared handles passed to every inode of a mount.
#[derive(Clone)]
pub(crate) struct VFatContext {
    pub(crate) state: Arc<SpinLock<VFatState>>,
    pub(crate) fs_id: u64,
    pub(crate) writable: bool,
    pub(crate) root_cluster: u32,
}

/// A mounted FAT filesystem.
pub struct VFatFs {
    fs_id: u64,
    root: InodeRef,
    state: Arc<SpinLock<VFatState>>,
    writable: bool,
}

impl VFatFs {
    /// Mount a FAT12/16/32 filesystem from `device`.
    pub fn new(device: Arc<dyn BlockDevice>) -> KernelResult<Self> {
        let fs_id = next_fs_id();
        let state = Arc::new(SpinLock::new(VFatState::mount(device)?));
        let (writable, root_cluster) = {
            let guard = state.lock();
            (guard.writable, guard.geom.root_data_cluster())
        };
        let ctx = VFatContext {
            state: Arc::clone(&state),
            fs_id,
            writable,
            root_cluster,
        };
        let root_meta = inode::root_meta(&ctx);
        let root = Arc::new(VFatInode::new(ctx, root_meta)) as InodeRef;
        Ok(Self {
            fs_id,
            root,
            state,
            writable,
        })
    }

    /// Mounted root inode.
    pub fn root(&self) -> InodeRef {
        Arc::clone(&self.root)
    }

    /// Filesystem instance identifier used in cache keys.
    pub fn fs_id(&self) -> u64 {
        self.fs_id
    }

    /// Whether the underlying block device accepts writes.
    pub fn is_writable(&self) -> bool {
        self.writable
    }
}

impl crate::vfs::FileSystem for VFatFs {
    fn name(&self) -> &'static str {
        "vfat"
    }

    fn mount(&self, _source: &str, flags: crate::mount::MountFlags) -> KernelResult<InodeRef> {
        if !flags.contains(crate::mount::MountFlags::RDONLY) && !self.writable {
            return Err(KernelError::Abi(Errno::EROFS));
        }
        Ok(Arc::clone(&self.root))
    }

    fn statfs(&self) -> KernelResult<StatFs> {
        self.state.lock().statfs()
    }

    fn sync(&self) -> KernelResult<()> {
        self.state.lock().flush()
    }
}
