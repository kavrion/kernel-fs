//! procfs placeholder.
//!
//! procfs is a synthetic filesystem: content is generated from kernel state
//! and never backed by a block device. The driver interface exists so `/proc`
//! can be registered, but generation is not implemented yet.

use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::vfs::{FileSystem, InodeRef};

/// procfs driver placeholder.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcFs;

impl ProcFs {
    pub const fn new() -> Self {
        Self
    }
}

impl FileSystem for ProcFs {
    fn name(&self) -> &'static str {
        "proc"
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
        assert_eq!(ProcFs::new().name(), "proc");
        assert_eq!(
            ProcFs::new()
                .mount("proc", MountFlags::empty())
                .err()
                .unwrap(),
            KernelError::NotSupported
        );
    }
}
