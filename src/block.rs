//! Block-device contract used by on-disk filesystem drivers.
//!
//! The VFS layer does not own hardware. Filesystem adapters receive a
//! [`BlockDevice`] behind an `Arc`; the kernel implements it on top of
//! virtio-blk and host tests use in-memory or file-backed devices.
//!
//! Devices expose fixed-size logical blocks. Reads are synchronous and
//! read-only: `buf.len()` must be a non-zero multiple of [`BlockDevice::block_size`].
//! Implementations validate the range and never write to the device.

use kernel_core::KernelResult;

/// Logical block size used by the supported devices (512-byte sectors).
pub const BLOCK_SIZE: u32 = 512;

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
