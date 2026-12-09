//! Block-device contract used by on-disk filesystem drivers.
//!
//! The VFS layer does not own hardware. Filesystem adapters receive a
//! [`BlockDevice`] behind an `Arc`; the kernel implements it on top of
//! virtio-blk and host tests use in-memory or file-backed devices.
//!
//! Devices expose fixed-size logical blocks. Reads are synchronous and
//! read-only: `buf.len()` must be a non-zero multiple of [`BlockDevice::block_size`].
//! Implementations validate the range and never write to the device.
//!
//! This module also provides [`PartitionDevice`], a read-only view that turns a
//! byte range of another device into an independent [`BlockDevice`].

use alloc::sync::Arc;
use alloc::vec;

use kernel_core::{KernelError, KernelResult};

/// Logical block size used by the supported devices (512-byte sectors).
pub const BLOCK_SIZE: u32 = 512;

/// Size of a partition-table sector (LBA unit) in bytes.
pub const SECTOR_SIZE: u64 = 512;

/// A synchronous read-only block device.
pub trait BlockDevice: Send + Sync {
    /// Logical block size in bytes.
    fn block_size(&self) -> u32;

    /// Read whole blocks starting at block `first` into `buf`.
    ///
    /// Returns [`kernel_core::KernelError::InvalidArgument`] when `buf` is
    /// empty, is not a multiple of [`BlockDevice::block_size`], or when the
    /// requested range overflows.
    fn read_blocks(&self, first: u64, buf: &mut [u8]) -> KernelResult<()>;
}

/// Read-only view of one partition as its own [`BlockDevice`].
///
/// `start_lba` and `sectors` use 512-byte units, matching MBR/GPT fields. The
/// underlying device may use larger logical blocks, but its block size must be
/// a multiple of [`SECTOR_SIZE`] and the partition must be aligned to one
/// underlying block; otherwise [`PartitionDevice::new`] returns
/// [`KernelError::NotSupported`] or [`KernelError::InvalidArgument`].
pub struct PartitionDevice {
    device: Arc<dyn BlockDevice>,
    start_block: u64,
    blocks: u64,
}

impl PartitionDevice {
    /// Wrap `sectors` 512-byte sectors starting at `start_lba`.
    ///
    /// The range is checked for overflow. The underlying device does not expose
    /// a capacity, so the caller is responsible for passing a partition that
    /// fits the medium.
    pub fn new(device: Arc<dyn BlockDevice>, start_lba: u64, sectors: u64) -> KernelResult<Self> {
        if sectors == 0 {
            return Err(KernelError::InvalidArgument);
        }
        start_lba
            .checked_add(sectors)
            .ok_or(KernelError::InvalidArgument)?;
        let block_size = device.block_size();
        if block_size < BLOCK_SIZE || !block_size.is_multiple_of(BLOCK_SIZE) {
            return Err(KernelError::NotSupported);
        }
        let sectors_per_block = u64::from(block_size / BLOCK_SIZE);
        if !start_lba.is_multiple_of(sectors_per_block)
            || !sectors.is_multiple_of(sectors_per_block)
        {
            return Err(KernelError::InvalidArgument);
        }
        let start_block = start_lba / sectors_per_block;
        let blocks = sectors / sectors_per_block;
        start_block
            .checked_add(blocks)
            .ok_or(KernelError::InvalidArgument)?;
        Ok(Self {
            device,
            start_block,
            blocks,
        })
    }
}

impl BlockDevice for PartitionDevice {
    fn block_size(&self) -> u32 {
        self.device.block_size()
    }

    fn read_blocks(&self, first: u64, buf: &mut [u8]) -> KernelResult<()> {
        let block_size = self.device.block_size();
        if block_size < BLOCK_SIZE || !block_size.is_multiple_of(BLOCK_SIZE) {
            return Err(KernelError::NotSupported);
        }
        let block_size = block_size as usize;
        if buf.is_empty() || !buf.len().is_multiple_of(block_size) {
            return Err(KernelError::InvalidArgument);
        }
        let blocks = (buf.len() / block_size) as u64;
        let end = first
            .checked_add(blocks)
            .ok_or(KernelError::InvalidArgument)?;
        if end > self.blocks {
            return Err(KernelError::InvalidArgument);
        }
        let absolute = self
            .start_block
            .checked_add(first)
            .ok_or(KernelError::InvalidArgument)?;
        self.device.read_blocks(absolute, buf)
    }
}

/// Read whole 512-byte sectors starting at LBA `first_lba` into `out`.
///
/// `out.len()` must be non-zero and a multiple of [`SECTOR_SIZE`]. Devices whose
/// logical block size is a multiple of 512 are supported; the helper translates
/// LBAs to device blocks and copies partial blocks when the request is not
/// aligned to the device block size.
pub(crate) fn read_sectors(
    device: &dyn BlockDevice,
    first_lba: u64,
    out: &mut [u8],
) -> KernelResult<()> {
    if out.is_empty() || !out.len().is_multiple_of(SECTOR_SIZE as usize) {
        return Err(KernelError::InvalidArgument);
    }
    let block_size = device.block_size();
    if block_size < BLOCK_SIZE || !block_size.is_multiple_of(BLOCK_SIZE) {
        return Err(KernelError::NotSupported);
    }
    let sectors_per_block = u64::from(block_size / BLOCK_SIZE);
    let sectors = out.len() as u64 / SECTOR_SIZE;
    let end = first_lba
        .checked_add(sectors)
        .ok_or(KernelError::Corrupted)?;
    if sectors_per_block == 1 {
        return device.read_blocks(first_lba, out);
    }

    let mut scratch = vec![0u8; block_size as usize];
    let mut copied = 0;
    let mut lba = first_lba;
    while lba < end {
        let block = lba / sectors_per_block;
        let slot = (lba % sectors_per_block) as usize;
        device.read_blocks(block, &mut scratch)?;
        let available = sectors_per_block as usize - slot;
        let remaining = (end - lba) as usize;
        let count = core::cmp::min(available, remaining);
        let bytes = count * SECTOR_SIZE as usize;
        let source = slot * SECTOR_SIZE as usize;
        out[copied..copied + bytes].copy_from_slice(&scratch[source..source + bytes]);
        copied += bytes;
        lba += count as u64;
    }
    Ok(())
}

/// CRC-32 IEEE 802.3 (reflected polynomial `0xEDB8_8320`).
pub(crate) fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
pub(crate) mod test_support {
    use alloc::vec::Vec;

    use kernel_core::{KernelError, KernelResult};

    use super::BlockDevice;

    /// In-memory block device used by host tests.
    pub(crate) struct VecBlockDevice {
        data: Vec<u8>,
        block_size: u32,
    }

    impl VecBlockDevice {
        pub(crate) fn from_bytes(block_size: u32, data: Vec<u8>) -> Self {
            assert!(block_size > 0);
            assert!(data.len().is_multiple_of(block_size as usize));
            Self { data, block_size }
        }
    }

    impl BlockDevice for VecBlockDevice {
        fn block_size(&self) -> u32 {
            self.block_size
        }

        fn read_blocks(&self, first: u64, buf: &mut [u8]) -> KernelResult<()> {
            let block_size = self.block_size as usize;
            if buf.is_empty() || !buf.len().is_multiple_of(block_size) {
                return Err(KernelError::InvalidArgument);
            }
            let offset = usize::try_from(first)
                .ok()
                .and_then(|block| block.checked_mul(block_size))
                .ok_or(KernelError::InvalidArgument)?;
            let end = offset
                .checked_add(buf.len())
                .ok_or(KernelError::InvalidArgument)?;
            if end > self.data.len() {
                return Err(KernelError::Io);
            }
            buf.copy_from_slice(&self.data[offset..end]);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::sync::Arc;

    use kernel_core::KernelError;

    use super::test_support::VecBlockDevice;
    use super::*;

    fn patterned(block_size: u32, blocks: usize) -> VecBlockDevice {
        let mut data = vec![0u8; blocks * block_size as usize];
        for (index, chunk) in data.chunks_mut(block_size as usize).enumerate() {
            chunk.fill(index as u8);
        }
        VecBlockDevice::from_bytes(block_size, data)
    }

    #[test]
    fn crc32_matches_ieee_vector() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32_ieee(b""), 0);
    }

    #[test]
    fn read_sectors_translates_larger_blocks() {
        let device = patterned(1024, 8);
        let mut out = [0u8; 1024];
        read_sectors(&device, 1, &mut out).unwrap();
        assert_eq!(&out[..512], &[0u8; 512]);
        assert_eq!(&out[512..], &[1u8; 512]);
    }

    #[test]
    fn read_sectors_rejects_invalid_lengths() {
        let device = patterned(512, 8);
        assert_eq!(
            read_sectors(&device, 0, &mut []),
            Err(KernelError::InvalidArgument)
        );
        assert_eq!(
            read_sectors(&device, 0, &mut [0u8; 511]),
            Err(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn partition_device_translates_and_bounds_reads() {
        let inner = Arc::new(patterned(512, 16));
        let partition = PartitionDevice::new(inner, 4, 8).unwrap();
        assert_eq!(partition.block_size(), 512);

        let mut buffer = [0u8; 1024];
        partition.read_blocks(2, &mut buffer).unwrap();
        assert_eq!(&buffer[..512], &[6u8; 512]);
        assert_eq!(&buffer[512..], &[7u8; 512]);

        assert_eq!(
            partition.read_blocks(8, &mut [0u8; 512]),
            Err(KernelError::InvalidArgument)
        );
        assert_eq!(
            partition.read_blocks(u64::MAX, &mut [0u8; 512]),
            Err(KernelError::InvalidArgument)
        );
        assert_eq!(
            partition.read_blocks(0, &mut []),
            Err(KernelError::InvalidArgument)
        );
        assert_eq!(
            partition.read_blocks(0, &mut [0u8; 513]),
            Err(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn partition_device_supports_larger_blocks_and_checks_alignment() {
        let partition = PartitionDevice::new(Arc::new(patterned(1024, 32)), 32, 16).unwrap();
        assert_eq!(partition.block_size(), 1024);

        let mut buffer = [0u8; 2048];
        partition.read_blocks(3, &mut buffer).unwrap();
        assert_eq!(&buffer[..1024], &[19u8; 1024]);
        assert_eq!(&buffer[1024..], &[20u8; 1024]);

        assert_eq!(
            PartitionDevice::new(Arc::new(patterned(1024, 32)), 33, 16).err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            PartitionDevice::new(Arc::new(patterned(1024, 32)), 32, 11).err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            PartitionDevice::new(Arc::new(patterned(1024, 32)), u64::MAX - 1, 2).err(),
            Some(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn partition_device_rejects_empty_or_unsupported_geometry() {
        assert_eq!(
            PartitionDevice::new(Arc::new(patterned(512, 8)), 0, 0).err(),
            Some(KernelError::InvalidArgument)
        );
        let unaligned = Arc::new(VecBlockDevice::from_bytes(500, vec![0u8; 500]));
        assert_eq!(
            PartitionDevice::new(unaligned, 0, 1).err(),
            Some(KernelError::NotSupported)
        );
        assert_send_sync::<PartitionDevice>();
    }

    fn assert_send_sync<T: Send + Sync>() {}
}
