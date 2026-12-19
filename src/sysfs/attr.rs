//! Attributes published inside each device directory.
//!
//! Attribute bytes are generated on every request; nothing is cached. `dev`
//! reports `MAJOR:MINOR`, `uevent` the newline-terminated `KEY=VALUE` lines and
//! `subsystem` is a symlink to `/sys/class/<class>`. `uevent` is writable
//! (`0644`) to accept `udevadm trigger`; every other attribute stays `0444`.
//! TPM devices also expose read-only `tpm_version_major`. Input devices also
//! publish `name`, `phys`, `uniq`, `properties` and the nested `capabilities/`
//! (`ev`, `key`, `rel`, `abs`, `msc`, `sw`, `led`, `snd`) and `id/`
//! (`bustype`, `vendor`, `product`, `version`) directories consumed by udev's
//! `input_id` builtin. Network interfaces publish the standard `net` class
//! attributes (`ifindex`, `iflink`, `type`, `addr_len`, `addr_assign_type`,
//! `dev_id`, `flags`, `mtu`, `address`, `operstate`, `carrier`, and `speed`
//! when the link reports one). DRM devices
//! expose a synthetic `device` directory modeling a virtio-pci parent with
//! `subsystem`, `uevent`, `vendor`, `device`, `revision`, `subsystem_vendor`
//! and `subsystem_device`, the files libdrm's `drmGetDevice2()` reads.

use alloc::format;
use alloc::vec::Vec;

use kernel_abi::types::Mode;

use crate::vfs::{FileType, S_IFLNK, S_IFREG};

use super::catalog::{Class, Device, DeviceKind};
use super::input::INPUT_KEY_WORDS;

/// Read-only attribute file mode.
pub(super) const ATTR_MODE: u32 = S_IFREG | 0o444;
/// Writable `uevent` attribute mode, matching Linux sysfs.
pub(super) const WRITE_ATTR_MODE: u32 = S_IFREG | 0o644;
/// Symlink mode.
pub(super) const LINK_MODE: u32 = S_IFLNK | 0o777;

/// One attribute inside a device directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Attribute {
    Dev,
    Uevent,
    Subsystem,
    Size,
    IfLink,
    IfIndex,
    Type,
    Address,
    AddrLen,
    AddrAssignType,
    DevId,
    Flags,
    Mtu,
    OperState,
    Carrier,
    Speed,
    TpmVersionMajor,
    Name,
    Phys,
    Uniq,
    Properties,
    Active,
    Status,
    Modes,
    Edid,
    Enabled,
    Dpms,
}

static TTY_ATTRS: [Attribute; 4] = [
    Attribute::Dev,
    Attribute::Uevent,
    Attribute::Subsystem,
    Attribute::Active,
];
static BLOCK_ATTRS: [Attribute; 4] = [
    Attribute::Dev,
    Attribute::Uevent,
    Attribute::Subsystem,
    Attribute::Size,
];
static NET_ATTRS: [Attribute; 14] = [
    Attribute::Uevent,
    Attribute::Subsystem,
    Attribute::IfLink,
    Attribute::IfIndex,
    Attribute::Type,
    Attribute::Address,
    Attribute::AddrLen,
    Attribute::AddrAssignType,
    Attribute::DevId,
    Attribute::Flags,
    Attribute::Mtu,
    Attribute::OperState,
    Attribute::Carrier,
    Attribute::Speed,
];
static INPUT_ATTRS: [Attribute; 7] = [
    Attribute::Dev,
    Attribute::Uevent,
    Attribute::Subsystem,
    Attribute::Name,
    Attribute::Phys,
    Attribute::Uniq,
    Attribute::Properties,
];
static TPM_ATTRS: [Attribute; 4] = [
    Attribute::Dev,
    Attribute::Uevent,
    Attribute::Subsystem,
    Attribute::TpmVersionMajor,
];
static NO_ATTRS: [Attribute; 0] = [];
static DRM_ATTRS: [Attribute; 8] = [
    Attribute::Dev,
    Attribute::Uevent,
    Attribute::Subsystem,
    Attribute::Status,
    Attribute::Modes,
    Attribute::Edid,
    Attribute::Enabled,
    Attribute::Dpms,
];

impl Attribute {
    /// Attributes listed by the canonical device directory.
    ///
    /// `/sys/class/<class>/<device>` is a symlink to this directory, so block
    /// devices expose `size` through both paths, matching Linux.
    pub(super) fn list(class: Class) -> &'static [Self] {
        match class {
            Class::Tty => &TTY_ATTRS,
            Class::Block => &BLOCK_ATTRS,
            Class::Net => &NET_ATTRS,
            Class::Input => &INPUT_ATTRS,
            Class::Tpm => &TPM_ATTRS,
            Class::Drm => &DRM_ATTRS,
            Class::Sound
            | Class::Backlight
            | Class::PowerSupply
            | Class::Thermal
            | Class::Hwmon
            | Class::Leds
            | Class::Rfkill => &NO_ATTRS,
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        match name {
            "dev" => Some(Self::Dev),
            "uevent" => Some(Self::Uevent),
            "subsystem" => Some(Self::Subsystem),
            "size" => Some(Self::Size),
            "iflink" => Some(Self::IfLink),
            "ifindex" => Some(Self::IfIndex),
            "type" => Some(Self::Type),
            "address" => Some(Self::Address),
            "addr_len" => Some(Self::AddrLen),
            "addr_assign_type" => Some(Self::AddrAssignType),
            "dev_id" => Some(Self::DevId),
            "flags" => Some(Self::Flags),
            "mtu" => Some(Self::Mtu),
            "operstate" => Some(Self::OperState),
            "carrier" => Some(Self::Carrier),
            "speed" => Some(Self::Speed),
            "tpm_version_major" => Some(Self::TpmVersionMajor),
            "name" => Some(Self::Name),
            "phys" => Some(Self::Phys),
            "uniq" => Some(Self::Uniq),
            "properties" => Some(Self::Properties),
            "active" => Some(Self::Active),
            "status" => Some(Self::Status),
            "modes" => Some(Self::Modes),
            "edid" => Some(Self::Edid),
            "enabled" => Some(Self::Enabled),
            "dpms" => Some(Self::Dpms),
            _ => None,
        }
    }

    /// Whether this attribute is published for `device`.
    ///
    /// `active` is a virtual-terminal attribute: Linux exposes it on `tty0`,
    /// the active VT device used by systemd-logind, not on every tty.
    pub(super) fn applies(self, _class: Class, device: &Device) -> bool {
        let connector = matches!(&device.kind, DeviceKind::DrmConnector { .. });
        match self {
            Self::Active => matches!(&device.kind, DeviceKind::Tty { .. }) && device.name == "tty0",
            Self::Speed => matches!(&device.kind, DeviceKind::Net { info } if info.speed.is_some()),
            Self::Dev => !connector,
            Self::Status | Self::Modes | Self::Edid | Self::Enabled | Self::Dpms => connector,
            _ => true,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Uevent => "uevent",
            Self::Subsystem => "subsystem",
            Self::Size => "size",
            Self::IfLink => "iflink",
            Self::IfIndex => "ifindex",
            Self::Type => "type",
            Self::Address => "address",
            Self::AddrLen => "addr_len",
            Self::AddrAssignType => "addr_assign_type",
            Self::DevId => "dev_id",
            Self::Flags => "flags",
            Self::Mtu => "mtu",
            Self::OperState => "operstate",
            Self::Carrier => "carrier",
            Self::Speed => "speed",
            Self::TpmVersionMajor => "tpm_version_major",
            Self::Name => "name",
            Self::Phys => "phys",
            Self::Uniq => "uniq",
            Self::Properties => "properties",
            Self::Active => "active",
            Self::Status => "status",
            Self::Modes => "modes",
            Self::Edid => "edid",
            Self::Enabled => "enabled",
            Self::Dpms => "dpms",
        }
    }

    /// Position inside the eight-inode slot reserved for a device.
    pub(super) fn index(self) -> u64 {
        match self {
            Self::Dev => 0,
            Self::Uevent => 1,
            Self::Subsystem => 2,
            Self::Size => 3,
            Self::IfLink => 3,
            Self::IfIndex => 4,
            Self::Type => 5,
            Self::Address => 6,
            Self::AddrLen => 7,
            Self::AddrAssignType => 8,
            Self::DevId => 9,
            Self::Flags => 10,
            Self::Mtu => 11,
            Self::OperState => 12,
            Self::Carrier => 13,
            Self::Speed => 14,
            Self::TpmVersionMajor => 3,
            Self::Name => 3,
            Self::Phys => 4,
            Self::Uniq => 5,
            Self::Properties => 6,
            Self::Active => 3,
            Self::Status => 3,
            Self::Modes => 4,
            Self::Edid => 5,
            Self::Enabled => 6,
            Self::Dpms => 7,
        }
    }

    pub(super) fn mode(self) -> Mode {
        match self {
            Self::Subsystem => Mode::new(LINK_MODE),
            Self::Uevent => Mode::new(WRITE_ATTR_MODE),
            _ => Mode::new(ATTR_MODE),
        }
    }

    pub(super) fn file_type(self) -> FileType {
        match self {
            Self::Subsystem => FileType::Symlink,
            _ => FileType::File,
        }
    }

    /// Attribute bytes, or `None` when the attribute does not apply to the
    /// device class.
    pub(super) fn content(self, class: Class, device: &Device) -> Option<Vec<u8>> {
        match self {
            Self::Dev => device
                .kind
                .numbers()
                .map(|(major, minor)| format!("{major}:{minor}\n").into_bytes()),
            Self::Uevent => Some(uevent(device)),
            Self::Subsystem => Some(format!("/sys/class/{}", class.name()).into_bytes()),
            Self::Size => device
                .kind
                .size_sectors()
                .map(|sectors| format!("{sectors}\n").into_bytes()),
            Self::IfLink => match &device.kind {
                DeviceKind::Net { info } => Some(format!("{}\n", info.iflink).into_bytes()),
                _ => None,
            },
            Self::IfIndex => match &device.kind {
                DeviceKind::Net { info } => Some(format!("{}\n", info.ifindex).into_bytes()),
                _ => None,
            },
            Self::Type => match &device.kind {
                DeviceKind::Net { info } => Some(format!("{}\n", info.arp_type).into_bytes()),
                _ => None,
            },
            Self::Address => match &device.kind {
                DeviceKind::Net { info } => Some(format!("{}\n", info.address).into_bytes()),
                _ => None,
            },
            Self::AddrLen => match &device.kind {
                DeviceKind::Net { info } => Some(format!("{}\n", info.addr_len).into_bytes()),
                _ => None,
            },
            Self::AddrAssignType => match &device.kind {
                DeviceKind::Net { info } => {
                    Some(format!("{}\n", info.addr_assign_type).into_bytes())
                }
                _ => None,
            },
            Self::DevId => match &device.kind {
                DeviceKind::Net { info } => Some(format!("{}\n", info.dev_id).into_bytes()),
                _ => None,
            },
            Self::Flags => match &device.kind {
                DeviceKind::Net { info } => Some(format!("0x{:x}\n", info.flags).into_bytes()),
                _ => None,
            },
            Self::Mtu => match &device.kind {
                DeviceKind::Net { info } => Some(format!("{}\n", info.mtu).into_bytes()),
                _ => None,
            },
            Self::OperState => match &device.kind {
                DeviceKind::Net { info } => Some(format!("{}\n", info.operstate).into_bytes()),
                _ => None,
            },
            Self::Carrier => match &device.kind {
                DeviceKind::Net { info } => Some(format!("{}\n", info.carrier).into_bytes()),
                _ => None,
            },
            Self::Speed => match &device.kind {
                DeviceKind::Net { info } => {
                    info.speed.map(|speed| format!("{speed}\n").into_bytes())
                }
                _ => None,
            },
            Self::TpmVersionMajor => match &device.kind {
                DeviceKind::Tpm { version_major, .. } => {
                    Some(format!("{version_major}\n").into_bytes())
                }
                _ => None,
            },
            Self::Name => match &device.kind {
                DeviceKind::Input { info, .. } => Some(format!("{}\n", info.name).into_bytes()),
                _ => None,
            },
            Self::Phys => match &device.kind {
                DeviceKind::Input { info, .. } => Some(format!("{}\n", info.phys).into_bytes()),
                _ => None,
            },
            Self::Uniq => match &device.kind {
                DeviceKind::Input { info, .. } => Some(format!("{}\n", info.uniq).into_bytes()),
                _ => None,
            },
            Self::Properties => match &device.kind {
                DeviceKind::Input { info, .. } => {
                    Some(format!("{:x}\n", info.prop_bits).into_bytes())
                }
                _ => None,
            },
            Self::Active => device
                .kind
                .numbers()
                .filter(|_| device.name == "tty0")
                .map(|_| {
                    let mut text = super::vt::active_tty().into_bytes();
                    if !text.ends_with(b"\n") {
                        text.push(b'\n');
                    }
                    text
                }),
            Self::Status => match &device.kind {
                DeviceKind::DrmConnector { info } => {
                    Some(format!("{}\n", info.status).into_bytes())
                }
                _ => None,
            },
            Self::Modes => match &device.kind {
                DeviceKind::DrmConnector { info } => {
                    let mut out = Vec::new();
                    for mode in &info.modes {
                        out.extend_from_slice(mode.as_bytes());
                        out.push(b'\n');
                    }
                    Some(out)
                }
                _ => None,
            },
            Self::Edid => match &device.kind {
                DeviceKind::DrmConnector { info } => Some(info.edid.clone()),
                _ => None,
            },
            Self::Enabled => match &device.kind {
                DeviceKind::DrmConnector { info } => Some(if info.enabled {
                    b"enabled\n".to_vec()
                } else {
                    b"disabled\n".to_vec()
                }),
                _ => None,
            },
            Self::Dpms => match &device.kind {
                DeviceKind::DrmConnector { info } => Some(format!("{}\n", info.dpms).into_bytes()),
                _ => None,
            },
        }
    }
}

/// Nested attribute directory supported by an input device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Subdir {
    Capabilities,
    Id,
}

static SUBDIRS: [Subdir; 2] = [Subdir::Capabilities, Subdir::Id];

impl Subdir {
    pub(super) const ALL: &'static [Self] = &SUBDIRS;

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|subdir| subdir.name() == name)
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Capabilities => "capabilities",
            Self::Id => "id",
        }
    }

    /// Position within the per-device nested inode range.
    pub(super) fn index(self) -> u64 {
        match self {
            Self::Capabilities => 0,
            Self::Id => 1,
        }
    }
}

/// One attribute inside a nested input directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SubAttr {
    Ev,
    Key,
    Rel,
    Abs,
    Msc,
    Sw,
    Led,
    Snd,
    Ff,
    Bustype,
    Vendor,
    Product,
    Version,
}

static CAPABILITY_ATTRS: [SubAttr; 9] = [
    SubAttr::Ev,
    SubAttr::Key,
    SubAttr::Rel,
    SubAttr::Abs,
    SubAttr::Msc,
    SubAttr::Sw,
    SubAttr::Led,
    SubAttr::Snd,
    SubAttr::Ff,
];
static ID_ATTRS: [SubAttr; 4] = [
    SubAttr::Bustype,
    SubAttr::Vendor,
    SubAttr::Product,
    SubAttr::Version,
];

impl SubAttr {
    pub(super) fn list(subdir: Subdir) -> &'static [Self] {
        match subdir {
            Subdir::Capabilities => &CAPABILITY_ATTRS,
            Subdir::Id => &ID_ATTRS,
        }
    }

    pub(super) fn from_name(subdir: Subdir, name: &str) -> Option<Self> {
        Self::list(subdir)
            .iter()
            .copied()
            .find(|attr| attr.name() == name)
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Ev => "ev",
            Self::Key => "key",
            Self::Rel => "rel",
            Self::Abs => "abs",
            Self::Msc => "msc",
            Self::Sw => "sw",
            Self::Led => "led",
            Self::Snd => "snd",
            Self::Ff => "ff",
            Self::Bustype => "bustype",
            Self::Vendor => "vendor",
            Self::Product => "product",
            Self::Version => "version",
        }
    }

    /// Position inside the nested directory inode sub-range.
    pub(super) fn index(self) -> u64 {
        match self {
            Self::Ev => 0,
            Self::Key => 1,
            Self::Rel => 2,
            Self::Abs => 3,
            Self::Msc => 4,
            Self::Sw => 5,
            Self::Led => 6,
            Self::Snd => 7,
            Self::Ff => 8,
            Self::Bustype => 0,
            Self::Vendor => 1,
            Self::Product => 2,
            Self::Version => 3,
        }
    }

    pub(super) fn mode(self) -> Mode {
        Mode::new(ATTR_MODE)
    }

    pub(super) fn file_type(self) -> FileType {
        FileType::File
    }

    pub(super) fn content(self, device: &Device) -> Option<Vec<u8>> {
        let DeviceKind::Input { info, .. } = &device.kind else {
            return None;
        };
        let bytes = match self {
            Self::Ev => format!("{:x}\n", info.ev_bits).into_bytes(),
            Self::Key => format_bitmap(&info.key_bits),
            Self::Rel => format!("{:x}\n", info.rel_bits).into_bytes(),
            Self::Abs => format!("{:x}\n", info.abs_bits).into_bytes(),
            Self::Msc => format!("{:x}\n", info.msc_bits).into_bytes(),
            Self::Sw => format!("{:x}\n", info.sw_bits).into_bytes(),
            Self::Led => format!("{:x}\n", info.led_bits).into_bytes(),
            Self::Snd => format!("{:x}\n", info.snd_bits).into_bytes(),
            Self::Ff => format!("{:x}\n", info.ff_bits).into_bytes(),
            Self::Bustype => format!("{:04x}\n", info.bustype).into_bytes(),
            Self::Vendor => format!("{:04x}\n", info.vendor).into_bytes(),
            Self::Product => format!("{:04x}\n", info.product).into_bytes(),
            Self::Version => format!("{:04x}\n", info.version).into_bytes(),
        };
        Some(bytes)
    }
}

/// One attribute of the synthetic parent (`device/`) directory of a DRM node.
///
/// libdrm resolves `/sys/dev/char/<major>:<minor>/device` and inspects the
/// `subsystem` link basename to classify the bus. A `virtio` basename selects
/// `DRM_BUS_VIRTIO`, after which PCI identity files are parsed for the
/// device's bus/device/vendor information.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ParentAttr {
    Subsystem,
    Uevent,
    Vendor,
    Device,
    Revision,
    SubsystemVendor,
    SubsystemDevice,
}

static PARENT_ATTRS: [ParentAttr; 7] = [
    ParentAttr::Subsystem,
    ParentAttr::Uevent,
    ParentAttr::Vendor,
    ParentAttr::Device,
    ParentAttr::Revision,
    ParentAttr::SubsystemVendor,
    ParentAttr::SubsystemDevice,
];

impl ParentAttr {
    pub(super) const ALL: &'static [Self] = &PARENT_ATTRS;

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|attr| attr.name() == name)
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Subsystem => "subsystem",
            Self::Uevent => "uevent",
            Self::Vendor => "vendor",
            Self::Device => "device",
            Self::Revision => "revision",
            Self::SubsystemVendor => "subsystem_vendor",
            Self::SubsystemDevice => "subsystem_device",
        }
    }

    /// Position inside the parent device inode range.
    pub(super) fn index(self) -> u64 {
        match self {
            Self::Subsystem => 0,
            Self::Uevent => 1,
            Self::Vendor => 2,
            Self::Device => 3,
            Self::Revision => 4,
            Self::SubsystemVendor => 5,
            Self::SubsystemDevice => 6,
        }
    }

    pub(super) fn mode(self) -> Mode {
        match self {
            Self::Subsystem => Mode::new(LINK_MODE),
            _ => Mode::new(ATTR_MODE),
        }
    }

    pub(super) fn file_type(self) -> FileType {
        match self {
            Self::Subsystem => FileType::Symlink,
            _ => FileType::File,
        }
    }

    /// Attribute bytes or symlink payload. The parent is fixed as virtio-pci
    /// slot `0000:00:01.0` with virtio's PCI IDs (`1af4:1050`, subsystem
    /// `1af4:0001`, revision 1). The relative `subsystem` target resolves to
    /// `/sys/bus/virtio` when sysfs is mounted at `/sys` and also works when
    /// sysfs itself is the walk root.
    pub(super) fn content(self) -> &'static [u8] {
        match self {
            Self::Subsystem => b"../../../../../bus/virtio",
            Self::Uevent => b"PCI_SLOT_NAME=0000:00:01.0\n",
            Self::Vendor => b"0x1af4\n",
            Self::Device => b"0x1050\n",
            Self::Revision => b"0x01\n",
            Self::SubsystemVendor => b"0x1af4\n",
            Self::SubsystemDevice => b"0x0001\n",
        }
    }
}

/// Format a key bitmap the way Linux `input_print_bitmap` does: 64-bit words
/// from the highest to the lowest, space-separated, newline terminated.
fn format_bitmap(words: &[u64; INPUT_KEY_WORDS]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut first = true;
    for word in words.iter().rev() {
        if !first {
            out.push(b' ');
        }
        first = false;
        out.extend_from_slice(format!("{word:x}").as_bytes());
    }
    out.push(b'\n');
    out
}

/// Hotplug-style `KEY=VALUE` lines for one device, newline terminated.
fn uevent(device: &Device) -> Vec<u8> {
    match &device.kind {
        DeviceKind::Tty { major, minor } => {
            format!("MAJOR={major}\nMINOR={minor}\nDEVNAME={}\n", device.name).into_bytes()
        }
        DeviceKind::Block {
            major,
            minor,
            devtype,
            ..
        } => format!(
            "MAJOR={major}\nMINOR={minor}\nDEVNAME={}\nDEVTYPE={}\n",
            device.name,
            devtype.name()
        )
        .into_bytes(),
        DeviceKind::Net { info } => {
            format!("INTERFACE={}\nIFINDEX={}\n", device.name, info.ifindex).into_bytes()
        }
        DeviceKind::Input {
            major,
            minor,
            devname,
            info,
        } => format!(
            "MAJOR={major}\nMINOR={minor}\nDEVNAME={devname}\nNAME=\"{}\"\n",
            info.name
        )
        .into_bytes(),
        DeviceKind::Tpm { major, minor, .. } => {
            format!("MAJOR={major}\nMINOR={minor}\nDEVNAME={}\n", device.name).into_bytes()
        }
        DeviceKind::Drm {
            major,
            minor,
            devname,
        } => format!("MAJOR={major}\nMINOR={minor}\nDEVNAME={devname}\nDEVTYPE=drm_minor\n")
            .into_bytes(),
        DeviceKind::DrmConnector { .. } => b"HOTPLUG=1\n".to_vec(),
    }
}
