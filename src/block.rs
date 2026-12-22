//! Block-device contract used by on-disk filesystem drivers.
//!
//! The VFS layer does not own hardware. Filesystem adapters receive a
//! [`BlockDevice`] behind an `Arc`; the kernel implements it on top of
//! virtio-blk and host tests use in-memory or file-backed devices.
//!
//! Devices expose fixed-size logical blocks and are synchronous. Read support
//! is mandatory. Write support is optional: [`BlockDevice::is_writable`]
//! defaults to `false` and [`BlockDevice::write_blocks`] defaults to
//! `EROFS`, so every existing read-only implementation keeps compiling and
//! fails closed if a writable filesystem reaches it.
//!
//! This module also provides [`PartitionDevice`], a view that turns a byte
//! range of another device into an independent [`BlockDevice`] and forwards
//! writes when the underlying device supports them.

use alloc::sync::Arc;
use alloc::vec;

use kernel_abi::Errno;
use kernel_core::{KernelError, KernelResult};

/// Logical block size used by the supported devices (512-byte sectors).
pub const BLOCK_SIZE: u32 = 512;

/// Size of a partition-table sector (LBA unit) in bytes.
pub const SECTOR_SIZE: u64 = 512;

/// A synchronous block device with optional write support.
pub trait BlockDevice: Send + Sync {
    /// Logical block size in bytes.
    fn block_size(&self) -> u32;

    /// Read whole blocks starting at block `first` into `buf`.
    ///
    /// Returns [`kernel_core::KernelError::InvalidArgument`] when `buf` is
    /// empty, is not a multiple of [`BlockDevice::block_size`], or when the
    /// requested range overflows.
    fn read_blocks(&self, first: u64, buf: &mut [u8]) -> KernelResult<()>;

    /// Whether [`Self::write_blocks`] can succeed.
    ///
    /// Read-only drivers keep the default `false`; writable drivers override
    /// it and implement [`Self::write_blocks`].
    fn is_writable(&self) -> bool {
        false
    }

    /// Write whole blocks starting at block `first` from `buf`.
    ///
    /// `buf.len()` must be a non-zero multiple of [`Self::block_size`] and
    /// the range must fit the device. The default returns `EROFS` so a
    /// read-only driver can never be written through accidentally.
    fn write_blocks(&self, _first: u64, _buf: &[u8]) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    /// Flush previously written blocks to stable storage.
    ///
    /// Devices without a write cache keep the default no-op.
    fn flush(&self) -> KernelResult<()> {
        Ok(())
    }

    /// Handle a device-specific ioctl with the raw userspace argument.
    ///
    /// The kernel validates and copies the argument; filesystem drivers never
    /// see raw pointers. Devices without ioctls return `ENOTTY`.
    fn ioctl(&self, _request: u32, _arg: u64) -> KernelResult<i64> {
        Err(KernelError::Abi(Errno::ENOTTY))
    }
}

/// View of one partition as its own [`BlockDevice`].
///
/// `start_lba` and `sectors` use 512-byte units, matching MBR/GPT fields. The
/// underlying device may use larger logical blocks, but its block size must be
/// a multiple of [`SECTOR_SIZE`] and the partition must be aligned to one
/// underlying block; otherwise [`PartitionDevice::new`] returns
/// [`KernelError::NotSupported`] or [`KernelError::InvalidArgument`]. Reads
/// and writes are translated to the parent device; writes fail with `EROFS`
/// when the parent is read-only.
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
        let absolute = self.translate(first, buf.len())?;
        self.device.read_blocks(absolute, buf)
    }

    fn is_writable(&self) -> bool {
        self.device.is_writable()
    }

    fn write_blocks(&self, first: u64, buf: &[u8]) -> KernelResult<()> {
        let absolute = self.translate(first, buf.len())?;
        self.device.write_blocks(absolute, buf)
    }

    fn flush(&self) -> KernelResult<()> {
        self.device.flush()
    }
}

impl PartitionDevice {
    /// Translate a partition-relative block range to an absolute block range.
    fn translate(&self, first: u64, len: usize) -> KernelResult<u64> {
        let block_size = self.device.block_size();
        if block_size < BLOCK_SIZE || !block_size.is_multiple_of(BLOCK_SIZE) {
            return Err(KernelError::NotSupported);
        }
        let block_size = block_size as usize;
        if len == 0 || !len.is_multiple_of(block_size) {
            return Err(KernelError::InvalidArgument);
        }
        let blocks = (len / block_size) as u64;
        let end = first
            .checked_add(blocks)
            .ok_or(KernelError::InvalidArgument)?;
        if end > self.blocks {
            return Err(KernelError::InvalidArgument);
        }
        self.start_block
            .checked_add(first)
            .ok_or(KernelError::InvalidArgument)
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
    let mut copied = 0usize;
    let mut lba = first_lba;
    let mut remaining_sectors = (end - first_lba) as usize;
    // Leading unaligned sectors: fill the first device block once.
    let slot = (lba % sectors_per_block) as usize;
    if slot != 0 && remaining_sectors > 0 {
        let block = lba / sectors_per_block;
        device.read_blocks(block, &mut scratch)?;
        let available = sectors_per_block as usize - slot;
        let count = core::cmp::min(available, remaining_sectors);
        let bytes = count * SECTOR_SIZE as usize;
        let source = slot * SECTOR_SIZE as usize;
        out[copied..copied + bytes].copy_from_slice(&scratch[source..source + bytes]);
        copied += bytes;
        lba += count as u64;
        remaining_sectors -= count;
    }
    // Coalesce every full aligned device block into one device request.
    let full_blocks = remaining_sectors / sectors_per_block as usize;
    if full_blocks > 0 {
        let bytes = full_blocks * block_size as usize;
        let block = lba / sectors_per_block;
        device.read_blocks(block, &mut out[copied..copied + bytes])?;
        copied += bytes;
        lba += (full_blocks * sectors_per_block as usize) as u64;
        remaining_sectors -= full_blocks * sectors_per_block as usize;
    }
    // Trailing partial device block.
    if remaining_sectors > 0 {
        let block = lba / sectors_per_block;
        device.read_blocks(block, &mut scratch)?;
        let bytes = remaining_sectors * SECTOR_SIZE as usize;
        out[copied..copied + bytes].copy_from_slice(&scratch[..bytes]);
        copied += bytes;
    }
    debug_assert_eq!(copied, out.len());
    Ok(())
}

/// Write whole 512-byte sectors starting at LBA `first_lba` from `data`.
///
/// Mirrors [`read_sectors`]: supports devices whose logical block size is a
/// multiple of 512 by translating LBAs and read-modify-writing partial blocks.
pub(crate) fn write_sectors(
    device: &dyn BlockDevice,
    first_lba: u64,
    data: &[u8],
) -> KernelResult<()> {
    if data.is_empty() || !data.len().is_multiple_of(SECTOR_SIZE as usize) {
        return Err(KernelError::InvalidArgument);
    }
    if !device.is_writable() {
        return Err(KernelError::Abi(Errno::EROFS));
    }
    let block_size = device.block_size();
    if block_size < BLOCK_SIZE || !block_size.is_multiple_of(BLOCK_SIZE) {
        return Err(KernelError::NotSupported);
    }
    let sectors_per_block = u64::from(block_size / BLOCK_SIZE);
    let sectors = data.len() as u64 / SECTOR_SIZE;
    let end = first_lba
        .checked_add(sectors)
        .ok_or(KernelError::InvalidArgument)?;
    if sectors_per_block == 1 {
        return device.write_blocks(first_lba, data);
    }

    let mut scratch = vec![0u8; block_size as usize];
    let mut copied = 0usize;
    let mut lba = first_lba;
    while lba < end {
        let block = lba / sectors_per_block;
        let slot = (lba % sectors_per_block) as usize;
        let available = sectors_per_block as usize - slot;
        let remaining = (end - lba) as usize;
        let count = core::cmp::min(available, remaining);
        let bytes = count * SECTOR_SIZE as usize;
        let offset = slot * SECTOR_SIZE as usize;
        let source = data
            .get(copied..copied + bytes)
            .ok_or(KernelError::InvalidArgument)?;
        if slot == 0 && bytes == block_size as usize {
            device.write_blocks(block, source)?;
        } else {
            device.read_blocks(block, &mut scratch)?;
            scratch
                .get_mut(offset..offset + bytes)
                .ok_or(KernelError::InvalidArgument)?
                .copy_from_slice(source);
            device.write_blocks(block, &scratch)?;
        }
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

    use kernel_core::sync::SpinLock;
    use kernel_core::{KernelError, KernelResult};

    use super::BlockDevice;

    /// In-memory read-write block device used by host tests.
    pub(crate) struct VecBlockDevice {
        data: SpinLock<Vec<u8>>,
        block_size: u32,
    }

    impl VecBlockDevice {
        pub(crate) fn from_bytes(block_size: u32, data: Vec<u8>) -> Self {
            assert!(block_size > 0);
            assert!(data.len().is_multiple_of(block_size as usize));
            Self {
                data: SpinLock::new(data),
                block_size,
            }
        }

        /// Copy out one byte range for assertions.
        pub(crate) fn snapshot(&self, offset: usize, len: usize) -> Vec<u8> {
            self.data.lock()[offset..offset + len].to_vec()
        }

        /// Total device length in bytes.
        pub(crate) fn len(&self) -> usize {
            self.data.lock().len()
        }

        fn range(&self, first: u64, len: usize) -> KernelResult<(usize, usize)> {
            let block_size = self.block_size as usize;
            if len == 0 || !len.is_multiple_of(block_size) {
                return Err(KernelError::InvalidArgument);
            }
            let offset = usize::try_from(first)
                .ok()
                .and_then(|block| block.checked_mul(block_size))
                .ok_or(KernelError::InvalidArgument)?;
            let end = offset
                .checked_add(len)
                .ok_or(KernelError::InvalidArgument)?;
            if end > self.data.lock().len() {
                return Err(KernelError::Io);
            }
            Ok((offset, end))
        }
    }

    impl BlockDevice for VecBlockDevice {
        fn block_size(&self) -> u32 {
            self.block_size
        }

        fn read_blocks(&self, first: u64, buf: &mut [u8]) -> KernelResult<()> {
            let (offset, end) = self.range(first, buf.len())?;
            buf.copy_from_slice(&self.data.lock()[offset..end]);
            Ok(())
        }

        fn is_writable(&self) -> bool {
            true
        }

        fn write_blocks(&self, first: u64, buf: &[u8]) -> KernelResult<()> {
            let (offset, end) = self.range(first, buf.len())?;
            self.data.lock()[offset..end].copy_from_slice(buf);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::sync::Arc;

    use kernel_abi::Errno;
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
    fn read_only_devices_fail_closed_on_writes() {
        struct ReadOnly;

        impl BlockDevice for ReadOnly {
            fn block_size(&self) -> u32 {
                BLOCK_SIZE
            }

            fn read_blocks(&self, _first: u64, buf: &mut [u8]) -> KernelResult<()> {
                buf.fill(0);
                Ok(())
            }
        }

        let device = ReadOnly;
        assert!(!device.is_writable());
        assert_eq!(device.flush(), Ok(()));
        assert_eq!(
            device.write_blocks(0, &[0u8; 512]),
            Err(KernelError::Abi(Errno::EROFS))
        );
    }

    #[test]
    fn partition_device_forwards_writes_to_the_parent() {
        let inner = Arc::new(patterned(512, 16));
        let device: Arc<dyn BlockDevice> = inner.clone();
        let partition = PartitionDevice::new(device, 4, 8).unwrap();
        assert!(partition.is_writable());

        let payload = [0xa5u8; 1024];
        partition.write_blocks(2, &payload).unwrap();
        assert_eq!(inner.snapshot(6 * 512, 1024), payload);
        assert_eq!(partition.flush(), Ok(()));

        assert_eq!(
            partition.write_blocks(8, &payload),
            Err(KernelError::InvalidArgument)
        );
        assert_eq!(
            partition.write_blocks(0, &[0u8; 513]),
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
