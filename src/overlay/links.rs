//! Enlaces duros, extracción/inserción de hijos y actualización del padre.
//!
//! Estas operaciones trabajan siempre sobre la capa superior. Un enlace duro
//! cuyo destino solo existe en la capa inferior se materializa primero, y un
//! renombrado deja un whiteout en el nombre anterior cuando el original
//! también existía abajo.

use alloc::sync::Arc;

use kernel_abi::Errno;
use kernel_abi::types::Ino;
use kernel_core::{KernelError, KernelResult};

use crate::vfs::{FileType, Inode, InodeRef};

use super::copy;
use super::{
    OverlayInode, optional_lookup, require_same_filesystem, validate_new_name, whiteout_for,
};

/// Crea un enlace duro `name` en `node` apuntando a `target`.
pub(super) fn hard_link(node: &OverlayInode, name: &str, target: &InodeRef) -> KernelResult<()> {
    if node.readonly {
        return Err(KernelError::Abi(Errno::EROFS));
    }
    validate_new_name(name)?;
    if target.file_type().is_dir() {
        return Err(KernelError::Abi(Errno::EPERM));
    }
    match node.lookup(name) {
        Ok(_) => return Err(KernelError::AlreadyExists),
        Err(KernelError::NotFound) => {}
        Err(error) => return Err(error),
    }
    let upper_dir = node.upper_dir()?;
    let upper_target = target.materialize_upper()?;
    require_same_filesystem(&upper_target, &upper_dir)?;
    let mut removed_whiteout = false;
    if let Some(whiteout) = whiteout_for(name)? {
        match upper_dir.unlink(&whiteout) {
            Ok(()) => removed_whiteout = true,
            Err(KernelError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    match upper_dir.hard_link(name, &upper_target) {
        Ok(()) => Ok(()),
        Err(error) => {
            if removed_whiteout {
                let _ = node.whiteout(&upper_dir, name);
            }
            Err(error)
        }
    }
}

/// Retira `name` de `node` sin ajustar su número de enlaces (renombrado).
pub(super) fn take_child(node: &OverlayInode, name: &str) -> KernelResult<InodeRef> {
    if node.readonly {
        return Err(KernelError::Abi(Errno::EROFS));
    }
    validate_new_name(name)?;
    let upper_dir = node.upper_dir()?;
    if node.is_hidden(&upper_dir, name)? {
        return Err(KernelError::NotFound);
    }
    let upper = optional_lookup(&upper_dir, name)?;
    let lower = node.lower_lookup(name)?;
    if upper.is_none() && lower.is_none() {
        return Err(KernelError::NotFound);
    }
    let kind = upper
        .as_ref()
        .or(lower.as_ref())
        .map_or(FileType::Unknown, |node| node.file_type());
    if kind.is_dir() {
        // Renombrar directorios necesita metadatos redirect/opaque; se
        // notifica como cambio de dispositivo en lugar de corromper las capas.
        return Err(KernelError::Abi(Errno::EXDEV));
    }
    if upper.is_none() {
        let child = OverlayInode::new(
            name,
            None,
            lower.clone(),
            Some(Arc::clone(node.dir()?)),
            node.readonly,
        )?;
        copy::copy_up(&child)?;
    }
    let taken = upper_dir.take_child(name)?;
    if lower.is_some()
        && let Err(error) = node.whiteout(&upper_dir, name)
    {
        let _ = upper_dir.put_child(name, Arc::clone(&taken));
        return Err(error);
    }
    Ok(taken)
}

/// Inserta un inodo existente bajo `name` sin ajustar su número de enlaces.
pub(super) fn put_child(node: &OverlayInode, name: &str, inode: InodeRef) -> KernelResult<()> {
    if node.readonly {
        return Err(KernelError::Abi(Errno::EROFS));
    }
    validate_new_name(name)?;
    let upper_dir = node.upper_dir()?;
    let upper = match inode.materialize_upper() {
        Ok(upper) => upper,
        Err(KernelError::NotSupported) => Arc::clone(&inode),
        Err(error) => return Err(error),
    };
    require_same_filesystem(&upper, &upper_dir)?;
    if optional_lookup(&upper_dir, name)?.is_some() {
        return Err(KernelError::AlreadyExists);
    }
    let mut removed_whiteout = false;
    if let Some(whiteout) = whiteout_for(name)? {
        match upper_dir.unlink(&whiteout) {
            Ok(()) => removed_whiteout = true,
            Err(KernelError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    match upper_dir.put_child(name, Arc::clone(&upper)) {
        Ok(()) => Ok(()),
        Err(error) => {
            if removed_whiteout {
                let _ = node.whiteout(&upper_dir, name);
            }
            Err(error)
        }
    }
}

/// Actualiza el padre cacheado del inodo superior, si ya existe.
pub(super) fn set_parent(node: &OverlayInode, parent: Ino) -> KernelResult<()> {
    match node.upper() {
        Some(upper) => upper.set_parent(parent),
        None => Ok(()),
    }
}
