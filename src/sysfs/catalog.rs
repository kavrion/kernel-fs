//! Fixed lab inventories and the live block-device snapshot.
//!
//! The device model is intentionally small. `tty`, `net`, `input` and `tpm`
//! publish fixed lab entries; `block` merges the fixed inventory below with the names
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
use alloc::vec::Vec;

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

/// One network interface of the lab model.
struct LabNet {
    name: &'static str,
    ifindex: u32,
    arp_type: u32,
    address: &'static str,
}

/// Loopback and Ethernet interfaces without a `major:minor` pair.
const NET_DEVICES: [LabNet; 2] = [
    LabNet {
        name: "eth0",
        ifindex: 2,
        arp_type: 1,
        address: "00:00:00:00:00:00",
    },
    LabNet {
        name: "lo",
        ifindex: 1,
        arp_type: 772,
        address: "00:00:00:00:00:00",
    },
];

/// Number of 64-bit words in the key-capability bitmap (`KEY_CNT = 0x300`).
pub(super) const INPUT_KEY_WORDS: usize = 12;

/// Sysfs capability and identity metadata for one input device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct InputMeta {
    pub(super) ev_bits: u64,
    pub(super) key_bits: [u64; INPUT_KEY_WORDS],
    pub(super) rel_bits: u64,
    pub(super) abs_bits: u64,
    pub(super) prop_bits: u64,
    pub(super) bustype: u16,
    pub(super) vendor: u16,
    pub(super) product: u16,
    pub(super) version: u16,
    pub(super) phys: &'static str,
    pub(super) uniq: &'static str,
}

/// One evdev node of the lab model.
struct LabInput {
    name: &'static str,
    major: u32,
    minor: u32,
    devname: &'static str,
    label: &'static str,
    meta: InputMeta,
}

/// Keyboard keys: every classic PC key code in `1..=0x7f`.
const KEYBOARD_KEY_BITS: [u64; INPUT_KEY_WORDS] = [
    0xffff_ffff_ffff_fffe,
    0xffff_ffff_ffff_ffff,
    0,
    0,
    0,
    0,
    0,
    0,
    0,
    0,
    0,
    0,
];

/// Pointer buttons: `BTN_LEFT`..`BTN_EXTRA` (`0x110..=0x114`, word 4 bits 16..20).
const POINTER_KEY_BITS: [u64; INPUT_KEY_WORDS] = [0, 0, 0, 0, 0x001f_0000, 0, 0, 0, 0, 0, 0, 0];

/// Evdev nodes published by the kernel input driver: `event0` (keyboard) and
/// `event1` (pointer). The kernel selects the first keyboard and first pointer
/// from the probed virtio-input functions; the lab sysfs catalog mirrors that
/// layout so udev's `input_id` builtin classifies both nodes.
const INPUT_DEVICES: [LabInput; 2] = [
    LabInput {
        name: "event0",
        major: 13,
        minor: 64,
        devname: "input/event0",
        label: "Kavrion input",
        meta: InputMeta {
            ev_bits: 0x0002_0013, // EV_SYN | EV_KEY | EV_MSC | EV_LED
            key_bits: KEYBOARD_KEY_BITS,
            rel_bits: 0,
            abs_bits: 0,
            prop_bits: 0,
            bustype: 0x0006,
            vendor: 0x0627,
            product: 0x0001,
            version: 0x0001,
            phys: "virtio-input/0",
            uniq: "",
        },
    },
    LabInput {
        name: "event1",
        major: 13,
        minor: 65,
        devname: "input/event1",
        label: "Kavrion pointer",
        meta: InputMeta {
            ev_bits: 0x0000_0007, // EV_SYN | EV_KEY | EV_REL
            key_bits: POINTER_KEY_BITS,
            rel_bits: 0x0000_0103, // REL_X | REL_Y | REL_WHEEL
            abs_bits: 0,
            prop_bits: 0x0000_0001, // INPUT_PROP_POINTER
            bustype: 0x0006,
            vendor: 0x0627,
            product: 0x0002,
            version: 0x0001,
            phys: "virtio-input/1",
            uniq: "",
        },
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
}

impl Class {
    pub(super) const ALL: [Self; 6] = [
        Self::Tty,
        Self::Block,
        Self::Net,
        Self::Input,
        Self::Tpm,
        Self::Drm,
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
        }
    }

    /// First inode of the per-device range; eight values are reserved per
    /// device (one directory plus at most seven attributes).
    pub(super) fn device_ino_base(self) -> u64 {
        match self {
            Self::Tty => 64,
            Self::Block => 128,
            Self::Net => 640,
            Self::Input => 704,
            Self::Tpm => 768,
            Self::Drm => 832,
        }
    }

    /// Maximum devices published for the class.
    pub(super) fn capacity(self) -> usize {
        match self {
            Self::Tty => 6,
            Self::Block => 64,
            Self::Net => 8,
            Self::Input => 8,
            Self::Tpm => 1,
            Self::Drm => 2,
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
            Self::Net => NET_DEVICES
                .iter()
                .map(|net| Device {
                    name: String::from(net.name),
                    kind: DeviceKind::Net {
                        ifindex: net.ifindex,
                        arp_type: net.arp_type,
                        address: net.address,
                    },
                })
                .collect(),
            Self::Input => INPUT_DEVICES
                .iter()
                .map(|input| Device {
                    name: String::from(input.name),
                    kind: DeviceKind::Input {
                        major: input.major,
                        minor: input.minor,
                        devname: input.devname,
                        label: input.label,
                        meta: input.meta,
                    },
                })
                .collect(),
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
            Self::Drm => DRM_DEVICES
                .iter()
                .map(|drm| Device {
                    name: String::from(drm.name),
                    kind: DeviceKind::Drm {
                        major: drm.major,
                        minor: drm.minor,
                        devname: drm.devname,
                    },
                })
                .collect(),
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
        ifindex: u32,
        arp_type: u32,
        address: &'static str,
    },
    Input {
        major: u32,
        minor: u32,
        devname: &'static str,
        label: &'static str,
        meta: InputMeta,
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
}

impl Device {
    /// Value published as `DEVNAME` in the uevent payload and hook event.
    pub(super) fn devname(&self) -> &str {
        match &self.kind {
            DeviceKind::Input { devname, .. } | DeviceKind::Drm { devname, .. } => devname,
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
            Self::Net { .. } => None,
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

/// Merge the lab inventory with the live registry snapshot.
fn block_devices() -> Vec<Device> {
    merge_block_devices(registered_blocks())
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
