//! Atributos extendidos del overlay.
//!
//! Las lecturas se sirven del inodo efectivo (superior si ya está
//! materializado, inferior en caso contrario). Las mutaciones fuerzan el
//! copy-up para no modificar la capa inferior.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::{KernelError, KernelResult};

use super::OverlayInode;

/// Lee un atributo extendido del inodo efectivo.
pub(super) fn get_xattr(node: &OverlayInode, name: &str) -> KernelResult<Arc<[u8]>> {
    node.backing()
        .ok_or(KernelError::Abi(Errno::ENODATA))?
        .get_xattr(name)
}

/// Escribe un atributo extendido; materializa el inodo si hace falta.
pub(super) fn set_xattr(
    node: &OverlayInode,
    name: &str,
    value: &[u8],
    flags: u32,
) -> KernelResult<()> {
    node.metadata_target()?.set_xattr(name, value, flags)
}

/// Lista los atributos extendidos del inodo efectivo.
pub(super) fn list_xattrs(node: &OverlayInode) -> KernelResult<Vec<String>> {
    node.backing()
        .ok_or(KernelError::Abi(Errno::EOPNOTSUPP))?
        .list_xattrs()
}

/// Elimina un atributo extendido; materializa el inodo si hace falta.
pub(super) fn remove_xattr(node: &OverlayInode, name: &str) -> KernelResult<()> {
    node.metadata_target()?.remove_xattr(name)
}
