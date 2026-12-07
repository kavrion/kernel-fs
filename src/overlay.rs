//! Overlay filesystem placeholder.
//!
//! The layer configuration is accepted and stored so callers can build a
//! mount request, but mounting (whiteouts, copy-up, workdir) is not
//! implemented yet.

use alloc::string::String;

use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::vfs::{FileSystem, InodeRef};

/// Lower/upper/work directory triple from the mount data string.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverlayConfig {
    pub lower: String,
    pub upper: String,
    pub work: String,
}

impl OverlayConfig {
    pub fn new(lower: &str, upper: &str, work: &str) -> Self {
        Self {
            lower: String::from(lower),
            upper: String::from(upper),
            work: String::from(work),
        }
    }
}

/// overlayfs driver placeholder.
#[derive(Clone, Debug, Default)]
pub struct OverlayFs {
    config: OverlayConfig,
}

impl OverlayFs {
    pub fn new(config: OverlayConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &OverlayConfig {
        &self.config
    }
}

impl FileSystem for OverlayFs {
    fn name(&self) -> &'static str {
        "overlay"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Err(KernelError::NotSupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_layer_configuration() {
        let fs = OverlayFs::new(OverlayConfig::new("/lower", "/upper", "/work"));
        assert_eq!(fs.config().lower, "/lower");
        assert_eq!(
            fs.mount("overlay", MountFlags::empty()).err().unwrap(),
            KernelError::NotSupported
        );
    }
}
