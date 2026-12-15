//! Open-file abstraction, filesystem driver and mount traits.

use kernel_abi::Errno;
use kernel_abi::flags::OpenFlags;
use kernel_abi::types::Off;
use kernel_abi::types::seek;
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;

use super::node::InodeRef;

/// An open file: an inode plus a cursor and open flags.
pub trait File: Send {
    fn inode(&self) -> &InodeRef;
    fn offset(&self) -> u64;
    fn read(&mut self, buf: &mut [u8]) -> KernelResult<usize>;
    fn write(&mut self, data: &[u8]) -> KernelResult<usize>;
    fn seek(&mut self, offset: Off, whence: i32) -> KernelResult<u64>;
}

/// Generic [`File`] implementation over an [`Inode`](super::node::Inode).
pub struct InodeFile {
    inode: InodeRef,
    offset: u64,
    flags: OpenFlags,
}

impl InodeFile {
    pub fn new(inode: InodeRef, flags: OpenFlags) -> Self {
        Self {
            inode,
            offset: 0,
            flags,
        }
    }

    /// Open an inode, validating the directory-related flags.
    pub fn open(inode: InodeRef, flags: OpenFlags) -> KernelResult<Self> {
        let file_type = inode.file_type();
        if file_type.is_dir() && (flags.bits() & 0o3) != 0 {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        if flags.contains(OpenFlags::DIRECTORY) && !file_type.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        Ok(Self::new(inode, flags))
    }

    pub fn readable(&self) -> bool {
        (self.flags.bits() & 0o3) != 0o1
    }

    pub fn writable(&self) -> bool {
        (self.flags.bits() & 0o3) != 0
    }

    pub fn inode_ref(&self) -> &InodeRef {
        &self.inode
    }
}

impl File for InodeFile {
    fn inode(&self) -> &InodeRef {
        &self.inode
    }

    fn offset(&self) -> u64 {
        self.offset
    }

    fn read(&mut self, buf: &mut [u8]) -> KernelResult<usize> {
        if !self.readable() {
            return Err(KernelError::Abi(Errno::EBADF));
        }
        let read = self.inode.read(self.offset, buf)?;
        self.offset += read as u64;
        Ok(read)
    }

    fn write(&mut self, data: &[u8]) -> KernelResult<usize> {
        if !self.writable() {
            return Err(KernelError::Abi(Errno::EBADF));
        }
        if self.flags.contains(OpenFlags::APPEND) {
            self.offset = self.inode.size();
        }
        let written = self.inode.write(self.offset, data)?;
        self.offset += written as u64;
        Ok(written)
    }

    fn seek(&mut self, offset: Off, whence: i32) -> KernelResult<u64> {
        let base: i128 = match whence {
            seek::SET => 0,
            seek::CUR => self.offset as i128,
            seek::END => self.inode.size() as i128,
            _ => return Err(KernelError::InvalidArgument),
        };
        let new_offset = base + offset.get() as i128;
        if new_offset < 0 {
            return Err(KernelError::InvalidArgument);
        }
        if new_offset > u64::MAX as i128 {
            return Err(KernelError::Abi(Errno::EOVERFLOW));
        }
        self.offset = new_offset as u64;
        Ok(self.offset)
    }
}

/// Filesystem usage counters returned by [`FileSystem::statfs`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatFs {
    pub block_size: u32,
    pub blocks: u64,
    pub blocks_free: u64,
    pub blocks_available: u64,
    pub files: u64,
    pub files_free: u64,
    pub name_len: u32,
}

/// A filesystem driver.
pub trait FileSystem: Send + Sync {
    fn name(&self) -> &'static str;

    /// Return the root inode of a freshly mounted instance.
    fn mount(&self, source: &str, flags: MountFlags) -> KernelResult<InodeRef>;

    /// Return the root inode after applying mount `data` options.
    ///
    /// Drivers that do not parse mount options inherit the default, which
    /// ignores `data` and delegates to [`Self::mount`]. `tmpfs` overrides it to
    /// validate `mode=`/`size=` and apply them to the new root inode.
    fn mount_with_data(
        &self,
        source: &str,
        flags: MountFlags,
        data: &str,
    ) -> KernelResult<InodeRef> {
        let _ = data;
        self.mount(source, flags)
    }

    fn statfs(&self) -> KernelResult<StatFs> {
        Err(KernelError::NotSupported)
    }

    fn sync(&self) -> KernelResult<()> {
        Ok(())
    }
}

/// A mounted filesystem instance.
pub trait Mount: Send + Sync {
    fn target(&self) -> &str;
    fn root(&self) -> &InodeRef;
    fn flags(&self) -> MountFlags;
    fn filesystem_name(&self) -> &'static str;
    fn id(&self) -> u64;
}
