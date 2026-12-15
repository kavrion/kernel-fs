//! devtmpfs with fixed character nodes and dynamically registered block nodes.
//!
//! Every [`DevFs::mount`] builds a fresh tree with the usual character nodes
//! plus the PTY entry points:
//!
//! | Node | Read | Write |
//! |---|---|---|
//! | `null` | EOF (`0`) | discards, returns `len` |
//! | `zero` | fills with zeros | discards, returns `len` |
//! | `full` | fills with zeros | `ENOSPC` |
//! | `random`, `urandom` | xorshift64* bytes | discards, returns `len` |
//! | `console`, `tty`, `ttyS0`, `tty1` | console callback | console callback |
//! | `ptmx` | `ENXIO` (opened through the descriptor layer) | `ENXIO` |
//! | `pts/` | directory; slaves are resolved by the descriptor layer | - |
//!
//! The `ttyS0` and `tty1` aliases exist so systemd/getty can open the serial
//! console by its usual name: both use the same callbacks, mode `0o600` and
//! termios state as `console`/`tty`.
//!
//! Los dispositivos de bloque viven en un registro global
//! ([`register_block_device`]) independiente del montaje: registrarlos antes o
//! después de montar `/dev` publica el mismo nodo `S_IFBLK`, y
//! [`unregister_block_device`] lo retira. Los nombres no pueden colisionar con
//! los nodos de caracteres fijos. Las lecturas de bloque deben estar alineadas
//! a 512 bytes y se reenvían a [`crate::block::BlockDevice`]; las escrituras y
//! el truncado fallan con `EROFS` (o `EOPNOTSUPP` si el registro es escribible).
//! Todavía no existe un modelo de eventos hotplug.
//!
//! Los dispositivos de caracteres dinámicos viven en
//! [`crate::char`] y se publican con [`register_char_device`]. Aceptan nombres
//! anidados (`dri/card0`): los directorios intermedios aparecen en el árbol
//! montado y desaparecen al retirar el último nodo, de modo que
//! `/dev/dri/card0` sólo existe mientras el driver DRM lo registra. Los nodos
//! dinámicos usan permisos `0o600` (sólo root) y exponen su
//! [`crate::char::CharDevice`] mediante [`crate::vfs::Inode::char_device`],
//! que la capa de descriptores usa para `read`, `write`, `ioctl`, `poll` y
//! `mmap`.
//!
//! The two random nodes are **not** a CSPRNG; they only provide non-repeating
//! boot-time data. Console and tty delegate to function pointers installed by
//! the kernel through [`set_console_io`]; without them both operations fail
//! with `ENXIO`. Reads may block until the first byte because the kernel
//! callback wraps the polling UART read. `ptmx` and the dynamic `pts/N` opens
//! are intercepted by the kernel before the VFS, so this driver only exposes
//! their metadata.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::cpu;
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::block::{BlockDevice, SECTOR_SIZE};
use crate::char::{self, CharDevice, CharDeviceEntry};
use crate::mount::MountFlags;
use crate::vfs::{
    DirEntry, FileSystem, FileType, Inode, InodeRef, S_IFBLK, S_IFCHR, S_IFDIR, S_IFMT,
};

/// Inode number of the devtmpfs root.
const ROOT_INO: u64 = 1;
/// First inode number handed out to a device node.
const FIRST_NODE_INO: u64 = 2;
/// Permissions of the regular character devices.
const DEVICE_PERMISSIONS: u32 = 0o666;
/// Permissions of `console` and the terminal aliases.
const CONSOLE_PERMISSIONS: u32 = 0o600;
/// Linux major/minor numbers of the fixed character nodes.
const CONSOLE_MAJOR: u32 = 5;
const CONSOLE_MINOR: u32 = 1;
const TTY_MAJOR: u32 = 5;
const TTY_MINOR: u32 = 0;
const PTMX_MAJOR: u32 = 5;
const PTMX_MINOR: u32 = 2;
const SERIAL_MAJOR: u32 = 4;
const SERIAL_MINOR: u32 = 64;
const VT_MAJOR: u32 = 4;
const VT_MINOR: u32 = 1;
const MEM_MAJOR: u32 = 1;
const NULL_MINOR: u32 = 3;
const ZERO_MINOR: u32 = 5;
const FULL_MINOR: u32 = 7;
const RANDOM_MINOR: u32 = 8;
const URANDOM_MINOR: u32 = 9;
/// Synthetic major number reported for registered block devices.
const BLOCK_MAJOR: u32 = 253;
/// Permissions of dynamically registered block devices.
const BLOCK_PERMISSIONS: u32 = 0o660;
/// Permissions of dynamically registered character devices (root only).
const CHAR_PERMISSIONS: u32 = 0o600;
/// First inode number handed out to a block device.
///
/// Static nodes use `2..=10`, so starting at 256 leaves room for future fixed
/// entries while keeping the values stable for a registration.
const FIRST_BLOCK_INO: u64 = 256;
/// Maximum accepted block-device name length (`NAME_MAX`).
const MAX_BLOCK_NAME_LEN: usize = 255;
/// Seed used when `rdtsc` and the inode number both yield zero (host tests).
const FALLBACK_SEED: u64 = 0x9e37_79b9_7f4a_7c15;
/// Multiplier of the xorshift64* output function.
const XORSHIFT_MULTIPLIER: u64 = 0x2545_f491_4f6c_dd1d;

/// Console write callback: sends bytes to the kernel console.
pub type ConsoleWrite = fn(&[u8]);
/// Console read callback: blocks until at least one byte and returns the count.
pub type ConsoleRead = fn(&mut [u8]) -> usize;

#[derive(Clone, Copy)]
struct ConsoleIo {
    write: ConsoleWrite,
    read: ConsoleRead,
}

static CONSOLE_IO: SpinLock<Option<ConsoleIo>> = SpinLock::new(None);

/// Mutable metadata shared by devtmpfs nodes.
///
/// `set_mode` preserves the file-type bits of the node (`S_IFCHR`, `S_IFBLK`
/// or `S_IFDIR`) and replaces the permission bits; `set_owner` stores the
/// owner IDs. Atomics keep metadata reads lock-free so `stat` never takes a
/// global devtmpfs lock.
struct DeviceMeta {
    mode: AtomicU32,
    uid: AtomicU32,
    gid: AtomicU32,
}

impl DeviceMeta {
    fn new(mode: Mode) -> Self {
        Self {
            mode: AtomicU32::new(mode.get()),
            uid: AtomicU32::new(0),
            gid: AtomicU32::new(0),
        }
    }

    fn mode(&self) -> Mode {
        Mode::new(self.mode.load(Ordering::Relaxed))
    }

    fn uid(&self) -> u32 {
        self.uid.load(Ordering::Relaxed)
    }

    fn gid(&self) -> u32 {
        self.gid.load(Ordering::Relaxed)
    }

    fn set_mode(&self, mode: Mode) {
        let current = self.mode.load(Ordering::Relaxed);
        let updated = (current & S_IFMT) | (mode.get() & 0o7777);
        self.mode.store(updated, Ordering::Relaxed);
    }

    fn set_owner(&self, uid: u32, gid: u32) {
        self.uid.store(uid, Ordering::Relaxed);
        self.gid.store(gid, Ordering::Relaxed);
    }
}

/// Install the console callbacks used by `console` and `tty`.
///
/// The kernel calls this once during VFS setup. A second call returns
/// [`KernelError::AlreadyExists`]; the caller may log the failure and keep
/// booting, since the nodes then answer `ENXIO`.
pub fn set_console_io(write: ConsoleWrite, read: ConsoleRead) -> KernelResult<()> {
    let mut slot = CONSOLE_IO.lock();
    if slot.is_some() {
        return Err(KernelError::AlreadyExists);
    }
    *slot = Some(ConsoleIo { write, read });
    Ok(())
}

/// Un dispositivo de bloque registrado.
#[derive(Clone)]
struct BlockEntry {
    ino: Ino,
    meta: Arc<DeviceMeta>,
    device: Arc<dyn BlockDevice>,
    size_bytes: u64,
    read_only: bool,
}

/// Registro global de dispositivos de bloque indexado por el nombre en `/dev`.
static BLOCK_DEVICES: SpinLock<BTreeMap<String, BlockEntry>> = SpinLock::new(BTreeMap::new());
/// Origen de números de inodo estables para los nodos de bloque.
static NEXT_BLOCK_INO: AtomicU64 = AtomicU64::new(FIRST_BLOCK_INO);
/// Metadata of dynamic character nodes keyed by their path relative to `/dev`.
static CHAR_META: SpinLock<BTreeMap<String, Arc<DeviceMeta>>> = SpinLock::new(BTreeMap::new());
/// Metadata of dynamic character directories keyed by their prefix under `/dev`.
static CHAR_DIR_META: SpinLock<BTreeMap<String, Arc<DeviceMeta>>> = SpinLock::new(BTreeMap::new());

/// Metadata of the dynamic character node registered as `name`.
fn char_metadata(name: &str) -> Arc<DeviceMeta> {
    let mut map = CHAR_META.lock();
    if let Some(meta) = map.get(name) {
        return Arc::clone(meta);
    }
    let meta = Arc::new(DeviceMeta::new(Mode::new(S_IFCHR | CHAR_PERMISSIONS)));
    map.insert(String::from(name), Arc::clone(&meta));
    meta
}

/// Metadata of the dynamic character directory `prefix`.
fn char_dir_metadata(prefix: &str) -> Arc<DeviceMeta> {
    let mut map = CHAR_DIR_META.lock();
    if let Some(meta) = map.get(prefix) {
        return Arc::clone(meta);
    }
    let meta = Arc::new(DeviceMeta::new(Mode::new(S_IFDIR | 0o755)));
    map.insert(String::from(prefix), Arc::clone(&meta));
    meta
}

/// Registra `device` como `/dev/<name>`.
///
/// El nodo es visible desde cualquier montaje de [`DevFs`], incluidos los
/// creados antes de esta llamada. `size_bytes` se publica en `stat` y acota
/// las lecturas cuando no es cero; `read_only` elige `EROFS` (`true`) o
/// `EOPNOTSUPP` (`false`) para las escrituras. Un nombre inválido devuelve
/// [`KernelError::InvalidArgument`] y un duplicado o un nombre de nodo de
/// caracteres fijo devuelve [`KernelError::AlreadyExists`].
pub fn register_block_device(
    name: &str,
    device: Arc<dyn BlockDevice>,
    size_bytes: u64,
    read_only: bool,
) -> KernelResult<()> {
    if !valid_block_name(name) {
        return Err(KernelError::InvalidArgument);
    }
    if fixed_node_name(name) || char::has_name(name) {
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
/// normales usan [`unregister_block_device`]. Un [`DevFs`] montado deja de
/// exponer los nodos retirados de inmediato porque las búsquedas consultan el
/// registro vivo.
pub fn reset_block_devices() {
    let mut registry = BLOCK_DEVICES.lock();
    registry.clear();
    NEXT_BLOCK_INO.store(FIRST_BLOCK_INO, Ordering::Relaxed);
}

/// Publica `device` como `/dev/<name>`.
///
/// A diferencia de los nodos de bloque, `name` puede anidarse
/// (`dri/card0`): los directorios intermedios se crean al registrar y se
/// retiran al desaparecer el último hijo. El nodo se resuelve desde el
/// registro vivo, así que los montajes de [`DevFs`] anteriores a la llamada
/// también lo ven. Los nodos dinámicos son de caracteres con permisos
/// `0o600` (sólo root). Un nombre inválido devuelve
/// [`KernelError::InvalidArgument`]; un duplicado, una colisión con un nodo
/// fijo (`null`, `pts`, ...) o con un nombre de bloque devuelve
/// [`KernelError::AlreadyExists`].
pub fn register_char_device(
    name: &str,
    major: u32,
    minor: u32,
    device: Arc<dyn CharDevice>,
) -> KernelResult<()> {
    if let Some(first) = name.split('/').next()
        && fixed_node_name(first)
    {
        return Err(KernelError::AlreadyExists);
    }
    if block_device_exists(name) {
        return Err(KernelError::AlreadyExists);
    }
    char::register(name, major, minor, device)
}

/// Retira el nodo de caracteres registrado como `name`.
pub fn unregister_char_device(name: &str) -> KernelResult<()> {
    char::unregister(name)?;
    CHAR_META.lock().remove(name);
    let mut dirs = CHAR_DIR_META.lock();
    dirs.retain(|prefix, _| char::directory(prefix).is_some());
    Ok(())
}

/// Busca un nodo de caracteres registrado por su ruta relativa a `/dev`.
///
/// Un nombre ausente devuelve [`KernelError::NotFound`].
pub fn char_device(name: &str) -> KernelResult<Arc<dyn CharDevice>> {
    char::device(name)
}

/// Nombres de todos los nodos de caracteres dinámicos, ordenados.
pub fn char_device_names() -> Vec<String> {
    char::names()
}

/// Vacía el registro de caracteres dinámicos.
///
/// Pensado para tests host; un [`DevFs`] montado deja de exponer los nodos de
/// inmediato porque las búsquedas consultan el registro vivo.
pub fn reset_char_devices() {
    char::reset();
    CHAR_META.lock().clear();
    CHAR_DIR_META.lock().clear();
}

/// Verdadero si `name` ya pertenece al registro de bloque.
fn block_device_exists(name: &str) -> bool {
    BLOCK_DEVICES.lock().contains_key(name)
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

/// Verdadero si `name` ya lo usa un nodo fijo (incluido `pts`).
fn fixed_node_name(name: &str) -> bool {
    name == "pts" || name == "shm" || NODES.iter().any(|(fixed, _, _)| *fixed == name)
}

/// Linux `major:minor` pair of a fixed character node.
///
/// Returns `None` for names that are not part of the static tree (`pts` is a
/// directory). procfs uses the pair for `/proc/devices` and sysfs for the
/// `dev`/`uevent` attributes.
pub fn fixed_device_numbers(name: &str) -> Option<(u32, u32)> {
    match name {
        "console" => Some((CONSOLE_MAJOR, CONSOLE_MINOR)),
        "full" => Some((MEM_MAJOR, FULL_MINOR)),
        "null" => Some((MEM_MAJOR, NULL_MINOR)),
        "ptmx" => Some((PTMX_MAJOR, PTMX_MINOR)),
        "random" => Some((MEM_MAJOR, RANDOM_MINOR)),
        "tty" => Some((TTY_MAJOR, TTY_MINOR)),
        "tty1" => Some((VT_MAJOR, VT_MINOR)),
        "ttyS0" => Some((SERIAL_MAJOR, SERIAL_MINOR)),
        "urandom" => Some((MEM_MAJOR, URANDOM_MINOR)),
        "zero" => Some((MEM_MAJOR, ZERO_MINOR)),
        _ => None,
    }
}

/// Fixed and dynamic character nodes with their `major:minor` numbers.
///
/// The list is sorted by name and is what `/proc/devices` reports.
pub fn char_device_numbers() -> Vec<(String, u32, u32)> {
    let mut entries = Vec::new();
    for (name, _, _) in NODES {
        if let Some((major, minor)) = fixed_device_numbers(name) {
            entries.push((String::from(name), major, minor));
        }
    }
    for name in char::names() {
        if let Some(entry) = char::entry(&name) {
            entries.push((name, entry.major, entry.minor));
        }
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    entries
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
        // `read_sectors` admite dispositivos cuyo bloque lógico supera un
        // sector de 512 bytes y reenvía la E/S a `read_blocks`.
        crate::block::read_sectors(self.device.as_ref(), offset / SECTOR_SIZE, buffer)?;
        Ok(buffer.len())
    }

    fn write(&self, _offset: u64, _data: &[u8]) -> KernelResult<usize> {
        if self.read_only {
            Err(KernelError::Abi(Errno::EROFS))
        } else {
            Err(KernelError::Abi(Errno::EOPNOTSUPP))
        }
    }

    fn truncate(&self, _size: u64) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }
}

/// Nodo de caracteres publicado por el registro dinámico.
struct CharInode {
    entry: CharDeviceEntry,
    meta: Arc<DeviceMeta>,
}

impl CharInode {
    fn new(entry: CharDeviceEntry, meta: Arc<DeviceMeta>) -> Self {
        Self { entry, meta }
    }
}

impl Inode for CharInode {
    fn ino(&self) -> Ino {
        self.entry.ino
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
        0
    }

    fn file_type(&self) -> FileType {
        FileType::CharDevice
    }

    fn read(&self, offset: u64, buffer: &mut [u8]) -> KernelResult<usize> {
        self.entry.device.read(offset, buffer)
    }

    fn write(&self, offset: u64, data: &[u8]) -> KernelResult<usize> {
        self.entry.device.write(offset, data)
    }

    fn char_device(&self) -> Option<Arc<dyn CharDevice>> {
        Some(Arc::clone(&self.entry.device))
    }
}

/// Fixed node table: name, kind and POSIX permissions.
const NODES: [(&str, DevKind, u32); 10] = [
    ("console", DevKind::Console, CONSOLE_PERMISSIONS),
    ("full", DevKind::Full, DEVICE_PERMISSIONS),
    ("null", DevKind::Null, DEVICE_PERMISSIONS),
    ("ptmx", DevKind::Ptmx, DEVICE_PERMISSIONS),
    ("random", DevKind::Random, DEVICE_PERMISSIONS),
    ("tty", DevKind::Console, CONSOLE_PERMISSIONS),
    ("tty1", DevKind::Console, CONSOLE_PERMISSIONS),
    ("ttyS0", DevKind::Console, CONSOLE_PERMISSIONS),
    ("urandom", DevKind::Random, DEVICE_PERMISSIONS),
    ("zero", DevKind::Zero, DEVICE_PERMISSIONS),
];

/// Behavior of one device node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DevKind {
    Null,
    Zero,
    Full,
    Random,
    Console,
    /// `/dev/ptmx`; real opens are intercepted by the descriptor layer.
    Ptmx,
}

/// One character device inode.
struct DevInode {
    ino: Ino,
    meta: DeviceMeta,
    kind: DevKind,
    state: AtomicU64,
}

impl DevInode {
    fn new(ino: Ino, kind: DevKind, permissions: u32) -> Self {
        let seed = cpu::rdtsc() ^ ino.get();
        let seed = if seed == 0 { FALLBACK_SEED } else { seed };
        Self {
            ino,
            meta: DeviceMeta::new(Mode::new(S_IFCHR | permissions)),
            kind,
            state: AtomicU64::new(seed),
        }
    }

    /// Next xorshift64* output. The state is never zero for these nodes, and
    /// xorshift maps a non-zero state to a non-zero state.
    fn next_random(&self) -> u64 {
        let mut value = self.state.load(Ordering::Relaxed);
        value ^= value >> 12;
        value ^= value << 25;
        value ^= value >> 27;
        self.state.store(value, Ordering::Relaxed);
        value.wrapping_mul(XORSHIFT_MULTIPLIER)
    }

    fn fill_random(&self, buffer: &mut [u8]) {
        for chunk in buffer.chunks_mut(core::mem::size_of::<u64>()) {
            let bytes = self.next_random().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }

    fn read_console(buffer: &mut [u8]) -> KernelResult<usize> {
        // Copy the callbacks out and drop the lock before invoking them: the
        // read callback may block waiting for UART input.
        let io = *CONSOLE_IO.lock();
        match io {
            Some(io) => Ok((io.read)(buffer)),
            None => Err(KernelError::Abi(Errno::ENXIO)),
        }
    }

    fn write_console(data: &[u8]) -> KernelResult<usize> {
        let io = *CONSOLE_IO.lock();
        match io {
            Some(io) => {
                (io.write)(data);
                Ok(data.len())
            }
            None => Err(KernelError::Abi(Errno::ENXIO)),
        }
    }
}

impl Inode for DevInode {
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
        0
    }

    fn file_type(&self) -> FileType {
        FileType::CharDevice
    }

    fn read(&self, _offset: u64, buffer: &mut [u8]) -> KernelResult<usize> {
        match self.kind {
            DevKind::Null => Ok(0),
            DevKind::Zero | DevKind::Full => {
                buffer.fill(0);
                Ok(buffer.len())
            }
            DevKind::Random => {
                self.fill_random(buffer);
                Ok(buffer.len())
            }
            DevKind::Console => Self::read_console(buffer),
            DevKind::Ptmx => Err(KernelError::Abi(Errno::ENXIO)),
        }
    }

    fn write(&self, _offset: u64, data: &[u8]) -> KernelResult<usize> {
        match self.kind {
            DevKind::Full => Err(KernelError::Abi(Errno::ENOSPC)),
            DevKind::Console => Self::write_console(data),
            DevKind::Null | DevKind::Zero | DevKind::Random => Ok(data.len()),
            DevKind::Ptmx => Err(KernelError::Abi(Errno::ENXIO)),
        }
    }
}

/// Directorio de solo lectura del árbol devtmpfs.
///
/// `children` contiene los nodos fijos; los nodos de bloque y de caracteres
/// dinámicos se resuelven desde sus registros vivos, así que un registro
/// posterior al montaje es visible de inmediato. `prefix` es la ruta relativa
/// del directorio dentro del registro de caracteres (`""` para la raíz,
/// `dri` para `/dev/dri`).
struct DevDirectory {
    ino: Ino,
    meta: Arc<DeviceMeta>,
    children: BTreeMap<String, InodeRef>,
    prefix: String,
}

impl DevDirectory {
    /// Full registry name of a child component.
    fn char_name(&self, name: &str) -> String {
        let mut full = String::from(self.prefix.as_str());
        if !full.is_empty() {
            full.push('/');
        }
        full.push_str(name);
        full
    }

    /// Parent inode reported by `..`.
    fn parent_ino(&self) -> Ino {
        if self.prefix.is_empty() {
            return self.ino;
        }
        match self.prefix.rfind('/') {
            Some(offset) => char::directory(&self.prefix[..offset]).unwrap_or(Ino::new(ROOT_INO)),
            None => Ino::new(ROOT_INO),
        }
    }
}

impl Inode for DevDirectory {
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
        0
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        if name.is_empty() || name == "." || name == ".." {
            return Err(KernelError::InvalidArgument);
        }
        if let Some(node) = self.children.get(name) {
            return Ok(Arc::clone(node));
        }
        let full = self.char_name(name);
        if let Some(entry) = char::entry(&full) {
            let meta = char_metadata(&full);
            return Ok(Arc::new(CharInode::new(entry, meta)) as InodeRef);
        }
        if let Some(ino) = char::directory(&full) {
            let meta = char_dir_metadata(&full);
            return Ok(Arc::new(DevDirectory {
                ino,
                meta,
                children: BTreeMap::new(),
                prefix: full,
            }) as InodeRef);
        }
        if self.prefix.is_empty() {
            let entry = BLOCK_DEVICES.lock().get(name).cloned();
            return entry
                .map(|entry| Arc::new(BlockInode::new(entry)) as InodeRef)
                .ok_or(KernelError::NotFound);
        }
        Err(KernelError::NotFound)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        let mut entries = Vec::with_capacity(self.children.len() + 2);
        entries.push(DirEntry::new(String::from("."), self.ino, FileType::Dir));
        entries.push(DirEntry::new(
            String::from(".."),
            self.parent_ino(),
            FileType::Dir,
        ));
        for (name, node) in &self.children {
            entries.push(DirEntry::new(name.clone(), node.ino(), node.file_type()));
        }
        for entry in char::dir_entries(self.prefix.as_str()) {
            let file_type = entry.file_type();
            entries.push(DirEntry::new(entry.name, entry.ino, file_type));
        }
        if self.prefix.is_empty() {
            for (name, entry) in BLOCK_DEVICES.lock().iter() {
                entries.push(DirEntry::new(
                    name.clone(),
                    entry.ino,
                    FileType::BlockDevice,
                ));
            }
        }
        Ok(entries)
    }
}

/// Static devtmpfs driver.
#[derive(Clone, Copy, Debug, Default)]
pub struct DevFs;

impl DevFs {
    pub const fn new() -> Self {
        Self
    }

    /// Materialize the fixed node tree.
    fn build_tree() -> InodeRef {
        let mut children = BTreeMap::new();
        for (index, (name, kind, permissions)) in NODES.iter().enumerate() {
            let ino = Ino::new(FIRST_NODE_INO + index as u64);
            children.insert(
                String::from(*name),
                Arc::new(DevInode::new(ino, *kind, *permissions)) as InodeRef,
            );
        }
        // `/dev/pts` is an empty static directory: the descriptor layer resolves
        // `/dev/pts/N` before walking the VFS, so no dynamic nodes are needed.
        let pts_ino = Ino::new(FIRST_NODE_INO + NODES.len() as u64);
        children.insert(
            String::from("pts"),
            Arc::new(DevDirectory {
                ino: pts_ino,
                meta: Arc::new(DeviceMeta::new(Mode::new(S_IFDIR | 0o755))),
                children: BTreeMap::new(),
                prefix: String::from("pts"),
            }) as InodeRef,
        );
        // `/dev/shm` is a mount point for the tmpfs that the boot script
        // mounts after devtmpfs; devtmpfs is read-only for mkdir.
        let shm_ino = Ino::new(FIRST_NODE_INO + NODES.len() as u64 + 1);
        children.insert(
            String::from("shm"),
            Arc::new(DevDirectory {
                ino: shm_ino,
                meta: Arc::new(DeviceMeta::new(Mode::new(S_IFDIR | 0o1777))),
                children: BTreeMap::new(),
                prefix: String::from("shm"),
            }) as InodeRef,
        );
        Arc::new(DevDirectory {
            ino: Ino::new(ROOT_INO),
            meta: Arc::new(DeviceMeta::new(Mode::new(S_IFDIR | 0o755))),
            children,
            prefix: String::new(),
        })
    }
}

impl FileSystem for DevFs {
    fn name(&self) -> &'static str {
        "devtmpfs"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Ok(Self::build_tree())
    }
}

#[cfg(test)]
mod tests;
