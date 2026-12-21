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
use super::catalog::{BlockType, Class, Device, DeviceKind};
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
/// Inode of `/sys/firmware`.
pub(super) const FIRMWARE_INO: u64 = 24;
/// Inode of `/sys/firmware/efi`.
pub(super) const FIRMWARE_EFI_INO: u64 = 25;
/// Inode of `/sys/module`.
pub(super) const MODULE_INO: u64 = 26;
/// Inode of `/sys/bus/pci`.
pub(super) const BUS_PCI_INO: u64 = 27;
/// Inode of `/sys/bus/pci/devices`.
pub(super) const BUS_PCI_DEVICES_INO: u64 = 28;
/// Inode of `/sys/bus/pci/drivers`.
pub(super) const BUS_PCI_DRIVERS_INO: u64 = 29;
/// Inode of `/sys/bus/usb`.
pub(super) const BUS_USB_INO: u64 = 30;
/// Inode of `/sys/bus/usb/devices`.
pub(super) const BUS_USB_DEVICES_INO: u64 = 31;
/// Inode of `/sys/bus/usb/drivers`.
pub(super) const BUS_USB_DRIVERS_INO: u64 = 32;
/// Inode of `/sys/devices/system`.
pub(super) const DEVICES_SYSTEM_INO: u64 = 33;
/// Inode of `/sys/devices/system/cpu`.
pub(super) const SYSTEM_CPU_INO: u64 = 34;
/// Inode of `/sys/devices/system/cpu/cpu0`.
pub(super) const CPU0_INO: u64 = 35;
/// Base inode of the static CPU files (35 + index would collide, start at 40).
const CPU_FILE_INO_BASE: u64 = 40;
/// Inode of `/sys/block`.
const BLOCK_DIR_INO: u64 = 36;
/// First inode of the `/sys/block/<disk>` symlinks.
const BLOCK_ALIAS_INO_BASE: u64 = 50000;
/// First inode of the partition symlinks inside a block device directory.
const BLOCK_PART_LINK_INO_BASE: u64 = 52000;
/// Inode stride between block disks for their partition links.
const BLOCK_PART_LINK_DISK_STRIDE: u64 = 64;
/// Directory mode.
pub(super) const DIR_MODE: u32 = S_IFDIR | 0o555;
/// First inode of the nested input directories (`capabilities/`, `id/`).
///
/// The device ranges end below 900 and class links start at 2048; eight input
/// slots with a 64-inode stride end at 1535, so the nested range does not
/// overlap other inode families.
const INPUT_SUB_INO_BASE: u64 = 16384;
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
const DRM_PARENT_INO_BASE: u64 = 24576;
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
    BlockDir,
    BlockAlias {
        slot: usize,
        device: Device,
    },
    BlockPartLink {
        disk_slot: usize,
        part_slot: usize,
        part: Device,
    },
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
    Firmware,
    FirmwareEfi,
    Module,
    BusPci,
    BusPciDevices,
    BusPciDrivers,
    BusUsb,
    BusUsbDevices,
    BusUsbDrivers,
    DevicesSystem,
    SystemCpu,
    Cpu0,
    CpuFile(CpuFile),
}

/// Static `/sys/devices/system/cpu` attributes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CpuFile {
    Possible,
    Present,
    Online,
    KernelMax,
    Cpu0Online,
}

impl CpuFile {
    fn name(self) -> &'static str {
        match self {
            Self::Possible => "possible",
            Self::Present => "present",
            Self::Online => "online",
            Self::KernelMax => "kernel_max",
            Self::Cpu0Online => "online",
        }
    }

    fn index(self) -> u64 {
        match self {
            Self::Possible => 0,
            Self::Present => 1,
            Self::Online => 2,
            Self::KernelMax => 3,
            Self::Cpu0Online => 4,
        }
    }

    fn content(self) -> &'static [u8] {
        match self {
            Self::Possible | Self::Present | Self::Online => b"0\n",
            Self::KernelMax => b"0\n",
            Self::Cpu0Online => b"1\n",
        }
    }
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
            Self::BlockDir => BLOCK_DIR_INO,
            Self::BlockAlias { slot, .. } => BLOCK_ALIAS_INO_BASE + *slot as u64,
            Self::BlockPartLink {
                disk_slot,
                part_slot,
                ..
            } => {
                BLOCK_PART_LINK_INO_BASE
                    + *disk_slot as u64 * BLOCK_PART_LINK_DISK_STRIDE
                    + *part_slot as u64
            }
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
            Self::Firmware => FIRMWARE_INO,
            Self::FirmwareEfi => FIRMWARE_EFI_INO,
            Self::Module => MODULE_INO,
            Self::BusPci => BUS_PCI_INO,
            Self::BusPciDevices => BUS_PCI_DEVICES_INO,
            Self::BusPciDrivers => BUS_PCI_DRIVERS_INO,
            Self::BusUsb => BUS_USB_INO,
            Self::BusUsbDevices => BUS_USB_DEVICES_INO,
            Self::BusUsbDrivers => BUS_USB_DRIVERS_INO,
            Self::DevicesSystem => DEVICES_SYSTEM_INO,
            Self::SystemCpu => SYSTEM_CPU_INO,
            Self::Cpu0 => CPU0_INO,
            Self::CpuFile(file) => CPU_FILE_INO_BASE + file.index(),
        }
    }

    fn mode(&self) -> Mode {
        match self {
            Self::DevLink { .. }
            | Self::ClassLink { .. }
            | Self::BlockAlias { .. }
            | Self::BlockPartLink { .. } => Mode::new(LINK_MODE),
            Self::Attr { attr, .. } => attr.mode(),
            Self::SubAttr { attr, .. } => attr.mode(),
            Self::ParentAttr { attr, .. } => attr.mode(),
            Self::InputParentSubsystem => Mode::new(LINK_MODE),
            Self::InputParentUevent | Self::CpuFile(_) => Mode::new(ATTR_MODE),
            _ => Mode::new(DIR_MODE),
        }
    }

    fn file_type(&self) -> FileType {
        match self {
            Self::DevLink { .. }
            | Self::ClassLink { .. }
            | Self::BlockAlias { .. }
            | Self::BlockPartLink { .. } => FileType::Symlink,
            Self::Attr { attr, .. } => attr.file_type(),
            Self::SubAttr { attr, .. } => attr.file_type(),
            Self::ParentAttr { attr, .. } => attr.file_type(),
            Self::InputParentSubsystem => FileType::Symlink,
            Self::InputParentUevent | Self::CpuFile(_) => FileType::File,
            _ => FileType::Dir,
        }
    }

    fn size(&self) -> u64 {
        match self {
            Self::DevLink { class, device, .. } | Self::ClassLink { class, device, .. } => {
                link_target(*class, device).len() as u64
            }
            Self::BlockAlias { device, .. } => block_alias_target(device).len() as u64,
            Self::BlockPartLink { part, .. } => block_part_target(part).len() as u64,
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
            Self::CpuFile(file) => file.content().len() as u64,
            _ => 0,
        }
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        if name.is_empty() {
            return Err(KernelError::InvalidArgument);
        }
        let node = match self {
            Self::Root => match name {
                "block" => Self::BlockDir,
                "bus" => Self::Bus,
                "class" => Self::Class,
                "dev" => Self::Dev,
                "devices" => Self::Devices,
                "firmware" => Self::Firmware,
                "fs" => Self::Fs,
                "module" => Self::Module,
                _ => return Err(KernelError::NotFound),
            },
            Self::Class => Class::ALL
                .iter()
                .find(|class| class.name() == name)
                .map(|class| Self::ClassDir(*class))
                .ok_or(KernelError::NotFound)?,
            Self::Devices => match name {
                "virtual" => Self::DevicesVirtual,
                "system" => Self::DevicesSystem,
                _ => return Err(KernelError::NotFound),
            },
            Self::DevicesVirtual => Class::ALL
                .iter()
                .find(|class| class.name() == name)
                .map(|class| Self::DevicesVirtualClass(*class))
                .ok_or(KernelError::NotFound)?,
            Self::ClassDir(class) => Self::lookup_class_link(*class, name)?,
            Self::BlockDir => Self::lookup_block_alias(name)?,
            Self::BlockAlias { .. } | Self::BlockPartLink { .. } => {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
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
                "pci" => Self::BusPci,
                "usb" => Self::BusUsb,
                "virtio" => Self::BusVirtio,
                _ => return Err(KernelError::NotFound),
            },
            Self::BusVirtio
            | Self::BusPciDevices
            | Self::BusPciDrivers
            | Self::BusUsbDevices
            | Self::BusUsbDrivers => return Err(KernelError::NotFound),
            Self::BusPci => match name {
                "devices" => Self::BusPciDevices,
                "drivers" => Self::BusPciDrivers,
                _ => return Err(KernelError::NotFound),
            },
            Self::BusUsb => match name {
                "devices" => Self::BusUsbDevices,
                "drivers" => Self::BusUsbDrivers,
                _ => return Err(KernelError::NotFound),
            },
            Self::Firmware => match name {
                "efi" => Self::FirmwareEfi,
                _ => return Err(KernelError::NotFound),
            },
            Self::FirmwareEfi | Self::Module => return Err(KernelError::NotFound),
            Self::DevicesSystem => match name {
                "cpu" => Self::SystemCpu,
                _ => return Err(KernelError::NotFound),
            },
            Self::SystemCpu => match name {
                "possible" => Self::CpuFile(CpuFile::Possible),
                "present" => Self::CpuFile(CpuFile::Present),
                "online" => Self::CpuFile(CpuFile::Online),
                "kernel_max" => Self::CpuFile(CpuFile::KernelMax),
                "cpu0" => Self::Cpu0,
                _ => return Err(KernelError::NotFound),
            },
            Self::Cpu0 => match name {
                "online" => Self::CpuFile(CpuFile::Cpu0Online),
                _ => return Err(KernelError::NotFound),
            },
            Self::CpuFile(_) => return Err(KernelError::Abi(Errno::ENOTDIR)),
            Self::Device {
                class,
                slot,
                device,
            } => {
                if *class == Class::Block
                    && let Some((part_slot, part)) = find_partition(device, name)
                {
                    Self::BlockPartLink {
                        disk_slot: *slot,
                        part_slot,
                        part,
                    }
                } else if *class == Class::Drm
                    && matches!(&device.kind, DeviceKind::Drm { .. })
                    && name == "device"
                {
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

    fn lookup_block_alias(name: &str) -> KernelResult<Self> {
        let devices = Class::Block.devices();
        let Some((slot, device)) = devices
            .iter()
            .enumerate()
            .find(|(_, device)| is_disk(device) && device.name == name)
        else {
            return Err(KernelError::NotFound);
        };
        Ok(Self::BlockAlias {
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
                entries.push(entry("block", BLOCK_DIR_INO, FileType::Dir));
                entries.push(entry("bus", BUS_INO, FileType::Dir));
                entries.push(entry("class", CLASS_INO, FileType::Dir));
                entries.push(entry("dev", DEV_INO, FileType::Dir));
                entries.push(entry("devices", DEVICES_INO, FileType::Dir));
                entries.push(entry("firmware", FIRMWARE_INO, FileType::Dir));
                entries.push(entry("fs", FS_INO, FileType::Dir));
                entries.push(entry("module", MODULE_INO, FileType::Dir));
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
                entries.push(entry("system", DEVICES_SYSTEM_INO, FileType::Dir));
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
                entries.push(entry("pci", BUS_PCI_INO, FileType::Dir));
                entries.push(entry("usb", BUS_USB_INO, FileType::Dir));
                entries.push(entry("virtio", BUS_VIRTIO_INO, FileType::Dir));
            }
            Self::BusPci => {
                push_dots(&mut entries, self.ino(), BUS_INO);
                entries.push(entry("devices", BUS_PCI_DEVICES_INO, FileType::Dir));
                entries.push(entry("drivers", BUS_PCI_DRIVERS_INO, FileType::Dir));
            }
            Self::BusUsb => {
                push_dots(&mut entries, self.ino(), BUS_INO);
                entries.push(entry("devices", BUS_USB_DEVICES_INO, FileType::Dir));
                entries.push(entry("drivers", BUS_USB_DRIVERS_INO, FileType::Dir));
            }
            Self::BusVirtio
            | Self::BusPciDevices
            | Self::BusPciDrivers
            | Self::BusUsbDevices
            | Self::BusUsbDrivers => {
                let parent = match self {
                    Self::BusVirtio => BUS_INO,
                    Self::BusPciDevices | Self::BusPciDrivers => BUS_PCI_INO,
                    _ => BUS_USB_INO,
                };
                push_dots(&mut entries, self.ino(), parent);
            }
            Self::Firmware => {
                push_dots(&mut entries, self.ino(), ROOT_INO);
                entries.push(entry("efi", FIRMWARE_EFI_INO, FileType::Dir));
            }
            Self::FirmwareEfi | Self::Module => {
                push_dots(&mut entries, self.ino(), ROOT_INO);
            }
            Self::DevicesSystem => {
                push_dots(&mut entries, self.ino(), DEVICES_INO);
                entries.push(entry("cpu", SYSTEM_CPU_INO, FileType::Dir));
            }
            Self::SystemCpu => {
                push_dots(&mut entries, self.ino(), DEVICES_SYSTEM_INO);
                for file in [
                    CpuFile::Possible,
                    CpuFile::Present,
                    CpuFile::Online,
                    CpuFile::KernelMax,
                ] {
                    entries.push(entry(
                        file.name(),
                        CPU_FILE_INO_BASE + file.index(),
                        FileType::File,
                    ));
                }
                entries.push(entry("cpu0", CPU0_INO, FileType::Dir));
            }
            Self::Cpu0 => {
                push_dots(&mut entries, self.ino(), SYSTEM_CPU_INO);
                entries.push(entry(
                    "online",
                    CPU_FILE_INO_BASE + CpuFile::Cpu0Online.index(),
                    FileType::File,
                ));
            }
            Self::CpuFile(_) => {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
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
            Self::BlockDir => {
                push_dots(&mut entries, self.ino(), ROOT_INO);
                for (slot, device) in Class::Block.devices().iter().enumerate() {
                    if is_disk(device) {
                        entries.push(entry(
                            &device.name,
                            BLOCK_ALIAS_INO_BASE + slot as u64,
                            FileType::Symlink,
                        ));
                    }
                }
            }
            Self::DevLink { .. }
            | Self::ClassLink { .. }
            | Self::BlockAlias { .. }
            | Self::BlockPartLink { .. } => {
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
                if *class == Class::Drm && matches!(&device.kind, DeviceKind::Drm { .. }) {
                    entries.push(entry("device", drm_parent_ino(*slot), FileType::Dir));
                }
                if *class == Class::Block && is_disk(device) {
                    for (part_slot, part) in Class::Block.devices().iter().enumerate() {
                        if partition_parent(&part.name).as_deref() == Some(device.name.as_str()) {
                            entries.push(entry(
                                &part.name,
                                BLOCK_PART_LINK_INO_BASE
                                    + *slot as u64 * BLOCK_PART_LINK_DISK_STRIDE
                                    + part_slot as u64,
                                FileType::Symlink,
                            ));
                        }
                    }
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
            Self::BlockAlias { device, .. } => Ok(copy_out(
                block_alias_target(device).as_bytes(),
                offset,
                buffer,
            )),
            Self::BlockPartLink { part, .. } => {
                Ok(copy_out(block_part_target(part).as_bytes(), offset, buffer))
            }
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
            Self::CpuFile(file) => Ok(copy_out(file.content(), offset, buffer)),
            _ => Err(KernelError::Abi(Errno::EISDIR)),
        }
    }
}

fn is_disk(device: &Device) -> bool {
    matches!(
        device.kind,
        DeviceKind::Block {
            devtype: BlockType::Disk,
            ..
        }
    )
}

fn partition_parent(name: &str) -> Option<String> {
    let digits = name.trim_end_matches(|character: char| character.is_ascii_digit());
    if digits.len() == name.len() {
        return None;
    }
    if digits.is_empty() {
        return None;
    }
    let base = digits.strip_suffix('p').unwrap_or(digits);
    if base.is_empty() {
        return None;
    }
    Some(String::from(base))
}

fn find_partition(disk: &Device, name: &str) -> Option<(usize, Device)> {
    if !is_disk(disk) {
        return None;
    }
    let devices = Class::Block.devices();
    devices.iter().enumerate().find_map(|(slot, part)| {
        (partition_parent(&part.name).as_deref() == Some(disk.name.as_str()) && part.name == name)
            .then(|| (slot, part.clone()))
    })
}

fn block_alias_target(device: &Device) -> String {
    format!("../devices/virtual/block/{}", device.name)
}

fn block_part_target(part: &Device) -> String {
    format!("../{}", part.name)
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
mod inventory;
use inventory::*;

mod inode;
pub(super) use inode::SysNode;
