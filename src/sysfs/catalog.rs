//! Fixed lab inventories and the live block-device snapshot.
//!
//! The device model is intentionally small. `tty` and `tpm` publish fixed lab
//! entries; `net` and `input` query the live registration hooks with a fixed
//! lab fallback; `block` merges the fixed inventory below with the names
//! registered in [`crate::devfs`]. When a name is registered, its `major`/
//! `minor` pair and size come from the registry so `/sys` and `/dev` agree.
//! Unregistered lab names keep stable fallback values so udev can resolve the
//! common `/devices/virtual/block/...` paths in the test environment.
//!
//! Host tests see only the lab fixture: `registered_blocks` is empty under
//! `cfg(test)` because the devfs block registry is process-global and other
//! test modules mutate it concurrently. Numbers, paths and formatting are
//! exercised deterministically; the live lookup is a thin delegation.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use super::drm_connectors;
use super::input;
use super::net;

#[cfg(not(test))]
use crate::block::SECTOR_SIZE;

/// One terminal published under `class/tty` and `devices/virtual/tty`.
struct LabTty {
    name: &'static str,
    major: u32,
    minor: u32,
}

/// Terminals matched by the fixed devtmpfs nodes and the uevent replay.
///
/// Sorted by name so class listings and inode slots are deterministic.
/// `tty0` is the active virtual console (`4:0`), the node systemd-logind opens
/// as `/sys/class/tty/tty0/active` and resolves through `/sys/dev/char/4:0`.
const TTY_DEVICES: [LabTty; 6] = [
    LabTty {
        name: "console",
        major: 5,
        minor: 1,
    },
    LabTty {
        name: "ptmx",
        major: 5,
        minor: 2,
    },
    LabTty {
        name: "tty",
        major: 5,
        minor: 0,
    },
    LabTty {
        name: "tty0",
        major: 4,
        minor: 0,
    },
    LabTty {
        name: "tty1",
        major: 4,
        minor: 1,
    },
    LabTty {
        name: "ttyS0",
        major: 4,
        minor: 64,
    },
];

/// One TPM character device of the lab model.
struct LabTpm {
    name: &'static str,
    major: u32,
    minor: u32,
    version_major: u32,
}

/// Linux TPM character device `tpm0` with major 10, minor 224 and TPM 2.0.
const TPM_DEVICES: [LabTpm; 1] = [LabTpm {
    name: "tpm0",
    major: 10,
    minor: 224,
    version_major: 2,
}];

/// One DRM minor published under `class/drm` and `devices/virtual/drm`.
struct LabDrm {
    name: &'static str,
    major: u32,
    minor: u32,
    devname: &'static str,
}

/// Primary and render DRM nodes exposed by the mem/virtio-gpu backend. Each
/// node publishes a synthetic virtio-pci parent `device` directory in `attr.rs`
/// so libdrm can classify the bus and read the device identifiers.
const DRM_DEVICES: [LabDrm; 2] = [
    LabDrm {
        name: "card0",
        major: 226,
        minor: 0,
        devname: "dri/card0",
    },
    LabDrm {
        name: "renderD128",
        major: 226,
        minor: 128,
        devname: "dri/renderD128",
    },
];

/// Fallback block device of the lab inventory.
struct LabBlock {
    name: &'static str,
    devtype: BlockType,
    size_sectors: u64,
}

/// Synthetic major used by the devfs block registry.
const BLOCK_MAJOR: u32 = 253;

/// Lab inventory sorted by name. With an empty registry the fallback minors are
/// `0, 1, 2` in this order, matching the devfs positions when the three names
/// are registered; `merge_block_devices` offsets them past any live minors.
const LAB_BLOCK_DEVICES: [LabBlock; 3] = [
    LabBlock {
        name: "nvme0n1",
        devtype: BlockType::Disk,
        size_sectors: 262_144,
    },
    LabBlock {
        name: "vda",
        devtype: BlockType::Disk,
        size_sectors: 131_072,
    },
    LabBlock {
        name: "vda1",
        devtype: BlockType::Partition,
        size_sectors: 65_536,
    },
];

/// Disk or partition, reported as `DEVTYPE` in the block `uevent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BlockType {
    Disk,
    Partition,
}

impl BlockType {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Disk => "disk",
            Self::Partition => "partition",
        }
    }
}

/// Device class published under `/sys/class` and `/sys/devices/virtual`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    Tty,
    Block,
    Net,
    Input,
    Tpm,
    Drm,
    Sound,
    Backlight,
    PowerSupply,
    Thermal,
    Hwmon,
    Leds,
    Rfkill,
}

impl Class {
    pub(super) const ALL: [Self; 13] = [
        Self::Tty,
        Self::Block,
        Self::Net,
        Self::Input,
        Self::Tpm,
        Self::Drm,
        Self::Sound,
        Self::Backlight,
        Self::PowerSupply,
        Self::Thermal,
        Self::Hwmon,
        Self::Leds,
        Self::Rfkill,
    ];
    /// Classes that publish a `major:minor` pair and therefore appear under
    /// `/sys/dev/char`.
    pub(super) const CHAR: [Self; 4] = [Self::Tty, Self::Input, Self::Tpm, Self::Drm];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Tty => "tty",
            Self::Block => "block",
            Self::Net => "net",
            Self::Input => "input",
            Self::Tpm => "tpm",
            Self::Drm => "drm",
            Self::Sound => "sound",
            Self::Backlight => "backlight",
            Self::PowerSupply => "power_supply",
            Self::Thermal => "thermal",
            Self::Hwmon => "hwmon",
            Self::Leds => "leds",
            Self::Rfkill => "rfkill",
        }
    }

    /// Stable position of the class inside [`Self::ALL`].
    ///
    /// Used to reserve non-overlapping inode ranges for the `/sys/dev` links.
    pub(super) fn index(self) -> u64 {
        match self {
            Self::Tty => 0,
            Self::Block => 1,
            Self::Net => 2,
            Self::Input => 3,
            Self::Tpm => 4,
            Self::Drm => 5,
            Self::Sound => 6,
            Self::Backlight => 7,
            Self::PowerSupply => 8,
            Self::Thermal => 9,
            Self::Hwmon => 10,
            Self::Leds => 11,
            Self::Rfkill => 12,
        }
    }

    /// Inode of `/sys/class/<name>`.
    pub(super) fn class_ino(self) -> u64 {
        match self {
            Self::Tty => 3,
            Self::Block => 9,
            Self::Net => 10,
            Self::Input => 11,
            Self::Tpm => 18,
            Self::Drm => 20,
            Self::Sound => 48,
            Self::Backlight => 50,
            Self::PowerSupply => 52,
            Self::Thermal => 54,
            Self::Hwmon => 56,
            Self::Leds => 58,
            Self::Rfkill => 60,
        }
    }

    /// Inode of `/sys/devices/virtual/<name>`.
    pub(super) fn devices_ino(self) -> u64 {
        match self {
            Self::Tty => 6,
            Self::Block => 12,
            Self::Net => 13,
            Self::Input => 14,
            Self::Tpm => 19,
            Self::Drm => 21,
            Self::Sound => 49,
            Self::Backlight => 51,
            Self::PowerSupply => 53,
            Self::Thermal => 55,
            Self::Hwmon => 57,
            Self::Leds => 59,
            Self::Rfkill => 61,
        }
    }

    /// First inode of the per-device range; eight values are reserved per
    /// device (one directory plus at most seven attributes).
    pub(super) fn device_ino_base(self) -> u64 {
        match self {
            Self::Tty => 64,
            Self::Block => 128,
            Self::Net => 640,
            Self::Input => 768,
            Self::Tpm => 832,
            Self::Drm => 848,
            Self::Sound => 896,
            Self::Backlight => 928,
            Self::PowerSupply => 960,
            Self::Thermal => 992,
            Self::Hwmon => 1056,
            Self::Leds => 1088,
            Self::Rfkill => 1120,
        }
    }

    /// Inode stride between consecutive devices of the class. Network
    /// interfaces publish more than seven attributes, so their slots reserve
    /// sixteen inodes while the other classes keep eight.
    pub(super) fn device_ino_stride(self) -> u64 {
        match self {
            Self::Net => 16,
            Self::Drm => 16,
            _ => 8,
        }
    }

    /// Maximum devices published for the class.
    pub(super) fn capacity(self) -> usize {
        match self {
            Self::Tty => 6,
            Self::Block => 64,
            Self::Net => 8,
            Self::Input => 32,
            Self::Tpm => 1,
            Self::Drm => 8,
            Self::Sound
            | Self::Backlight
            | Self::PowerSupply
            | Self::Thermal
            | Self::Hwmon
            | Self::Leds
            | Self::Rfkill => 4,
        }
    }

    /// Devices of the class, sorted by name.
    pub(super) fn devices(self) -> Vec<Device> {
        match self {
            Self::Tty => TTY_DEVICES
                .iter()
                .map(|tty| Device {
                    name: String::from(tty.name),
                    kind: DeviceKind::Tty {
                        major: tty.major,
                        minor: tty.minor,
                    },
                })
                .collect(),
            Self::Block => block_devices(),
            Self::Net => net::devices(),
            Self::Input => input::devices(),
            Self::Tpm => TPM_DEVICES
                .iter()
                .map(|tpm| Device {
                    name: String::from(tpm.name),
                    kind: DeviceKind::Tpm {
                        major: tpm.major,
                        minor: tpm.minor,
                        version_major: tpm.version_major,
                    },
                })
                .collect(),
            Self::Drm => {
                let mut devices: Vec<Device> = DRM_DEVICES
                    .iter()
                    .map(|drm| Device {
                        name: String::from(drm.name),
                        kind: DeviceKind::Drm {
                            major: drm.major,
                            minor: drm.minor,
                            devname: drm.devname,
                        },
                    })
                    .collect();
                devices.extend(drm_connectors::devices());
                devices.truncate(Self::Drm.capacity());
                devices
            }
            Self::Sound
            | Self::Backlight
            | Self::PowerSupply
            | Self::Thermal
            | Self::Hwmon
            | Self::Leds
            | Self::Rfkill => Vec::new(),
        }
    }
}

/// One device directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Device {
    pub(super) name: String,
    pub(super) kind: DeviceKind,
}

/// Class-specific attributes of one device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DeviceKind {
    Tty {
        major: u32,
        minor: u32,
    },
    Block {
        major: u32,
        minor: u32,
        devtype: BlockType,
        size_sectors: u64,
    },
    Net {
        info: Arc<net::NetDeviceInfo>,
    },
    Input {
        major: u32,
        minor: u32,
        devname: String,
        info: Arc<input::InputDeviceInfo>,
    },
    Tpm {
        major: u32,
        minor: u32,
        version_major: u32,
    },
    Drm {
        major: u32,
        minor: u32,
        devname: &'static str,
    },
    DrmConnector {
        info: Arc<drm_connectors::DrmConnectorInfo>,
    },
}

impl Device {
    /// Value published as `DEVNAME` in the uevent payload and hook event.
    pub(super) fn devname(&self) -> &str {
        match &self.kind {
            DeviceKind::Input { devname, .. } => devname.as_str(),
            DeviceKind::Drm { devname, .. } => devname,
            _ => self.name.as_str(),
        }
    }
}

impl DeviceKind {
    /// Linux `major:minor`, absent for network interfaces.
    pub(super) fn numbers(&self) -> Option<(u32, u32)> {
        match self {
            Self::Tty { major, minor }
            | Self::Block { major, minor, .. }
            | Self::Input { major, minor, .. }
            | Self::Tpm { major, minor, .. }
            | Self::Drm { major, minor, .. } => Some((*major, *minor)),
            Self::Net { .. } | Self::DrmConnector { .. } => None,
        }
    }

    /// Declared size in 512-byte sectors, only for block devices.
    pub(super) fn size_sectors(&self) -> Option<u64> {
        match self {
            Self::Block { size_sectors, .. } => Some(*size_sectors),
            _ => None,
        }
    }
}

/// A block device read from the devfs registry.
pub(super) struct RegisteredBlock {
    pub(super) name: String,
    pub(super) major: u32,
    pub(super) minor: u32,
    pub(super) size_sectors: u64,
    pub(super) devtype: BlockType,
}

#[cfg(not(test))]
fn registered_blocks() -> Vec<RegisteredBlock> {
    let names = crate::devfs::block_device_names();
    let mut blocks = Vec::new();
    for name in &names {
        let Some((major, minor)) = crate::devfs::block_device_numbers(name) else {
            continue;
        };
        let Some(size_bytes) = crate::devfs::block_device_size(name) else {
            continue;
        };
        blocks.push(RegisteredBlock {
            name: String::from(name.as_str()),
            major,
            minor,
            size_sectors: size_bytes / SECTOR_SIZE,
            devtype: block_type(name, &names),
        });
    }
    blocks
}

#[cfg(test)]
fn registered_blocks() -> Vec<RegisteredBlock> {
    Vec::new()
}

/// Classify a registered name as a whole disk or a partition.
///
/// `vdaN` and `nvme0n1pN` are partitions when their parent disk is present;
/// `nvme0n1` stays a disk because `nvme` is not a registry name.
pub(super) fn block_type(name: &str, names: &[String]) -> BlockType {
    let prefix = name.trim_end_matches(|character: char| character.is_ascii_digit());
    if prefix.len() == name.len() {
        return BlockType::Disk;
    }
    if !prefix.is_empty() && names.iter().any(|candidate| candidate.as_str() == prefix) {
        return BlockType::Partition;
    }
    if let Some(base) = prefix.strip_suffix('p')
        && !base.is_empty()
        && names.iter().any(|candidate| candidate.as_str() == base)
    {
        return BlockType::Partition;
    }
    BlockType::Disk
}

/// Return the live registry snapshot when devices exist, or the lab fixture
/// when the registry is empty (host tests and very early boot).
fn block_devices() -> Vec<Device> {
    let live = registered_blocks();
    if live.is_empty() {
        return merge_block_devices(live);
    }
    live.into_iter()
        .map(|block| Device {
            name: block.name,
            kind: DeviceKind::Block {
                major: block.major,
                minor: block.minor,
                devtype: block.devtype,
                size_sectors: block.size_sectors,
            },
        })
        .collect()
}

/// Merge pure function behind [`block_devices`], testable without the global
/// devfs registry.
pub(super) fn merge_block_devices(live: Vec<RegisteredBlock>) -> Vec<Device> {
    let mut fallback_minor = u32::try_from(live.len()).unwrap_or(u32::MAX);
    let mut devices = Vec::with_capacity(live.len() + LAB_BLOCK_DEVICES.len());
    for lab in &LAB_BLOCK_DEVICES {
        let registered = live.iter().find(|block| block.name.as_str() == lab.name);
        let (major, minor, size_sectors, devtype) = match registered {
            Some(block) => (block.major, block.minor, block.size_sectors, block.devtype),
            None => {
                let minor = fallback_minor;
                fallback_minor = fallback_minor.saturating_add(1);
                (BLOCK_MAJOR, minor, lab.size_sectors, lab.devtype)
            }
        };
        devices.push(Device {
            name: String::from(lab.name),
            kind: DeviceKind::Block {
                major,
                minor,
                devtype,
                size_sectors,
            },
        });
    }
    // The lab names are always kept; live extras fill the remaining inode
    // slots so a busy registry can never push `vda`/`nvme0n1` out of the range.
    let max_extras = Class::Block
        .capacity()
        .saturating_sub(LAB_BLOCK_DEVICES.len());
    for block in live
        .iter()
        .filter(|block| {
            !LAB_BLOCK_DEVICES
                .iter()
                .any(|lab| lab.name == block.name.as_str())
        })
        .take(max_extras)
    {
        devices.push(Device {
            name: block.name.clone(),
            kind: DeviceKind::Block {
                major: block.major,
                minor: block.minor,
                devtype: block.devtype,
                size_sectors: block.size_sectors,
            },
        });
    }
    devices.sort_by(|left, right| left.name.cmp(&right.name));
    devices
}
