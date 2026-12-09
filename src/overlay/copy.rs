//! Copia hacia la capa superior (*copy-up*) del overlay.
//!
//! Materializa un inodo que solo existe en la capa inferior dentro del
//! directorio superior correspondiente, preservando datos, enlaces simbólicos
//! y metadatos. Cualquier fallo elimina la entrada recién creada para que un
//! reintento no observe metadatos a medio copiar.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::Mode;
use kernel_core::{KernelError, KernelResult};

use crate::path;
use crate::vfs::{FileType, InodeRef};

use super::{COPY_CHUNK, OverlayInode, optional_lookup, whiteout_for};

/// Copia un archivo o enlace simbólico inferior al directorio superior,
/// preservando metadatos, y cachea el nuevo inodo.
pub(super) fn copy_up(node: &OverlayInode) -> KernelResult<InodeRef> {
    if node.readonly {
        return Err(KernelError::Abi(Errno::EROFS));
    }
    if let Some(upper) = node.upper() {
        return Ok(upper);
    }
    let Some(lower) = &node.lower else {
        return Err(KernelError::NotFound);
    };
    let kind = lower.file_type();
    if kind.is_dir() {
        return Err(KernelError::Abi(Errno::EISDIR));
    }
    if !matches!(kind, FileType::File | FileType::Symlink) {
        return Err(KernelError::NotSupported);
    }
    let Some(parent) = &node.parent else {
        return Err(KernelError::InvalidArgument);
    };
    let parent_upper = parent.ensure_upper()?;
    if let Some(whiteout) = whiteout_for(&node.name)?
        && optional_lookup(&parent_upper, &whiteout)?.is_some()
    {
        return Err(KernelError::NotFound);
    }
    if let Some(existing) = optional_lookup(&parent_upper, &node.name)? {
        if existing.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        *node.upper.lock() = Some(Arc::clone(&existing));
        return Ok(existing);
    }
    let permissions = Mode::new(lower.mode().get() & 0o7777);
    let upper = match kind {
        FileType::File => {
            let upper = parent_upper.create(&node.name, permissions)?;
            if let Err(error) = copy_data(lower, &upper) {
                let _ = parent_upper.unlink(&node.name);
                return Err(error);
            }
            upper
        }
        FileType::Symlink => parent_upper.symlink(&node.name, &read_link_target(lower)?)?,
        _ => return Err(KernelError::NotSupported),
    };
    if let Err(error) = copy_metadata(lower, &upper, permissions) {
        let _ = parent_upper.unlink(&node.name);
        return Err(error);
    }
    *node.upper.lock() = Some(Arc::clone(&upper));
    Ok(upper)
}

/// Copia propietario y marcas de tiempo de un inodo inferior recién
/// materializado.
pub(super) fn copy_owner_and_times(lower: &InodeRef, upper: &InodeRef) -> KernelResult<()> {
    upper
        .set_owner(lower.uid(), lower.gid())
        .and_then(|()| upper.set_times(Some(lower.atime()), Some(lower.mtime())))
}

/// Copia modo, propietario, marcas de tiempo y atributos extendidos.
fn copy_metadata(lower: &InodeRef, upper: &InodeRef, permissions: Mode) -> KernelResult<()> {
    upper
        .set_mode(permissions)
        .and_then(|()| copy_owner_and_times(lower, upper))
        .and_then(|()| copy_xattrs(lower, upper))
}

/// Copia cada atributo extendido inferior al inodo superior recién creado.
///
/// Cualquier fallo aborta el copy-up; el llamador elimina la entrada superior
/// parcialmente creada para que un reintento no observe metadatos a medio
/// copiar.
fn copy_xattrs(lower: &InodeRef, upper: &InodeRef) -> KernelResult<()> {
    for name in lower.list_xattrs()? {
        let value = lower.get_xattr(&name)?;
        upper.set_xattr(&name, &value, 0)?;
    }
    Ok(())
}

/// Lee el destino de un enlace simbólico inferior en una cadena propia.
fn read_link_target(lower: &InodeRef) -> KernelResult<String> {
    let size = usize::try_from(lower.size().min(path::MAX_PATH_LEN as u64))
        .map_err(|_| KernelError::NoMemory)?;
    let mut target = Vec::new();
    target
        .try_reserve_exact(size)
        .map_err(|_| KernelError::NoMemory)?;
    target.resize(size, 0);
    let read = lower.read(0, &mut target)?;
    target.truncate(read);
    String::from_utf8(target).map_err(|_| KernelError::InvalidArgument)
}

/// Copia los datos inferiores al inodo superior en bloques.
fn copy_data(lower: &InodeRef, upper: &InodeRef) -> KernelResult<()> {
    let mut offset = 0u64;
    let mut buffer = [0u8; COPY_CHUNK];
    loop {
        let read = lower.read(offset, &mut buffer)?;
        if read == 0 {
            return Ok(());
        }
        let mut written = 0;
        while written < read {
            let count = upper.write(offset + written as u64, &buffer[written..read])?;
            if count == 0 {
                return Err(KernelError::Io);
            }
            written += count;
        }
        offset += read as u64;
    }
}
