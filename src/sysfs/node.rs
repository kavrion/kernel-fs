//! Synthetic sysfs node tree: lookup, readdir, attributes and inodes.
//!
//! Every node is derived from the fixed tree below, the class inventories and,
//! for block devices, the live devfs snapshot. Device directories share their
//! inode between `/sys/class/<class>/<name>` and
//! `/sys/devices/virtual/<class>/<name>`; each class reserves an inode range so
//! no two devices collide.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};

use crate::vfs::{DirEntry, FileType, Inode, InodeRef, S_IFDIR};

use super::attr::Attribute;
use super::catalog::{Class, Device};

/// Root inode number.
pub(super) const ROOT_INO: u64 = 1;
/// Inode of `/sys/class`.
pub(super) const CLASS_INO: u64 = 2;
/// Inode of `/sys/devices`.
pub(super) const DEVICES_INO: u64 = 4;
/// Inode of `/sys/devices/virtual`.
pub(super) const DEVICES_VIRTUAL_INO: u64 = 5;
/// Inode of `/sys/fs`.
pub(super) const FS_INO: u64 = 7;
/// Inode of `/sys/fs/cgroup`, the cgroup2 mount target.
pub(super) const FS_CGROUP_INO: u64 = 8;
/// Directory mode.
pub(super) const DIR_MODE: u32 = S_IFDIR | 0o555;
/// Number of inodes reserved per device: one directory plus up to seven
/// attributes.
const DEVICE_INO_STRIDE: u64 = 8;

/// One node of the synthetic tree.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    Root,
    Class,
    ClassDir(Class),
    Devices,
    DevicesVirtual,
    DevicesVirtualClass(Class),
    Fs,
    FsCgroup,
    Device {
        class: Class,
        slot: usize,
        device: Device,
        in_class: bool,
    },
    Attr {
        class: Class,
        slot: usize,
        device: Device,
        attr: Attribute,
    },
}

impl Node {
    fn ino(&self) -> u64 {
        match self {
            Self::Root => ROOT_INO,
            Self::Class => CLASS_INO,
            Self::ClassDir(class) => class.class_ino(),
            Self::Devices => DEVICES_INO,
            Self::DevicesVirtual => DEVICES_VIRTUAL_INO,
            Self::DevicesVirtualClass(class) => class.devices_ino(),
            Self::Fs => FS_INO,
            Self::FsCgroup => FS_CGROUP_INO,
            Self::Device { class, slot, .. } => device_ino(*class, *slot),
            Self::Attr {
                class, slot, attr, ..
            } => device_ino(*class, *slot) + 1 + attr.index(),
        }
    }

    fn mode(&self) -> Mode {
        match self {
            Self::Attr { attr, .. } => attr.mode(),
            _ => Mode::new(DIR_MODE),
        }
    }

    fn file_type(&self) -> FileType {
        match self {
            Self::Attr { attr, .. } => attr.file_type(),
            _ => FileType::Dir,
        }
    }

    fn size(&self) -> u64 {
        match self {
            Self::Attr {
                class,
                device,
                attr,
                ..
            } => attr
                .content(*class, device)
                .map_or(0, |content| content.len() as u64),
            _ => 0,
        }
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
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
            Self::Class => Class::ALL
                .iter()
                .find(|class| class.name() == name)
                .map(|class| Self::ClassDir(*class))
                .ok_or(KernelError::NotFound)?,
            Self::Devices => match name {
                "virtual" => Self::DevicesVirtual,
                _ => return Err(KernelError::NotFound),
            },
            Self::DevicesVirtual => Class::ALL
                .iter()
                .find(|class| class.name() == name)
                .map(|class| Self::DevicesVirtualClass(*class))
                .ok_or(KernelError::NotFound)?,
            Self::ClassDir(class) => Self::lookup_device(*class, name, true)?,
            Self::DevicesVirtualClass(class) => Self::lookup_device(*class, name, false)?,
            Self::Device {
                class,
                slot,
                device,
                in_class,
            } => {
                let attr = Attribute::from_name(name)
                    .filter(|attr| Attribute::list(*class, *in_class).contains(attr))
                    .ok_or(KernelError::NotFound)?;
                Self::Attr {
                    class: *class,
                    slot: *slot,
                    device: device.clone(),
                    attr,
                }
            }
            Self::Attr { .. } => return Err(KernelError::Abi(Errno::ENOTDIR)),
            Self::Fs => match name {
                "cgroup" => Self::FsCgroup,
                _ => return Err(KernelError::NotFound),
            },
            Self::FsCgroup => return Err(KernelError::NotFound),
        };
        Ok(Arc::new(SysNode::new(node)))
    }

    fn lookup_device(class: Class, name: &str, in_class: bool) -> KernelResult<Self> {
        let devices = class.devices();
        let Some((slot, device)) = devices
            .iter()
            .enumerate()
            .find(|(_, device)| device.name == name)
        else {
            return Err(KernelError::NotFound);
        };
        Ok(Self::Device {
            class,
            slot,
            device: device.clone(),
            in_class,
        })
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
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
                push_classes(&mut entries, true);
            }
            Self::ClassDir(class) => {
                push_dots(&mut entries, self.ino(), CLASS_INO);
                push_devices(&mut entries, *class);
            }
            Self::Devices => {
                push_dots(&mut entries, self.ino(), ROOT_INO);
                entries.push(entry("virtual", DEVICES_VIRTUAL_INO, FileType::Dir));
            }
            Self::DevicesVirtual => {
                push_dots(&mut entries, self.ino(), DEVICES_INO);
                push_classes(&mut entries, false);
            }
            Self::DevicesVirtualClass(class) => {
                push_dots(&mut entries, self.ino(), DEVICES_VIRTUAL_INO);
                push_devices(&mut entries, *class);
            }
            Self::Fs => {
                push_dots(&mut entries, self.ino(), ROOT_INO);
                entries.push(entry("cgroup", FS_CGROUP_INO, FileType::Dir));
            }
            Self::FsCgroup => push_dots(&mut entries, self.ino(), FS_INO),
            Self::Device {
                class,
                slot,
                in_class,
                ..
            } => {
                let parent = if *in_class {
                    class.class_ino()
                } else {
                    class.devices_ino()
                };
                push_dots(&mut entries, self.ino(), parent);
                let base = device_ino(*class, *slot) + 1;
                for attr in Attribute::list(*class, *in_class) {
                    entries.push(entry(attr.name(), base + attr.index(), attr.file_type()));
                }
            }
            Self::Attr { .. } => return Err(KernelError::Abi(Errno::ENOTDIR)),
        }
        Ok(entries)
    }

    fn read(&self, offset: u64, buffer: &mut [u8]) -> KernelResult<usize> {
        let Self::Attr {
            class,
            device,
            attr,
            ..
        } = self
        else {
            return Err(KernelError::Abi(Errno::EISDIR));
        };
        let content = attr.content(*class, device).ok_or(KernelError::NotFound)?;
        Ok(copy_out(&content, offset, buffer))
    }
}

fn device_ino(class: Class, slot: usize) -> u64 {
    class.device_ino_base() + slot as u64 * DEVICE_INO_STRIDE
}

fn entry(name: &str, ino: u64, file_type: FileType) -> DirEntry {
    DirEntry::new(String::from(name), Ino::new(ino), file_type)
}

fn push_devices(entries: &mut Vec<DirEntry>, class: Class) {
    for (slot, device) in class.devices().iter().enumerate() {
        entries.push(entry(&device.name, device_ino(class, slot), FileType::Dir));
    }
}

fn push_classes(entries: &mut Vec<DirEntry>, in_class: bool) {
    for class in Class::ALL {
        let ino = if in_class {
            class.class_ino()
        } else {
            class.devices_ino()
        };
        entries.push(entry(class.name(), ino, FileType::Dir));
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

/// Inode wrapper over one synthetic sysfs node.
pub(super) struct SysNode {
    node: Node,
}

impl SysNode {
    fn new(node: Node) -> Self {
        Self { node }
    }

    /// Root of a freshly mounted sysfs instance.
    pub(super) fn root() -> Self {
        Self::new(Node::Root)
    }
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
