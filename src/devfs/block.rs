//! Dynamic block-device registry and block inodes of devtmpfs.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::block::{BlockDevice, SECTOR_SIZE};
use crate::vfs::{FileType, Inode, InodeRef, S_IFBLK};

use super::{
    BLOCK_MAJOR, BLOCK_PERMISSIONS, DeviceMeta, FIRST_BLOCK_INO, MAX_BLOCK_NAME_LEN, links, nodes,
};

/// One registered block device.
#[derive(Clone)]
struct BlockEntry {
    ino: Ino,
    meta: Arc<DeviceMeta>,
    device: Arc<dyn BlockDevice>,
    size_bytes: u64,
    read_only: bool,
}

/// Global block-device registry indexed by the name inside `/dev`.
static BLOCK_DEVICES: SpinLock<BTreeMap<String, BlockEntry>> = SpinLock::new(BTreeMap::new());
/// Stable inode source for block-device nodes.
static NEXT_BLOCK_INO: AtomicU64 = AtomicU64::new(FIRST_BLOCK_INO);

/// Registra `device` como `/dev/<name>`.
///
/// El nodo es visible desde cualquier montaje de [`crate::DevFs`], incluidos
/// los creados antes de esta llamada. `size_bytes` se publica en `stat` y
/// acota las lecturas cuando no es cero; `read_only` elige `EROFS` (`true`) o
/// `EOPNOTSUPP` (`false`) para las escrituras. Un nombre inválido devuelve
/// [`KernelError::InvalidArgument`] y un duplicado, un nombre de nodo fijo o
/// una colisión con un nodo de caracteres o un symlink devuelve
/// [`KernelError::AlreadyExists`].
pub fn register_block_device(
    name: &str,
    device: Arc<dyn BlockDevice>,
    size_bytes: u64,
    read_only: bool,
) -> KernelResult<()> {
    if !valid_block_name(name) {
        return Err(KernelError::InvalidArgument);
    }
    if nodes::fixed_node_name(name) || crate::char::has_name(name) {
        return Err(KernelError::AlreadyExists);
    }
    if links::conflicts_with_registration(name) {
        return Err(KernelError::AlreadyExists);
    }
    let mut registry = BLOCK_DEVICES.lock();
    if registry.contains_key(name) {
        return Err(KernelError::AlreadyExists);
    }
    let ino = Ino::new(NEXT_BLOCK_INO.fetch_add(1, Ordering::Relaxed));
    registry.insert(
        String::from(name),
        BlockEntry {
            ino,
            meta: Arc::new(DeviceMeta::new(Mode::new(S_IFBLK | BLOCK_PERMISSIONS))),
            device,
            size_bytes,
            read_only,
        },
    );
    Ok(())
}

/// Retira el dispositivo de bloque registrado como `name`.
///
/// Un nombre inexistente devuelve [`KernelError::NotFound`].
pub fn unregister_block_device(name: &str) -> KernelResult<()> {
    let mut registry = BLOCK_DEVICES.lock();
    registry
        .remove(name)
        .map(|_| ())
        .ok_or(KernelError::NotFound)
}

/// Busca un dispositivo de bloque registrado por su nombre en `/dev`.
///
/// El llamador recibe su propio `Arc`, de modo que la E/S de bloque nunca se
/// ejecuta con el candado del registro tomado. Un nombre ausente devuelve
/// [`KernelError::NotFound`].
pub fn block_device(name: &str) -> KernelResult<Arc<dyn BlockDevice>> {
    let registry = BLOCK_DEVICES.lock();
    registry
        .get(name)
        .map(|entry| Arc::clone(&entry.device))
        .ok_or(KernelError::NotFound)
}

/// Nombres de todos los dispositivos de bloque registrados, ordenados.
pub fn block_device_names() -> Vec<String> {
    BLOCK_DEVICES.lock().keys().cloned().collect()
}

/// Vacía el registro y reinicia su contador de inodos.
///
/// Pensado para tests host y limpieza tardía del arranque; los llamadores
/// normales usan [`unregister_block_device`]. Un [`crate::DevFs`] montado deja
/// de exponer los nodos retirados de inmediato porque las búsquedas consultan
/// el registro vivo.
pub fn reset_block_devices() {
    let mut registry = BLOCK_DEVICES.lock();
    registry.clear();
    NEXT_BLOCK_INO.store(FIRST_BLOCK_INO, Ordering::Relaxed);
}

/// Synthetic `major:minor` pair and size of a registered block device.
///
/// The minor is the position of the name in the registry, which keeps
/// `/proc/devices` and `/proc/partitions` coherent inside one boot. The pair
/// is `None` when the name is not registered.
pub fn block_device_numbers(name: &str) -> Option<(u32, u32)> {
    let registry = BLOCK_DEVICES.lock();
    registry
        .keys()
        .position(|key| key == name)
        .and_then(|index| u32::try_from(index).ok())
        .map(|minor| (BLOCK_MAJOR, minor))
}

/// Declared size in bytes of a registered block device.
pub fn block_device_size(name: &str) -> Option<u64> {
    BLOCK_DEVICES.lock().get(name).map(|entry| entry.size_bytes)
}

/// True if `name` belongs to the block registry.
pub(super) fn exists(name: &str) -> bool {
    BLOCK_DEVICES.lock().contains_key(name)
}

/// True if registering a dynamic character path `name` would collide with a
/// block device, either exact or as a parent component (`vda` vs `vda/x`).
pub(super) fn conflicts_with(name: &str) -> bool {
    let registry = BLOCK_DEVICES.lock();
    if registry.contains_key(name) {
        return true;
    }
    let first = name.split('/').next().unwrap_or(name);
    registry.contains_key(first)
}

/// Clone the inode for the block device registered as `name`.
pub(super) fn lookup(name: &str) -> Option<InodeRef> {
    let entry = BLOCK_DEVICES.lock().get(name).cloned()?;
    Some(Arc::new(BlockInode::new(entry)) as InodeRef)
}

/// Immediate block-device entries for `readdir`, sorted by name.
pub(super) fn dir_entries() -> Vec<(String, Ino)> {
    BLOCK_DEVICES
        .lock()
        .iter()
        .map(|(name, entry)| (name.clone(), entry.ino))
        .collect()
}

/// Valida un nombre de dispositivo: no vacío, un solo componente y acotado.
fn valid_block_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_BLOCK_NAME_LEN
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\0')
}

/// Inodo de un dispositivo de bloque respaldado por la entrada del registro.
struct BlockInode {
    ino: Ino,
    meta: Arc<DeviceMeta>,
    device: Arc<dyn BlockDevice>,
    size_bytes: u64,
    read_only: bool,
}

impl BlockInode {
    fn new(entry: BlockEntry) -> Self {
        Self {
            ino: entry.ino,
            meta: entry.meta,
            device: entry.device,
            size_bytes: entry.size_bytes,
            read_only: entry.read_only,
        }
    }
}

impl Inode for BlockInode {
    fn ino(&self) -> Ino {
        self.ino
    }

    fn mode(&self) -> Mode {
        self.meta.mode()
    }

    fn uid(&self) -> u32 {
        self.meta.uid()
    }

    fn gid(&self) -> u32 {
        self.meta.gid()
    }

    fn set_mode(&self, mode: Mode) -> KernelResult<()> {
        self.meta.set_mode(mode);
        Ok(())
    }

    fn set_owner(&self, uid: u32, gid: u32) -> KernelResult<()> {
        self.meta.set_owner(uid, gid);
        Ok(())
    }

    fn size(&self) -> u64 {
        self.size_bytes
    }

    fn file_type(&self) -> FileType {
        FileType::BlockDevice
    }

    fn block_device(&self) -> Option<Arc<dyn BlockDevice>> {
        Some(Arc::clone(&self.device))
    }

    fn read(&self, offset: u64, buffer: &mut [u8]) -> KernelResult<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let length = buffer.len() as u64;
        if !offset.is_multiple_of(SECTOR_SIZE) || !length.is_multiple_of(SECTOR_SIZE) {
            return Err(KernelError::InvalidArgument);
        }
        let end = offset
            .checked_add(length)
            .ok_or(KernelError::InvalidArgument)?;
        if self.size_bytes != 0 && end > self.size_bytes {
            return Err(KernelError::InvalidArgument);
        }
        // `read_sectors` supports devices whose logical block exceeds 512
        // bytes and forwards the I/O to `read_blocks`.
        crate::block::read_sectors(self.device.as_ref(), offset / SECTOR_SIZE, buffer)?;
        Ok(buffer.len())
    }

    fn write(&self, offset: u64, data: &[u8]) -> KernelResult<usize> {
        if self.read_only || !self.device.is_writable() {
            return Err(KernelError::Abi(Errno::EROFS));
        }
        if data.is_empty() {
            return Ok(0);
        }
        let length = data.len() as u64;
        if !offset.is_multiple_of(SECTOR_SIZE) || !length.is_multiple_of(SECTOR_SIZE) {
            return Err(KernelError::InvalidArgument);
        }
        let end = offset
            .checked_add(length)
            .ok_or(KernelError::InvalidArgument)?;
        if self.size_bytes != 0 && end > self.size_bytes {
            return Err(KernelError::InvalidArgument);
        }
        crate::block::write_sectors(self.device.as_ref(), offset / SECTOR_SIZE, data)?;
        Ok(data.len())
    }

    fn sync(&self) -> KernelResult<()> {
        self.device.flush()
    }

    fn truncate(&self, _size: u64) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }
}
