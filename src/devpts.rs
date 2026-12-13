//! Minimal `devpts` driver.
//!
//! systemd mounts a `devpts` instance on `/dev/pts` during early boot. The
//! native PTY pairs live in the kernel descriptor layer, which intercepts
//! `/dev/ptmx` and `/dev/pts/N` before the VFS; this driver only provides the
//! directory and the metadata those paths need:
//!
//! | Node | Metadata |
//! |---|---|
//! | `/dev/pts` | directory, mode `0o755` |
//! | `ptmx` | character device `5:2`, mode `0o666` |
//! | `<N>` | character device `136:N`, mode `0o620` (allocated by the PTY layer) |
//!
//! Reads and writes on the synthetic nodes answer `ENXIO` because the real
//! I/O is served by the opened PTY pair, and every mutation fails with
//! `EROFS`.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::vfs::{DirEntry, FileSystem, FileType, Inode, InodeRef, S_IFCHR, S_IFDIR};

/// Inode number of the devpts root.
const ROOT_INO: u64 = 1;
/// Inode number of the static `ptmx` node.
const PTMX_INO: u64 = 2;
/// Base of the inode range handed to slave nodes.
const SLAVE_INO_BASE: u64 = 0x1000;
/// Root directory mode.
const ROOT_MODE: u32 = S_IFDIR | 0o755;
/// `/dev/pts/ptmx` mode.
const PTMX_MODE: u32 = S_IFCHR | 0o666;
/// Slave mode: owner `rw`, group `w`.
const SLAVE_MODE: u32 = S_IFCHR | 0o620;
/// Linux Unix98 PTY slave major.
const DEVPTS_MAJOR: u32 = 136;
/// Linux `/dev/ptmx` major/minor.
const PTMX_MAJOR: u32 = 5;
const PTMX_MINOR: u32 = 2;

/// One synthetic node of the devpts tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Node {
    Root,
    Ptmx,
    Slave(u32),
}

impl Node {
    fn ino(self) -> u64 {
        match self {
            Self::Root => ROOT_INO,
            Self::Ptmx => PTMX_INO,
            Self::Slave(number) => SLAVE_INO_BASE + u64::from(number),
        }
    }

    fn mode(self) -> Mode {
        match self {
            Self::Root => Mode::new(ROOT_MODE),
            Self::Ptmx => Mode::new(PTMX_MODE),
            Self::Slave(_) => Mode::new(SLAVE_MODE),
        }
    }

    fn file_type(self) -> FileType {
        match self {
            Self::Root => FileType::Dir,
            Self::Ptmx | Self::Slave(_) => FileType::CharDevice,
        }
    }

    fn lookup(self, name: &str) -> KernelResult<InodeRef> {
        if name.is_empty() {
            return Err(KernelError::InvalidArgument);
        }
        let node = match self {
            Self::Root if name == "ptmx" => Self::Ptmx,
            Self::Root => {
                if !name.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(KernelError::NotFound);
                }
                let number = name.parse::<u32>().map_err(|_| KernelError::NotFound)?;
                Self::Slave(number)
            }
            Self::Ptmx | Self::Slave(_) => return Err(KernelError::Abi(Errno::ENOTDIR)),
        };
        Ok(Arc::new(DevPtsNode { node }))
    }

    fn readdir(self) -> KernelResult<Vec<DirEntry>> {
        if self != Self::Root {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        Ok(alloc::vec![
            DirEntry::new(String::from("."), Ino::new(ROOT_INO), FileType::Dir),
            DirEntry::new(String::from(".."), Ino::new(ROOT_INO), FileType::Dir),
            DirEntry::new(
                String::from("ptmx"),
                Ino::new(PTMX_INO),
                FileType::CharDevice
            ),
        ])
    }

    fn read(self) -> KernelResult<usize> {
        match self {
            Self::Root => Err(KernelError::Abi(Errno::EISDIR)),
            Self::Ptmx | Self::Slave(_) => Err(KernelError::Abi(Errno::ENXIO)),
        }
    }
}

/// Read-only `devpts` driver over the native PTY registry.
#[derive(Clone, Copy, Debug, Default)]
pub struct DevPtsFs;

impl DevPtsFs {
    pub const fn new() -> Self {
        Self
    }
}

impl FileSystem for DevPtsFs {
    fn name(&self) -> &'static str {
        "devpts"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Ok(Arc::new(DevPtsNode { node: Node::Root }))
    }
}

/// Inode wrapper over one synthetic devpts node.
struct DevPtsNode {
    node: Node,
}

impl Inode for DevPtsNode {
    fn ino(&self) -> Ino {
        Ino::new(self.node.ino())
    }

    fn mode(&self) -> Mode {
        self.node.mode()
    }

    fn size(&self) -> u64 {
        0
    }

    fn file_type(&self) -> FileType {
        self.node.file_type()
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        self.node.lookup(name)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        self.node.readdir()
    }

    fn create(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn mkdir(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn unlink(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn rmdir(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn read(&self, _offset: u64, _buf: &mut [u8]) -> KernelResult<usize> {
        self.node.read()
    }

    fn write(&self, _offset: u64, _data: &[u8]) -> KernelResult<usize> {
        match self.node {
            Node::Root => Err(KernelError::Abi(Errno::EISDIR)),
            Node::Ptmx | Node::Slave(_) => Err(KernelError::Abi(Errno::ENXIO)),
        }
    }

    fn truncate(&self, _size: u64) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }
}

/// `major:minor` pair of a devpts slave.
pub fn slave_device_numbers(number: u32) -> (u32, u32) {
    (DEVPTS_MAJOR, number)
}

/// `major:minor` pair of `/dev/pts/ptmx`.
pub fn ptmx_device_numbers() -> (u32, u32) {
    (PTMX_MAJOR, PTMX_MINOR)
}

#[cfg(test)]
mod tests;
