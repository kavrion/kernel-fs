//! Attributes published inside each device directory.
//!
//! Attribute bytes are generated on every request; nothing is cached. `dev`
//! reports `MAJOR:MINOR`, `uevent` the newline-terminated `KEY=VALUE` lines and
//! `subsystem` is a symlink to `/sys/class/<class>`. `uevent` is writable
//! (`0644`) to accept `udevadm trigger`; every other attribute stays `0444`.
//! TPM devices also expose read-only `tpm_version_major`.

use alloc::format;
use alloc::vec::Vec;

use kernel_abi::types::Mode;

use crate::vfs::{FileType, S_IFLNK, S_IFREG};

use super::catalog::{Class, Device, DeviceKind};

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
    IfIndex,
    Type,
    Address,
    TpmVersionMajor,
}

static TTY_ATTRS: [Attribute; 3] = [Attribute::Dev, Attribute::Uevent, Attribute::Subsystem];
static BLOCK_ATTRS: [Attribute; 4] = [
    Attribute::Dev,
    Attribute::Uevent,
    Attribute::Subsystem,
    Attribute::Size,
];
static NET_ATTRS: [Attribute; 5] = [
    Attribute::Uevent,
    Attribute::Subsystem,
    Attribute::IfIndex,
    Attribute::Type,
    Attribute::Address,
];
static INPUT_ATTRS: [Attribute; 3] = [Attribute::Dev, Attribute::Uevent, Attribute::Subsystem];
static TPM_ATTRS: [Attribute; 4] = [
    Attribute::Dev,
    Attribute::Uevent,
    Attribute::Subsystem,
    Attribute::TpmVersionMajor,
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
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        match name {
            "dev" => Some(Self::Dev),
            "uevent" => Some(Self::Uevent),
            "subsystem" => Some(Self::Subsystem),
            "size" => Some(Self::Size),
            "ifindex" => Some(Self::IfIndex),
            "type" => Some(Self::Type),
            "address" => Some(Self::Address),
            "tpm_version_major" => Some(Self::TpmVersionMajor),
            _ => None,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Uevent => "uevent",
            Self::Subsystem => "subsystem",
            Self::Size => "size",
            Self::IfIndex => "ifindex",
            Self::Type => "type",
            Self::Address => "address",
            Self::TpmVersionMajor => "tpm_version_major",
        }
    }

    /// Position inside the eight-inode slot reserved for a device.
    pub(super) fn index(self) -> u64 {
        match self {
            Self::Dev => 0,
            Self::Uevent => 1,
            Self::Subsystem => 2,
            Self::Size => 3,
            Self::IfIndex => 4,
            Self::Type => 5,
            Self::Address => 6,
            Self::TpmVersionMajor => 3,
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
            Self::IfIndex => match device.kind {
                DeviceKind::Net { ifindex, .. } => Some(format!("{ifindex}\n").into_bytes()),
                _ => None,
            },
            Self::Type => match device.kind {
                DeviceKind::Net { arp_type, .. } => Some(format!("{arp_type}\n").into_bytes()),
                _ => None,
            },
            Self::Address => match device.kind {
                DeviceKind::Net { address, .. } => Some(format!("{address}\n").into_bytes()),
                _ => None,
            },
            Self::TpmVersionMajor => match device.kind {
                DeviceKind::Tpm { version_major, .. } => {
                    Some(format!("{version_major}\n").into_bytes())
                }
                _ => None,
            },
        }
    }
}

/// Hotplug-style `KEY=VALUE` lines for one device, newline terminated.
fn uevent(device: &Device) -> Vec<u8> {
    match device.kind {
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
        DeviceKind::Net { ifindex, .. } => {
            format!("INTERFACE={}\nIFINDEX={ifindex}\n", device.name).into_bytes()
        }
        DeviceKind::Input {
            major,
            minor,
            devname,
            label,
        } => format!("MAJOR={major}\nMINOR={minor}\nDEVNAME={devname}\nNAME=\"{label}\"\n")
            .into_bytes(),
        DeviceKind::Tpm { major, minor, .. } => {
            format!("MAJOR={major}\nMINOR={minor}\nDEVNAME={}\n", device.name).into_bytes()
        }
    }
}
