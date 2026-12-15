//! Error conversion from `ext4-ro` into `KernelError`.

use kernel_abi::Errno;
use kernel_core::KernelError;

use ext4_ro::{Error as Ext4Error, WriteError};

/// Map a kernel block-layer error into the `ext4-ro` error vocabulary.
pub(crate) fn map_device_error(error: KernelError) -> Ext4Error {
    match error {
        KernelError::NoMemory => Ext4Error::NoMemory,
        KernelError::InvalidArgument => Ext4Error::InvalidArgument,
        _ => Ext4Error::Io,
    }
}

pub(crate) fn map_error(error: Ext4Error) -> KernelError {
    match error {
        Ext4Error::Io => KernelError::Io,
        Ext4Error::InvalidArgument => KernelError::InvalidArgument,
        Ext4Error::BadMagic
        | Ext4Error::InvalidSuperblock
        | Ext4Error::Corrupted
        | Ext4Error::OutOfBounds
        | Ext4Error::NotClean
        | Ext4Error::NeedsRecovery
        | Ext4Error::DeletedInode
        | Ext4Error::InvalidInode => KernelError::Corrupted,
        Ext4Error::UnsupportedFeature | Ext4Error::UnsupportedBlockSize => {
            KernelError::NotSupported
        }
        Ext4Error::NotFound => KernelError::NotFound,
        Ext4Error::NotADirectory => KernelError::Abi(Errno::ENOTDIR),
        Ext4Error::NotAFile => KernelError::Abi(Errno::EISDIR),
        Ext4Error::NotASymlink | Ext4Error::InvalidPath | Ext4Error::InvalidName => {
            KernelError::InvalidArgument
        }
        Ext4Error::NameTooLong => KernelError::Abi(Errno::ENAMETOOLONG),
        Ext4Error::TooManySymlinks => KernelError::Abi(Errno::ELOOP),
        Ext4Error::NoMemory => KernelError::NoMemory,
    }
}

/// Map a mutating-operation error to the closest `errno`.
pub(crate) fn map_write_error(error: WriteError) -> KernelError {
    match error {
        WriteError::Filesystem(inner) => map_error(inner),
        WriteError::NoSpace => KernelError::Abi(Errno::ENOSPC),
        WriteError::AlreadyExists => KernelError::AlreadyExists,
        WriteError::FileTooLarge => KernelError::Abi(Errno::EFBIG),
        WriteError::NotEmpty => KernelError::Abi(Errno::ENOTEMPTY),
        WriteError::IsADirectory => KernelError::Abi(Errno::EISDIR),
        WriteError::TooManyLinks => KernelError::Abi(Errno::EMLINK),
        WriteError::InvalidRename => KernelError::Abi(Errno::EINVAL),
    }
}
