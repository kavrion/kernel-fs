//! `Inode` implementation for synthetic sysfs nodes.

use super::*;

/// Inode wrapper over one synthetic sysfs node.
pub(crate) struct SysNode {
    node: Node,
}

impl SysNode {
    pub(super) fn new(node: Node) -> Self {
        Self { node }
    }

    /// Root of a freshly mounted sysfs instance.
    pub(crate) fn root() -> Self {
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
            DeviceKind::Net { info } => Some(info.ifindex),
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
