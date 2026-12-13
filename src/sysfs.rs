//! Minimal read-only sysfs.
//!
//! The driver exposes the device-model slice that systemd/udev need to
//! enumerate the console and serial terminals:
//!
//! ```text
//! /sys/class/tty/{console,tty1,ttyS0}/{dev,uevent,subsystem}
//! /sys/devices/virtual/tty/{console,tty1,ttyS0}/{dev,uevent,subsystem}
//! /sys/fs/cgroup
//! ```
//!
//! `dev` reports the Linux `major:minor` pair, `uevent` the hotplug-style
//! `MAJOR`/`MINOR`/`DEVNAME` keys and `subsystem` is a symlink to
//! `/sys/class/tty`. Every inode is synthetic and read-only: mutations fail
//! with `EROFS` and nothing is cached between operations.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::vfs::{DirEntry, FileSystem, FileType, Inode, InodeRef, S_IFDIR, S_IFLNK, S_IFREG};

/// Root inode number.
const ROOT_INO: u64 = 1;
/// Inode of `/sys/class`.
const CLASS_INO: u64 = 2;
/// Inode of `/sys/class/tty`.
const CLASS_TTY_INO: u64 = 3;
/// Inode of `/sys/devices`.
const DEVICES_INO: u64 = 4;
/// Inode of `/sys/devices/virtual`.
const DEVICES_VIRTUAL_INO: u64 = 5;
/// Inode of `/sys/devices/virtual/tty`.
const DEVICES_VIRTUAL_TTY_INO: u64 = 6;
/// Inode of `/sys/fs`.
const FS_INO: u64 = 7;
/// Inode of `/sys/fs/cgroup`, the cgroup2 mount target.
const FS_CGROUP_INO: u64 = 8;
/// Base of the per-device inode range; eight values are reserved per device.
const DEVICE_INO_BASE: u64 = 64;
/// Directory mode.
const DIR_MODE: u32 = S_IFDIR | 0o555;
/// Attribute file mode.
const ATTR_MODE: u32 = S_IFREG | 0o444;
/// Symlink mode.
const LINK_MODE: u32 = S_IFLNK | 0o777;

/// One terminal device published under `class/tty` and `devices`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TtyDevice {
    name: &'static str,
    major: u32,
    minor: u32,
}

/// Terminals matched by the fixed devtmpfs nodes.
const TTY_DEVICES: [TtyDevice; 3] = [
    TtyDevice {
        name: "console",
        major: 5,
        minor: 1,
    },
    TtyDevice {
        name: "tty1",
        major: 4,
        minor: 1,
    },
    TtyDevice {
        name: "ttyS0",
        major: 4,
        minor: 64,
    },
];

/// One attribute inside a device directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attribute {
    Dev,
    Uevent,
    Subsystem,
}

impl Attribute {
    const ALL: [Self; 3] = [Self::Dev, Self::Uevent, Self::Subsystem];

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "dev" => Some(Self::Dev),
            "uevent" => Some(Self::Uevent),
            "subsystem" => Some(Self::Subsystem),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Uevent => "uevent",
            Self::Subsystem => "subsystem",
        }
    }

    fn index(self) -> u64 {
        match self {
            Self::Dev => 0,
            Self::Uevent => 1,
            Self::Subsystem => 2,
        }
    }

    fn mode(self) -> Mode {
        match self {
            Self::Subsystem => Mode::new(LINK_MODE),
            Self::Dev | Self::Uevent => Mode::new(ATTR_MODE),
        }
    }

    fn file_type(self) -> FileType {
        match self {
            Self::Subsystem => FileType::Symlink,
            Self::Dev | Self::Uevent => FileType::File,
        }
    }

    fn content(self, device: TtyDevice) -> Vec<u8> {
        match self {
            Self::Dev => format!("{}:{}\n", device.major, device.minor).into_bytes(),
            Self::Uevent => format!(
                "MAJOR={}\nMINOR={}\nDEVNAME={}\n",
                device.major, device.minor, device.name
            )
            .into_bytes(),
            Self::Subsystem => b"/sys/class/tty".to_vec(),
        }
    }
}

/// One node of the synthetic tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Node {
    Root,
    Class,
    ClassTty,
    Devices,
    DevicesVirtual,
    DevicesVirtualTty,
    Fs,
    FsCgroup,
    Tty { index: usize, class: bool },
    Attr { index: usize, attr: Attribute },
}

impl Node {
    fn device(self) -> Option<TtyDevice> {
        match self {
            Self::Tty { index, .. } | Self::Attr { index, .. } => TTY_DEVICES.get(index).copied(),
            _ => None,
        }
    }

    fn ino(self) -> u64 {
        match self {
            Self::Root => ROOT_INO,
            Self::Class => CLASS_INO,
            Self::ClassTty => CLASS_TTY_INO,
            Self::Devices => DEVICES_INO,
            Self::DevicesVirtual => DEVICES_VIRTUAL_INO,
            Self::DevicesVirtualTty => DEVICES_VIRTUAL_TTY_INO,
            Self::Fs => FS_INO,
            Self::FsCgroup => FS_CGROUP_INO,
            Self::Tty { index, .. } => DEVICE_INO_BASE + index as u64 * 8,
            Self::Attr { index, attr } => DEVICE_INO_BASE + index as u64 * 8 + 1 + attr.index(),
        }
    }

    fn mode(self) -> Mode {
        match self {
            Self::Attr { attr, .. } => attr.mode(),
            _ => Mode::new(DIR_MODE),
        }
    }

    fn file_type(self) -> FileType {
        match self {
            Self::Attr { attr, .. } => attr.file_type(),
            _ => FileType::Dir,
        }
    }

    fn size(self) -> u64 {
        if let Self::Attr { attr, .. } = self
            && let Some(device) = self.device()
        {
            return attr.content(device).len() as u64;
        }
        0
    }

    fn lookup(self, name: &str) -> KernelResult<InodeRef> {
        if name.is_empty() {
            return Err(KernelError::InvalidArgument);
        }
        let node = match self {
            Self::Root => match name {
                "class" => Self::Class,
                "devices" => Self::Devices,
                "fs" => Self::Fs,
                _ => return Err(KernelError::NotFound),
            },
            Self::Class => match name {
                "tty" => Self::ClassTty,
                _ => return Err(KernelError::NotFound),
            },
            Self::ClassTty | Self::DevicesVirtualTty => {
                let index = tty_index(name).ok_or(KernelError::NotFound)?;
                Self::Tty {
                    index,
                    class: self == Self::ClassTty,
                }
            }
            Self::Devices => match name {
                "virtual" => Self::DevicesVirtual,
                _ => return Err(KernelError::NotFound),
            },
            Self::DevicesVirtual => match name {
                "tty" => Self::DevicesVirtualTty,
                _ => return Err(KernelError::NotFound),
            },
            Self::Fs => match name {
                "cgroup" => Self::FsCgroup,
                _ => return Err(KernelError::NotFound),
            },
            Self::FsCgroup => return Err(KernelError::NotFound),
            Self::Tty { index, .. } => {
                let attr = Attribute::from_name(name).ok_or(KernelError::NotFound)?;
                Self::Attr { index, attr }
            }
            Self::Attr { .. } => return Err(KernelError::Abi(Errno::ENOTDIR)),
        };
        Ok(Arc::new(SysNode { node }))
    }

    fn readdir(self) -> KernelResult<Vec<DirEntry>> {
        let mut entries = Vec::new();
        match self {
            Self::Root => {
                push_dots(&mut entries, self.ino(), self.ino());
                entries.push(entry("class", CLASS_INO, FileType::Dir));
                entries.push(entry("devices", DEVICES_INO, FileType::Dir));
                entries.push(entry("fs", FS_INO, FileType::Dir));
            }
            Self::Class => {
                push_dots(&mut entries, self.ino(), ROOT_INO);
                entries.push(entry("tty", CLASS_TTY_INO, FileType::Dir));
            }
            Self::ClassTty => {
                push_dots(&mut entries, self.ino(), CLASS_INO);
                push_ttys(&mut entries, true);
            }
            Self::Devices => {
                push_dots(&mut entries, self.ino(), ROOT_INO);
                entries.push(entry("virtual", DEVICES_VIRTUAL_INO, FileType::Dir));
            }
            Self::DevicesVirtual => {
                push_dots(&mut entries, self.ino(), DEVICES_INO);
                entries.push(entry("tty", DEVICES_VIRTUAL_TTY_INO, FileType::Dir));
            }
            Self::DevicesVirtualTty => {
                push_dots(&mut entries, self.ino(), DEVICES_VIRTUAL_INO);
                push_ttys(&mut entries, false);
            }
            Self::Fs => {
                push_dots(&mut entries, self.ino(), ROOT_INO);
                entries.push(entry("cgroup", FS_CGROUP_INO, FileType::Dir));
            }
            Self::FsCgroup => push_dots(&mut entries, self.ino(), FS_INO),
            Self::Tty { index, class } => {
                let parent = if class {
                    CLASS_TTY_INO
                } else {
                    DEVICES_VIRTUAL_TTY_INO
                };
                push_dots(&mut entries, self.ino(), parent);
                for attr in Attribute::ALL {
                    let node = Self::Attr { index, attr };
                    entries.push(entry(attr.name(), node.ino(), node.file_type()));
                }
            }
            Self::Attr { .. } => return Err(KernelError::Abi(Errno::ENOTDIR)),
        }
        Ok(entries)
    }

    fn read(self, offset: u64, buffer: &mut [u8]) -> KernelResult<usize> {
        let Some(device) = self.device() else {
            return Err(KernelError::Abi(Errno::EISDIR));
        };
        let Self::Attr { attr, .. } = self else {
            return Err(KernelError::Abi(Errno::EISDIR));
        };
        Ok(copy_out(&attr.content(device), offset, buffer))
    }
}

fn tty_index(name: &str) -> Option<usize> {
    TTY_DEVICES.iter().position(|device| device.name == name)
}

fn entry(name: &str, ino: u64, file_type: FileType) -> DirEntry {
    DirEntry::new(String::from(name), Ino::new(ino), file_type)
}

fn push_ttys(entries: &mut Vec<DirEntry>, class: bool) {
    for (index, device) in TTY_DEVICES.iter().enumerate() {
        let node = Node::Tty { index, class };
        entries.push(entry(device.name, node.ino(), node.file_type()));
    }
}

fn push_dots(entries: &mut Vec<DirEntry>, ino: u64, parent: u64) {
    entries.push(entry(".", ino, FileType::Dir));
    entries.push(entry("..", parent, FileType::Dir));
}

fn copy_out(data: &[u8], offset: u64, buf: &mut [u8]) -> usize {
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    if start >= data.len() || buf.is_empty() {
        return 0;
    }
    let count = buf.len().min(data.len() - start);
    buf[..count].copy_from_slice(&data[start..start + count]);
    count
}

/// Read-only sysfs driver.
#[derive(Clone, Copy, Debug, Default)]
pub struct SysFs;

impl SysFs {
    pub const fn new() -> Self {
        Self
    }
}

impl FileSystem for SysFs {
    fn name(&self) -> &'static str {
        "sysfs"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Ok(Arc::new(SysNode { node: Node::Root }))
    }
}

/// Inode wrapper over one synthetic sysfs node.
struct SysNode {
    node: Node,
}

impl Inode for SysNode {
    fn ino(&self) -> Ino {
        Ino::new(self.node.ino())
    }

    fn mode(&self) -> Mode {
        self.node.mode()
    }

    fn size(&self) -> u64 {
        self.node.size()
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

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        self.node.read(offset, buf)
    }

    fn write(&self, _offset: u64, _data: &[u8]) -> KernelResult<usize> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn truncate(&self, _size: u64) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }
}

#[cfg(test)]
mod tests;
