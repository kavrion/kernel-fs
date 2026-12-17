//! Minimal `/proc/sys` tree: kernel identity and the sysctl files systemd and
//! its services read during boot.
//!
//! Only the files needed by the F6 boot are modelled. `hostname` is writable
//! and stored in a bounded buffer; `file-max` and `nr_open` accept numeric
//! writes without changing a real limit yet. Everything else is read-only.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use kernel_abi::types::{Ino, Mode};

use crate::vfs::{DirEntry, FileType, S_IFDIR, S_IFREG};

use super::copy_out;

/// Base of the synthetic inode range reserved for `/proc/sys`.
pub(super) const SYSCTL_INO_BASE: u64 = 0x4000_0000_0000_0000;
const SYSCTL_DIR_MODE: u32 = S_IFDIR | 0o555;
const SYSCTL_FILE_MODE: u32 = S_IFREG | 0o444;
const SYSCTL_WRITE_MODE: u32 = S_IFREG | 0o644;
const HOSTNAME_MAX: usize = 64;
const DEFAULT_HOSTNAME: &[u8] = b"kavrion";

struct Hostname {
    bytes: [u8; HOSTNAME_MAX],
    len: usize,
}

impl Hostname {
    const fn new() -> Self {
        let mut bytes = [0u8; HOSTNAME_MAX];
        let mut index = 0;
        while index < DEFAULT_HOSTNAME.len() {
            bytes[index] = DEFAULT_HOSTNAME[index];
            index += 1;
        }
        Self {
            bytes,
            len: DEFAULT_HOSTNAME.len(),
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

static HOSTNAME: SpinLock<Hostname> = SpinLock::new(Hostname::new());

const DEFAULT_DOMAINNAME: &[u8] = b"(none)";

struct DomainName {
    bytes: [u8; HOSTNAME_MAX],
    len: usize,
}

impl DomainName {
    const fn new() -> Self {
        let mut bytes = [0u8; HOSTNAME_MAX];
        let mut index = 0;
        while index < DEFAULT_DOMAINNAME.len() {
            bytes[index] = DEFAULT_DOMAINNAME[index];
            index += 1;
        }
        Self {
            bytes,
            len: DEFAULT_DOMAINNAME.len(),
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

static DOMAINNAME: SpinLock<DomainName> = SpinLock::new(DomainName::new());

/// Files under `/proc/sys`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SysFile {
    Hostname,
    Domainname,
    OsType,
    OsRelease,
    Version,
    CapLastCap,
    BootId,
    FileMax,
    NrOpen,
}

impl SysFile {
    fn index(self) -> u64 {
        match self {
            Self::Hostname => 1,
            Self::Domainname => 9,
            Self::OsType => 2,
            Self::OsRelease => 3,
            Self::Version => 4,
            Self::CapLastCap => 5,
            Self::BootId => 6,
            Self::FileMax => 7,
            Self::NrOpen => 8,
        }
    }

    fn writable(self) -> bool {
        matches!(
            self,
            Self::Hostname | Self::Domainname | Self::FileMax | Self::NrOpen
        )
    }

    fn content(self) -> Vec<u8> {
        match self {
            Self::Hostname => {
                let mut data = super::backend()
                    .and_then(|backend| backend.hostname())
                    .unwrap_or_else(|| HOSTNAME.lock().as_bytes().to_vec());
                data.push(b'\n');
                data
            }
            Self::Domainname => {
                let mut data = super::backend()
                    .and_then(|backend| backend.domainname())
                    .unwrap_or_else(|| DOMAINNAME.lock().as_bytes().to_vec());
                data.push(b'\n');
                data
            }
            Self::OsType => {
                let mut data = kernel_abi::identity::SYSNAME.as_bytes().to_vec();
                data.push(b'\n');
                data
            }
            Self::OsRelease => {
                let mut data = kernel_abi::identity::OS_RELEASE.as_bytes().to_vec();
                data.push(b'\n');
                data
            }
            Self::Version => {
                let mut data = kernel_abi::identity::VERSION_SYSCTL.as_bytes().to_vec();
                data.push(b'\n');
                data
            }
            Self::CapLastCap => format!("{}\n", kernel_abi::caps::CAP_LAST_CAP).into_bytes(),
            Self::BootId => b"00000000-0000-4000-8000-000000000001\n".to_vec(),
            Self::FileMax => b"9223372036854775807\n".to_vec(),
            Self::NrOpen => b"1048576\n".to_vec(),
        }
    }

    fn write(self, data: &[u8]) -> KernelResult<usize> {
        match self {
            Self::Hostname | Self::Domainname => {
                let text = core::str::from_utf8(data)
                    .map_err(|_| KernelError::InvalidArgument)?
                    .trim_end_matches(['\n', '\r']);
                if text.is_empty()
                    || text.len() > HOSTNAME_MAX
                    || text.as_bytes().contains(&0)
                    || !text.is_ascii()
                {
                    return Err(KernelError::InvalidArgument);
                }
                if let Some(backend) = super::backend() {
                    let result = if matches!(self, Self::Hostname) {
                        backend.set_hostname(text)
                    } else {
                        backend.set_domainname(text)
                    };
                    if let Some(result) = result {
                        result?;
                        return Ok(data.len());
                    }
                }
                if matches!(self, Self::Hostname) {
                    let mut hostname = HOSTNAME.lock();
                    hostname.bytes = [0u8; HOSTNAME_MAX];
                    hostname.bytes[..text.len()].copy_from_slice(text.as_bytes());
                    hostname.len = text.len();
                } else {
                    let mut domainname = DOMAINNAME.lock();
                    domainname.bytes = [0u8; HOSTNAME_MAX];
                    domainname.bytes[..text.len()].copy_from_slice(text.as_bytes());
                    domainname.len = text.len();
                }
                Ok(data.len())
            }
            Self::FileMax | Self::NrOpen => {
                let text = core::str::from_utf8(data)
                    .map_err(|_| KernelError::InvalidArgument)?
                    .trim();
                if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(KernelError::InvalidArgument);
                }
                let value = text
                    .parse::<u64>()
                    .map_err(|_| KernelError::InvalidArgument)?;
                if value == 0 {
                    return Err(KernelError::InvalidArgument);
                }
                Ok(data.len())
            }
            _ => Err(KernelError::Abi(Errno::EROFS)),
        }
    }
}

/// Nodes of the `/proc/sys` tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SysNode {
    Root,
    Kernel,
    KernelRandom,
    Fs,
    File(SysFile),
}

impl SysNode {
    pub(super) fn ino(self) -> u64 {
        let offset = match self {
            Self::Root => 1,
            Self::Kernel => 2,
            Self::KernelRandom => 3,
            Self::Fs => 4,
            Self::File(file) => 16 + file.index(),
        };
        SYSCTL_INO_BASE.wrapping_add(offset)
    }

    pub(super) fn is_dir(self) -> bool {
        matches!(
            self,
            Self::Root | Self::Kernel | Self::KernelRandom | Self::Fs
        )
    }

    pub(super) fn mode(self) -> Mode {
        match self {
            Self::Root | Self::Kernel | Self::KernelRandom | Self::Fs => Mode::new(SYSCTL_DIR_MODE),
            Self::File(file) if file.writable() => Mode::new(SYSCTL_WRITE_MODE),
            Self::File(_) => Mode::new(SYSCTL_FILE_MODE),
        }
    }

    pub(super) fn content(self) -> Option<Vec<u8>> {
        match self {
            Self::File(file) => Some(file.content()),
            _ => None,
        }
    }

    pub(super) fn read(self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        let data = self.content().ok_or(KernelError::Abi(Errno::EISDIR))?;
        Ok(copy_out(&data, offset, buf))
    }

    pub(super) fn write(self, data: &[u8]) -> KernelResult<usize> {
        match self {
            Self::File(file) => file.write(data),
            _ => Err(KernelError::Abi(Errno::EISDIR)),
        }
    }

    pub(super) fn lookup(self, name: &str) -> Option<SysNode> {
        if name.is_empty() {
            return None;
        }
        match self {
            Self::Root => match name {
                "kernel" => Some(Self::Kernel),
                "fs" => Some(Self::Fs),
                _ => None,
            },
            Self::Kernel => match name {
                "hostname" => Some(Self::File(SysFile::Hostname)),
                "domainname" => Some(Self::File(SysFile::Domainname)),
                "ostype" => Some(Self::File(SysFile::OsType)),
                "osrelease" => Some(Self::File(SysFile::OsRelease)),
                "version" => Some(Self::File(SysFile::Version)),
                "cap_last_cap" => Some(Self::File(SysFile::CapLastCap)),
                "random" => Some(Self::KernelRandom),
                _ => None,
            },
            Self::KernelRandom => match name {
                "boot_id" => Some(Self::File(SysFile::BootId)),
                _ => None,
            },
            Self::Fs => match name {
                "file-max" => Some(Self::File(SysFile::FileMax)),
                "nr_open" => Some(Self::File(SysFile::NrOpen)),
                _ => None,
            },
            Self::File(_) => None,
        }
    }

    pub(super) fn entries(self) -> KernelResult<Vec<DirEntry>> {
        let children: &[(&str, SysNode)] = match self {
            Self::Root => &[("kernel", Self::Kernel), ("fs", Self::Fs)],
            Self::Kernel => &[
                ("cap_last_cap", Self::File(SysFile::CapLastCap)),
                ("domainname", Self::File(SysFile::Domainname)),
                ("hostname", Self::File(SysFile::Hostname)),
                ("osrelease", Self::File(SysFile::OsRelease)),
                ("ostype", Self::File(SysFile::OsType)),
                ("random", Self::KernelRandom),
                ("version", Self::File(SysFile::Version)),
            ],
            Self::KernelRandom => &[("boot_id", Self::File(SysFile::BootId))],
            Self::Fs => &[
                ("file-max", Self::File(SysFile::FileMax)),
                ("nr_open", Self::File(SysFile::NrOpen)),
            ],
            Self::File(_) => return Err(KernelError::Abi(Errno::ENOTDIR)),
        };
        let mut entries = Vec::with_capacity(children.len() + 2);
        entries.push(DirEntry::new(
            String::from("."),
            Ino::new(self.ino()),
            FileType::Dir,
        ));
        entries.push(DirEntry::new(
            String::from(".."),
            Ino::new(self.ino()),
            FileType::Dir,
        ));
        for (name, node) in children {
            entries.push(DirEntry::new(
                String::from(*name),
                Ino::new(node.ino()),
                if node.is_dir() {
                    FileType::Dir
                } else {
                    FileType::File
                },
            ));
        }
        Ok(entries)
    }
}
