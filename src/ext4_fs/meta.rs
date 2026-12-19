//! Helpers shared by the ext4 adapter metadata and device-node paths.

use kernel_abi::Errno;
use kernel_abi::structs::Timespec;
use kernel_core::KernelError;

use ext4_ro::{Error as Ext4Error, Inode as Ext4Inode, WriteError};

use crate::vfs::S_IFMT;

/// Combine the current type bits with the requested permission bits.
///
/// `chmod(2)` never changes the file type, so the `S_IFMT` bits come from the
/// current effective mode and only `requested & 0o7777` is applied.
pub(crate) fn merge_mode(current: u32, requested: u32) -> u32 {
    (current & S_IFMT) | (requested & 0o7777)
}

/// Clamp a VFS timestamp to ext4's 32-bit second range.
pub(crate) fn timespec_seconds(time: Timespec) -> u32 {
    if time.tv_sec <= 0 {
        0
    } else if time.tv_sec >= i64::from(u32::MAX) {
        u32::MAX
    } else {
        time.tv_sec as u32
    }
}

/// Convert a Linux `dev_t` value into the encoded ext4 device field.
pub(crate) fn ext4_device_field(dev: u64) -> u32 {
    let raw = (dev & 0xffff_ffff) as u32;
    let major = (raw >> 8) & 0xfff;
    let minor = (raw & 0xff) | ((raw >> 12) & 0xfff00);
    Ext4Inode::encode_device(major, minor)
}

/// Decode the ext4 device field into a Linux `dev_t` value.
#[cfg(test)]
pub(crate) fn linux_device_number(field: u32) -> u64 {
    let (major, minor) = Ext4Inode::decode_device(field);
    u64::from(Ext4Inode::encode_device(major, minor))
}

/// Map an ext4 xattr error to the errno Linux reports for `*xattr(2)`.
pub(crate) fn map_xattr_error(error: Ext4Error) -> KernelError {
    match error {
        Ext4Error::NotFound => KernelError::Abi(Errno::ENODATA),
        Ext4Error::UnsupportedFeature => KernelError::Abi(Errno::EOPNOTSUPP),
        other => super::map_error(other),
    }
}

/// Map a mutating ext4 xattr error to the closest errno.
pub(crate) fn map_xattr_write_error(error: WriteError) -> KernelError {
    match error {
        WriteError::Filesystem(inner) => map_xattr_error(inner),
        other => super::map_write_error(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_mode_keeps_type_bits_and_masks_permissions() {
        assert_eq!(merge_mode(0o100644, 0o4755), 0o100000 | 0o4755);
        assert_eq!(merge_mode(0o040755, 0o100_00700), 0o040000 | 0o0700);
        assert_eq!(merge_mode(0o100644, 0o7777), 0o100000 | 0o7777);
    }

    #[test]
    fn timestamps_clamp_to_ext4_range() {
        assert_eq!(timespec_seconds(Timespec::new(-1, 0)), 0);
        assert_eq!(timespec_seconds(Timespec::new(123, 999)), 123);
        assert_eq!(timespec_seconds(Timespec::new(i64::MAX, 0)), u32::MAX);
    }

    #[test]
    fn device_fields_round_trip_common_numbers() {
        let field = ext4_device_field((259 << 8) | 7);
        assert_eq!(field, ext4_ro::Inode::encode_device(259, 7));
        assert_eq!(linux_device_number(field), (259 << 8) | 7);
        let field = ext4_device_field((13 << 8) | 1);
        assert_eq!(linux_device_number(field), (13 << 8) | 1);
    }
}
