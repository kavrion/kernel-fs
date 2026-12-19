//! Synthetic sysfs node tree: lookup, readdir, attributes and inodes.
//!
//! Every node is derived from the fixed tree below, the class inventories and,
//! for block devices, the live devfs snapshot. Canonical device directories
//! live under `/sys/devices/virtual/<class>/<name>` and own the attribute
//! inodes; each class reserves an inode range so no two devices collide.
//!
//! `/sys/class/<class>/<name>` and `/sys/dev/{char,block}/MAJOR:MINOR` are
//! symlinks whose relative payload points at the canonical device directory.
//! The VFS resolves them with the generic `readlink` path, matching Linux so
//! libudev canonicalizes enumeration and uevent paths identically. DRM
//! devices add a synthetic `device/` parent directory (virtio-pci) and
//! `/sys/bus/virtio` so libdrm's `drmGetDevice2()` can classify the bus and
//! parse its device identifiers. `uevent` attributes accept synthetic action
//! writes; the rest of the tree is read-only.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};

use crate::vfs::{DirEntry, FileType, Inode, InodeRef, S_IFDIR};

use super::attr::{ATTR_MODE, Attribute, LINK_MODE, ParentAttr, SubAttr, Subdir};
use super::catalog::{Class, Device};
use super::uevent::{self, Uevent};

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
/// Inode of `/sys/dev`, the `major:minor` reverse map.
pub(super) const DEV_INO: u64 = 15;
/// Inode of `/sys/dev/char`.
pub(super) const DEV_CHAR_INO: u64 = 16;
/// Inode of `/sys/dev/block`.
pub(super) const DEV_BLOCK_INO: u64 = 17;
/// Inode of `/sys/bus`.
pub(super) const BUS_INO: u64 = 22;
/// Inode of `/sys/bus/virtio`, the target of the DRM parent `subsystem` link.
pub(super) const BUS_VIRTIO_INO: u64 = 23;
/// Directory mode.
pub(super) const DIR_MODE: u32 = S_IFDIR | 0o555;
/// First inode of the nested input directories (`capabilities/`, `id/`).
///
/// The device ranges end below 900 and class links start at 2048; eight input
/// slots with a 64-inode stride end at 1535, so the nested range does not
/// overlap other inode families.
const INPUT_SUB_INO_BASE: u64 = 1024;
/// Inodes reserved per input device for nested directories and attributes.
const INPUT_SUB_INO_STRIDE: u64 = 64;
/// Inodes reserved per nested directory (one directory plus up to fifteen
/// attributes).
const INPUT_SUBDIR_INO_STRIDE: u64 = 16;
/// First inode of the DRM parent (`device/`) directories.
///
/// The input nested range ends at 1535 and the class links start at 2048, so
/// 1536 keeps the parent directories separate from both families.
const INPUT_PARENT_SUBSYSTEM_INO: u64 = 10000;
const INPUT_PARENT_UEVENT_INO: u64 = 10001;
const DRM_PARENT_INO_BASE: u64 = 1536;
/// Inode gap between the DRM parent directories.
const DRM_PARENT_INO_STRIDE: u64 = 64;
/// First inode of the `/sys/dev/{char,block}` symlinks.
///
/// The class link range starts at 2048, so 4096 keeps both link families
/// separate from the device tree and leaves room for future classes.
const DEV_LINK_INO_BASE: u64 = 4096;
/// Inode gap between the link ranges of two classes. It is larger than the
/// 64-device capacity of the block class.
const DEV_LINK_CLASS_STRIDE: u64 = 128;
/// First inode of the `/sys/class/<class>/<device>` symlinks.
///
/// The device ranges end at 843 (drm slot 1) and the `/sys/dev` links start at
/// 4096; 2048 leaves room for the 6 + 64 + 8 + 8 + 1 + 2 class links with a
/// 64-slot stride.
const CLASS_LINK_INO_BASE: u64 = 2048;
/// Inode gap between the class link ranges of two classes.
const CLASS_LINK_CLASS_STRIDE: u64 = 64;

/// One node of the synthetic tree.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    Root,
    Class,
    ClassDir(Class),
    Devices,
    DevicesVirtual,
    DevicesVirtualClass(Class),
    Bus,
    BusVirtio,
    Fs,
    FsCgroup,
    Dev,
    DevChar,
    DevBlock,
    DevLink {
        class: Class,
        slot: usize,
        device: Device,
    },
    ClassLink {
        class: Class,
        slot: usize,
        device: Device,
    },
    Device {
        class: Class,
        slot: usize,
        device: Device,
    },
    Attr {
        class: Class,
        slot: usize,
        device: Device,
        attr: Attribute,
    },
    Subdir {
        class: Class,
        slot: usize,
        device: Device,
        subdir: Subdir,
    },
    SubAttr {
        class: Class,
        slot: usize,
        device: Device,
        subdir: Subdir,
        attr: SubAttr,
    },
    ParentDevice {
        slot: usize,
    },
    ParentAttr {
        slot: usize,
        attr: ParentAttr,
    },
    ParentDrm {
        slot: usize,
    },
    InputParentSubsystem,
    InputParentUevent,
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
            Self::Bus => BUS_INO,
            Self::BusVirtio => BUS_VIRTIO_INO,
            Self::Fs => FS_INO,
            Self::FsCgroup => FS_CGROUP_INO,
            Self::Dev => DEV_INO,
            Self::DevChar => DEV_CHAR_INO,
            Self::DevBlock => DEV_BLOCK_INO,
            Self::DevLink { class, slot, .. } => dev_link_ino(*class, *slot),
            Self::ClassLink { class, slot, .. } => class_link_ino(*class, *slot),
            Self::Device { class, slot, .. } => device_ino(*class, *slot),
            Self::Attr {
                class, slot, attr, ..
            } => device_ino(*class, *slot) + 1 + attr.index(),
            Self::Subdir { slot, subdir, .. } => input_subdir_ino(*slot, *subdir),
            Self::SubAttr {
                slot, subdir, attr, ..
            } => input_subdir_ino(*slot, *subdir) + 1 + attr.index(),
            Self::ParentDevice { slot } => drm_parent_ino(*slot),
            Self::ParentAttr { slot, attr } => drm_parent_ino(*slot) + 1 + attr.index(),
            Self::ParentDrm { slot } => drm_parent_ino(*slot) + 8,
            Self::InputParentSubsystem => INPUT_PARENT_SUBSYSTEM_INO,
            Self::InputParentUevent => INPUT_PARENT_UEVENT_INO,
        }
    }

    fn mode(&self) -> Mode {
        match self {
            Self::DevLink { .. } | Self::ClassLink { .. } => Mode::new(LINK_MODE),
            Self::Attr { attr, .. } => attr.mode(),
            Self::SubAttr { attr, .. } => attr.mode(),
            Self::ParentAttr { attr, .. } => attr.mode(),
            Self::InputParentSubsystem => Mode::new(LINK_MODE),
            Self::InputParentUevent => Mode::new(ATTR_MODE),
            _ => Mode::new(DIR_MODE),
        }
    }

    fn file_type(&self) -> FileType {
        match self {
            Self::DevLink { .. } | Self::ClassLink { .. } => FileType::Symlink,
            Self::Attr { attr, .. } => attr.file_type(),
            Self::SubAttr { attr, .. } => attr.file_type(),
            Self::ParentAttr { attr, .. } => attr.file_type(),
            Self::InputParentSubsystem => FileType::Symlink,
            Self::InputParentUevent => FileType::File,
            _ => FileType::Dir,
        }
    }

    fn size(&self) -> u64 {
        match self {
            Self::DevLink { class, device, .. } | Self::ClassLink { class, device, .. } => {
                link_target(*class, device).len() as u64
            }
            Self::Attr {
                class,
                device,
                attr,
                ..
            } => attr
                .content(*class, device)
                .map_or(0, |content| content.len() as u64),
            Self::SubAttr { device, attr, .. } => attr
                .content(device)
                .map_or(0, |content| content.len() as u64),
            Self::ParentAttr { attr, .. } => attr.content().len() as u64,
            Self::InputParentSubsystem => INPUT_PARENT_SUBSYSTEM.len() as u64,
            Self::InputParentUevent => INPUT_PARENT_UEVENT.len() as u64,
            _ => 0,
        }
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        if name.is_empty() {
            return Err(KernelError::InvalidArgument);
        }
        let node = match self {
            Self::Root => match name {
                "bus" => Self::Bus,
                "class" => Self::Class,
                "dev" => Self::Dev,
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
            Self::ClassDir(class) => Self::lookup_class_link(*class, name)?,
            Self::DevicesVirtualClass(class) => {
                if *class == Class::Input && name == "subsystem" {
                    Self::InputParentSubsystem
                } else if *class == Class::Input && name == "uevent" {
                    Self::InputParentUevent
                } else {
                    Self::lookup_device(*class, name)?
                }
            }
            Self::Bus => match name {
                "virtio" => Self::BusVirtio,
                _ => return Err(KernelError::NotFound),
            },
            Self::BusVirtio => return Err(KernelError::NotFound),
            Self::Device {
                class,
                slot,
                device,
            } => {
                if *class == Class::Drm && name == "device" {
                    Self::ParentDevice { slot: *slot }
                } else if *class == Class::Input
                    && let Some(subdir) = Subdir::from_name(name)
                {
                    Self::Subdir {
                        class: *class,
                        slot: *slot,
                        device: device.clone(),
                        subdir,
                    }
                } else {
                    let attr = Attribute::from_name(name)
                        .filter(|attr| {
                            Attribute::list(*class).contains(attr) && attr.applies(*class, device)
                        })
                        .ok_or(KernelError::NotFound)?;
                    Self::Attr {
                        class: *class,
                        slot: *slot,
                        device: device.clone(),
                        attr,
                    }
                }
            }
            Self::Subdir {
                class,
                slot,
                device,
                subdir,
            } => {
                let attr = SubAttr::from_name(*subdir, name).ok_or(KernelError::NotFound)?;
                Self::SubAttr {
                    class: *class,
                    slot: *slot,
                    device: device.clone(),
                    subdir: *subdir,
                    attr,
                }
            }
            Self::ParentDevice { slot } => {
                if name == "drm" {
                    Self::ParentDrm { slot: *slot }
                } else {
                    let attr = ParentAttr::from_name(name).ok_or(KernelError::NotFound)?;
                    Self::ParentAttr { slot: *slot, attr }
                }
            }
            Self::ParentDrm { .. } => return Err(KernelError::NotFound),
            Self::InputParentSubsystem | Self::InputParentUevent => {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
            Self::Attr { .. }
            | Self::SubAttr { .. }
            | Self::ParentAttr { .. }
            | Self::ClassLink { .. } => {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
            Self::Fs => match name {
                "cgroup" => Self::FsCgroup,
                _ => return Err(KernelError::NotFound),
            },
            Self::FsCgroup => return Err(KernelError::NotFound),
            Self::Dev => match name {
                "char" => Self::DevChar,
                "block" => Self::DevBlock,
                _ => return Err(KernelError::NotFound),
            },
            Self::DevChar => Self::lookup_dev_link(Class::CHAR.as_slice(), name)?,
            Self::DevBlock => Self::lookup_dev_link(&[Class::Block], name)?,
            Self::DevLink { .. } => return Err(KernelError::Abi(Errno::ENOTDIR)),
        };
        Ok(Arc::new(SysNode::new(node)))
    }

    fn lookup_class_link(class: Class, name: &str) -> KernelResult<Self> {
        let devices = class.devices();
        let Some((slot, device)) = devices
            .iter()
            .enumerate()
            .find(|(_, device)| device.name == name)
        else {
            return Err(KernelError::NotFound);
        };
        Ok(Self::ClassLink {
            class,
            slot,
            device: device.clone(),
        })
    }

    fn lookup_device(class: Class, name: &str) -> KernelResult<Self> {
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
        })
    }

    /// Resolve `MAJOR:MINOR` against the first class that publishes it.
    fn lookup_dev_link(classes: &[Class], name: &str) -> KernelResult<Self> {
        let Some((major, minor)) = parse_dev_number(name) else {
            return Err(KernelError::NotFound);
        };
        for class in classes {
            let devices = class.devices();
            if let Some((slot, device)) = devices
                .iter()
                .enumerate()
                .find(|(_, device)| device.kind.numbers() == Some((major, minor)))
            {
                return Ok(Self::DevLink {
                    class: *class,
                    slot,
                    device: device.clone(),
                });
            }
        }
        Err(KernelError::NotFound)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        let mut entries = Vec::new();
        match self {
            Self::Root => {
                push_dots(&mut entries, self.ino(), self.ino());
                entries.push(entry("bus", BUS_INO, FileType::Dir));
                entries.push(entry("class", CLASS_INO, FileType::Dir));
                entries.push(entry("dev", DEV_INO, FileType::Dir));
                entries.push(entry("devices", DEVICES_INO, FileType::Dir));
                entries.push(entry("fs", FS_INO, FileType::Dir));
            }
            Self::Class => {
                push_dots(&mut entries, self.ino(), ROOT_INO);
                push_classes(&mut entries, true);
            }
            Self::ClassDir(class) => {
                push_dots(&mut entries, self.ino(), CLASS_INO);
                push_class_links(&mut entries, *class);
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
                if *class == Class::Input {
                    entries.push(entry(
                        "subsystem",
                        INPUT_PARENT_SUBSYSTEM_INO,
                        FileType::Symlink,
                    ));
                    entries.push(entry("uevent", INPUT_PARENT_UEVENT_INO, FileType::File));
                }
            }
            Self::Bus => {
                push_dots(&mut entries, self.ino(), ROOT_INO);
                entries.push(entry("virtio", BUS_VIRTIO_INO, FileType::Dir));
            }
            Self::BusVirtio => push_dots(&mut entries, self.ino(), BUS_INO),
            Self::Fs => {
                push_dots(&mut entries, self.ino(), ROOT_INO);
                entries.push(entry("cgroup", FS_CGROUP_INO, FileType::Dir));
            }
            Self::FsCgroup => push_dots(&mut entries, self.ino(), FS_INO),
            Self::Dev => {
                push_dots(&mut entries, self.ino(), ROOT_INO);
                entries.push(entry("char", DEV_CHAR_INO, FileType::Dir));
                entries.push(entry("block", DEV_BLOCK_INO, FileType::Dir));
            }
            Self::DevChar => {
                push_dots(&mut entries, self.ino(), DEV_INO);
                push_dev_links(&mut entries, &Class::CHAR);
            }
            Self::DevBlock => {
                push_dots(&mut entries, self.ino(), DEV_INO);
                push_dev_links(&mut entries, &[Class::Block]);
            }
            Self::DevLink { .. } | Self::ClassLink { .. } => {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
            Self::Device {
                class,
                slot,
                device,
            } => {
                push_dots(&mut entries, self.ino(), class.devices_ino());
                let base = device_ino(*class, *slot) + 1;
                for attr in Attribute::list(*class) {
                    if attr.applies(*class, device) {
                        entries.push(entry(attr.name(), base + attr.index(), attr.file_type()));
                    }
                }
                if *class == Class::Input {
                    for subdir in Subdir::ALL {
                        entries.push(entry(
                            subdir.name(),
                            input_subdir_ino(*slot, *subdir),
                            FileType::Dir,
                        ));
                    }
                }
                if *class == Class::Drm {
                    entries.push(entry("device", drm_parent_ino(*slot), FileType::Dir));
                }
            }
            Self::Subdir {
                class,
                slot,
                subdir,
                ..
            } => {
                push_dots(&mut entries, self.ino(), device_ino(*class, *slot));
                let base = input_subdir_ino(*slot, *subdir) + 1;
                for attr in SubAttr::list(*subdir) {
                    entries.push(entry(attr.name(), base + attr.index(), attr.file_type()));
                }
            }
            Self::ParentDevice { slot } => {
                push_dots(&mut entries, self.ino(), device_ino(Class::Drm, *slot));
                let base = drm_parent_ino(*slot) + 1;
                for attr in ParentAttr::ALL {
                    entries.push(entry(attr.name(), base + attr.index(), attr.file_type()));
                }
                entries.push(entry("drm", drm_parent_ino(*slot) + 8, FileType::Dir));
            }
            Self::ParentDrm { slot } => {
                push_dots(&mut entries, self.ino(), drm_parent_ino(*slot));
            }
            Self::InputParentSubsystem | Self::InputParentUevent => {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
            Self::Attr { .. } | Self::SubAttr { .. } | Self::ParentAttr { .. } => {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
        }
        Ok(entries)
    }

    fn read(&self, offset: u64, buffer: &mut [u8]) -> KernelResult<usize> {
        match self {
            Self::DevLink { class, device, .. } | Self::ClassLink { class, device, .. } => Ok(
                copy_out(link_target(*class, device).as_bytes(), offset, buffer),
            ),
            Self::Attr {
                class,
                device,
                attr,
                ..
            } => {
                let content = attr.content(*class, device).ok_or(KernelError::NotFound)?;
                Ok(copy_out(&content, offset, buffer))
            }
            Self::SubAttr { device, attr, .. } => {
                let content = attr.content(device).ok_or(KernelError::NotFound)?;
                Ok(copy_out(&content, offset, buffer))
            }
            Self::ParentAttr { attr, .. } => Ok(copy_out(attr.content(), offset, buffer)),
            Self::InputParentSubsystem => {
                Ok(copy_out(INPUT_PARENT_SUBSYSTEM.as_bytes(), offset, buffer))
            }
            Self::InputParentUevent => Ok(copy_out(INPUT_PARENT_UEVENT.as_bytes(), offset, buffer)),
            _ => Err(KernelError::Abi(Errno::EISDIR)),
        }
    }
}

/// Synthetic parent input device shared by the evdev nodes.
///
/// libseat/systemd-logind resolve the evdev parent through
/// `/sys/devices/virtual/input/device`; exposing `subsystem` and `uevent`
/// makes the directory a valid input device with a udev `seat` tag.
const INPUT_PARENT_SUBSYSTEM: &str = "/sys/class/input";
const INPUT_PARENT_UEVENT: &str = "NAME=\"input\"\n";

/// Parse a canonical `MAJOR:MINOR` sysfs link name.
///
/// Leading zeros and signs are rejected so `lookup` accepts exactly the names
/// that `readdir` publishes.
fn parse_dev_number(name: &str) -> Option<(u32, u32)> {
    let (major, minor) = name.split_once(':')?;
    if major.is_empty() || minor.is_empty() {
        return None;
    }
    let major = major.parse().ok()?;
    let minor = minor.parse().ok()?;
    if name != format!("{major}:{minor}") {
        return None;
    }
    Some((major, minor))
}

/// Device directory behind one `/sys/dev` link.
///
/// The target is relative to `/sys/dev/<type>`, matching Linux and keeping the
/// link valid inside a mount snapshot or a chroot whose logical root is not
/// the global `/`.
fn link_target(class: Class, device: &Device) -> String {
    format!(
        "../../devices/virtual/{}/{}",
        class.name(),
        device.name.as_str()
    )
}

/// Inode of one `/sys/dev/{char,block}/MAJOR:MINOR` link.
fn dev_link_ino(class: Class, slot: usize) -> u64 {
    DEV_LINK_INO_BASE + class.index() * DEV_LINK_CLASS_STRIDE + slot as u64
}

/// Inode of one `/sys/class/<class>/<device>` link.
fn class_link_ino(class: Class, slot: usize) -> u64 {
    CLASS_LINK_INO_BASE + class.index() * CLASS_LINK_CLASS_STRIDE + slot as u64
}

/// List the `MAJOR:MINOR` links of `classes`, sorted and deduplicated.
///
/// Numbers are unique per class in the lab model, but a live block registry can
/// theoretically collide with a fallback entry; the first device in class
/// order wins so the directory never repeats a name.
fn push_dev_links(entries: &mut Vec<DirEntry>, classes: &[Class]) {
    let mut links = Vec::new();
    for class in classes {
        for (slot, device) in class.devices().iter().enumerate() {
            if let Some((major, minor)) = device.kind.numbers() {
                links.push((major, minor, *class, slot));
            }
        }
    }
    links.sort_by_key(|(major, minor, _, _)| (*major, *minor));
    links.dedup_by_key(|(major, minor, _, _)| (*major, *minor));
    for (major, minor, class, slot) in links {
        entries.push(entry(
            &format!("{major}:{minor}"),
            dev_link_ino(class, slot),
            FileType::Symlink,
        ));
    }
}

fn device_ino(class: Class, slot: usize) -> u64 {
    class.device_ino_base() + slot as u64 * class.device_ino_stride()
}

fn input_subdir_ino(slot: usize, subdir: Subdir) -> u64 {
    INPUT_SUB_INO_BASE
        + slot as u64 * INPUT_SUB_INO_STRIDE
        + subdir.index() * INPUT_SUBDIR_INO_STRIDE
}

fn drm_parent_ino(slot: usize) -> u64 {
    DRM_PARENT_INO_BASE + slot as u64 * DRM_PARENT_INO_STRIDE
}

fn entry(name: &str, ino: u64, file_type: FileType) -> DirEntry {
    DirEntry::new(String::from(name), Ino::new(ino), file_type)
}

fn push_devices(entries: &mut Vec<DirEntry>, class: Class) {
    for (slot, device) in class.devices().iter().enumerate() {
        entries.push(entry(&device.name, device_ino(class, slot), FileType::Dir));
    }
}

fn push_class_links(entries: &mut Vec<DirEntry>, class: Class) {
    for (slot, device) in class.devices().iter().enumerate() {
        entries.push(entry(
            &device.name,
            class_link_ino(class, slot),
            FileType::Symlink,
        ));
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

    fn write(&self, _offset: u64, data: &[u8]) -> KernelResult<usize> {
        let Node::Attr {
            class,
            device,
            attr: Attribute::Uevent,
            ..
        } = &self.node
        else {
            return Err(KernelError::Abi(Errno::EROFS));
        };
        let parsed = uevent::parse(data)?;
        let devpath = format!("/devices/virtual/{}/{}", class.name(), device.name.as_str());
        let numbers = device.kind.numbers();
        let ifindex = match &device.kind {
            super::catalog::DeviceKind::Net { info } => Some(info.ifindex),
            _ => None,
        };
        let event = Uevent {
            action: parsed.action,
            devpath: &devpath,
            subsystem: class.name(),
            devname: device.devname(),
            major: numbers.map(|(major, _)| major),
            minor: numbers.map(|(_, minor)| minor),
            ifindex,
            uuid: parsed.uuid,
        };
        uevent::emit(&event);
        Ok(data.len())
    }

    fn truncate(&self, _size: u64) -> KernelResult<()> {
        match &self.node {
            Node::Attr {
                attr: Attribute::Uevent,
                ..
            } => Ok(()),
            _ => Err(KernelError::Abi(Errno::EROFS)),
        }
    }
}
