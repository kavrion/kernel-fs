//! Device filesystem (devtmpfs) placeholder.
//!
//! Automatic device nodes need a driver model and hotplug notifications. The
//! type exists to reserve the mount name; node creation is not implemented.

use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::vfs::{FileSystem, InodeRef};

/// devtmpfs driver placeholder.
#[derive(Clone, Copy, Debug, Default)]
pub struct DevFs;

impl DevFs {
    pub const fn new() -> Self {
        Self
    }
}

impl FileSystem for DevFs {
    fn name(&self) -> &'static str {
        "devtmpfs"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Err(KernelError::NotSupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_mount_until_implemented() {
        assert_eq!(DevFs::new().name(), "devtmpfs");
        assert_eq!(
            DevFs::new()
                .mount("devtmpfs", MountFlags::empty())
                .err()
                .unwrap(),
            KernelError::NotSupported
        );
    }
}
