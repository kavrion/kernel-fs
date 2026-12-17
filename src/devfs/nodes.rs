//! Character nodes, static directories and directory lookup of devtmpfs.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::cpu;
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::char::{self, CharDevice, CharDeviceEntry};
use crate::path;
use crate::vfs::{DirEntry, FileType, Inode, InodeRef, S_IFCHR, S_IFDIR};

use super::{
    CHAR_PERMISSIONS, CONSOLE_IO, CONSOLE_MAJOR, CONSOLE_MINOR, CONSOLE_PERMISSIONS,
    DEVICE_PERMISSIONS, DevFs, DeviceMeta, FALLBACK_SEED, FIRST_NODE_INO, FULL_MINOR, MEM_MAJOR,
    NULL_MINOR, PTMX_MAJOR, PTMX_MINOR, RANDOM_MINOR, ROOT_INO, SERIAL_MAJOR, SERIAL_MINOR,
    TTY_MAJOR, TTY_MINOR, URANDOM_MINOR, VT_MAJOR, VT_MINOR, XORSHIFT_MULTIPLIER, ZERO_MINOR,
    block, links,
};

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

/// Publica `device` como `/dev/<name>`.
///
/// A diferencia de los nodos de bloque, `name` puede anidarse
/// (`dri/card0`): los directorios intermedios se crean al registrar y se
/// retiran al desaparecer el último hijo. El nodo se resuelve desde el
/// registro vivo, así que los montajes de [`crate::DevFs`] anteriores a la
/// llamada también lo ven. Los nodos dinámicos son de caracteres con permisos
/// `0o600` (sólo root). Un nombre inválido devuelve
/// [`KernelError::InvalidArgument`]; un duplicado, una colisión con un nodo
/// fijo (`null`, `pts`, ...), con un nombre de bloque o con un symlink
/// devuelve [`KernelError::AlreadyExists`].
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
    if block::conflicts_with(name) || links::conflicts_with_registration(name) {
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
    drop(dirs);
    links::prune_dead_parents();
    Ok(())
}

impl DevFs {
    /// Linux major number of `/dev/tpm0`.
    pub const TPM_MAJOR: u32 = 10;
    /// Linux minor number of `/dev/tpm0`.
    pub const TPM_MINOR: u32 = 224;
    /// Device name of the TPM 2.0 command node under `/dev`.
    pub const TPM_DEVICE_NAME: &'static str = "tpm0";

    /// Publish `/dev/tpm0` (`10:224`) as a dynamic character device.
    ///
    /// The node is created only when the kernel TPM driver calls this after a
    /// successful probe; without that call `/dev/tpm0` stays absent. The
    /// kernel supplies the [`CharDevice`] implementation for TPM2 command I/O.
    pub fn register_tpm_device(device: Arc<dyn CharDevice>) -> KernelResult<()> {
        register_char_device(
            Self::TPM_DEVICE_NAME,
            Self::TPM_MAJOR,
            Self::TPM_MINOR,
            device,
        )
    }

    /// Remove `/dev/tpm0`; returns [`KernelError::NotFound`] when it is absent.
    pub fn unregister_tpm_device() -> KernelResult<()> {
        unregister_char_device(Self::TPM_DEVICE_NAME)
    }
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
/// Pensado para tests host; un [`crate::DevFs`] montado deja de exponer los
/// nodos de inmediato porque las búsquedas consultan el registro vivo. Los
/// symlinks bajo directorios dinámicos desaparecen con ellos.
pub fn reset_char_devices() {
    char::reset();
    CHAR_META.lock().clear();
    CHAR_DIR_META.lock().clear();
    links::prune_dead_parents();
}

/// Verdadero si `name` ya lo usa un nodo fijo (incluido `pts`).
pub(super) fn fixed_node_name(name: &str) -> bool {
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
        "tty0" => Some((VT_MAJOR, 0)),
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

/// Fixed node table: name, kind and POSIX permissions.
const NODES: [(&str, DevKind, u32); 11] = [
    ("console", DevKind::Console, CONSOLE_PERMISSIONS),
    ("full", DevKind::Full, DEVICE_PERMISSIONS),
    ("null", DevKind::Null, DEVICE_PERMISSIONS),
    ("ptmx", DevKind::Ptmx, DEVICE_PERMISSIONS),
    ("random", DevKind::Random, DEVICE_PERMISSIONS),
    ("tty", DevKind::Console, CONSOLE_PERMISSIONS),
    ("tty0", DevKind::Console, CONSOLE_PERMISSIONS),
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

/// Directorio del árbol devtmpfs.
///
/// `children` contiene los nodos fijos; los nodos de bloque, de caracteres
/// dinámicos y los symlinks se resuelven desde sus registros vivos, así que un
/// registro posterior al montaje es visible de inmediato. `prefix` es la ruta
/// relativa del directorio dentro del registro de caracteres (`""` para la
/// raíz, `dri` para `/dev/dri`).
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

    /// True if a fixed, dynamic or block entry already uses `name`.
    fn entry_exists(&self, name: &str, full: &str) -> bool {
        self.children.contains_key(name)
            || char::entry(full).is_some()
            || char::directory(full).is_some()
            || (self.prefix.is_empty() && block::exists(name))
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
        if let Some(link) = links::lookup(&full) {
            return Ok(link);
        }
        if self.prefix.is_empty() {
            return block::lookup(name).ok_or(KernelError::NotFound);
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
        for (name, ino) in links::dir_entries(self.prefix.as_str()) {
            entries.push(DirEntry::new(name, ino, FileType::Symlink));
        }
        if self.prefix.is_empty() {
            for (name, ino) in block::dir_entries() {
                entries.push(DirEntry::new(name, ino, FileType::BlockDevice));
            }
        }
        Ok(entries)
    }

    fn symlink(&self, name: &str, target: &str) -> KernelResult<InodeRef> {
        path::validate_name(name)?;
        links::validate_target(target)?;
        let full = self.char_name(name);
        if self.entry_exists(name, &full) {
            return Err(KernelError::AlreadyExists);
        }
        links::create(&full, target)
    }

    fn unlink(&self, name: &str) -> KernelResult<()> {
        path::validate_name(name)?;
        let full = self.char_name(name);
        if links::remove(&full) {
            return Ok(());
        }
        if self.entry_exists(name, &full) {
            return Err(KernelError::NotSupported);
        }
        Err(KernelError::NotFound)
    }

    fn rmdir(&self, name: &str) -> KernelResult<()> {
        path::validate_name(name)?;
        let full = self.char_name(name);
        if links::exists(&full) {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        if let Some(node) = self.children.get(name) {
            return if node.file_type().is_dir() {
                Err(KernelError::NotSupported)
            } else {
                Err(KernelError::Abi(Errno::ENOTDIR))
            };
        }
        if char::directory(&full).is_some() {
            return Err(KernelError::NotSupported);
        }
        if char::entry(&full).is_some() || (self.prefix.is_empty() && block::exists(name)) {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        Err(KernelError::NotFound)
    }
}

/// Materialize the fixed node tree.
pub(super) fn build_tree() -> InodeRef {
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
    // `/dev/shm` is a mount point for the tmpfs that the boot script mounts
    // after devtmpfs.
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
    // Standard Linux compatibility links. Bash process substitution and many
    // tools open `/dev/fd/N`; `/dev/stdin|stdout|stderr` are part of the same
    // `/proc/self/fd/N` contract.
    let static_links = [
        ("fd", "/proc/self/fd"),
        ("stdin", "/proc/self/fd/0"),
        ("stdout", "/proc/self/fd/1"),
        ("stderr", "/proc/self/fd/2"),
    ];
    for (index, (name, target)) in static_links.iter().enumerate() {
        let ino = Ino::new(FIRST_NODE_INO + NODES.len() as u64 + 2 + index as u64);
        children.insert(String::from(*name), links::static_link(ino, target));
    }
    Arc::new(DevDirectory {
        ino: Ino::new(ROOT_INO),
        meta: Arc::new(DeviceMeta::new(Mode::new(S_IFDIR | 0o755))),
        children,
        prefix: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DevFs;
    use crate::char;
    use crate::mount::MountFlags;
    use crate::vfs::{FileSystem, FileType, S_IFCHR};

    struct StubTpm;

    impl CharDevice for StubTpm {}

    #[test]
    fn tpm0_is_registered_only_on_demand_with_linux_numbers() {
        let device: Arc<dyn CharDevice> = Arc::new(StubTpm);
        let mut completed = false;
        for _ in 0..512 {
            let _ = DevFs::unregister_tpm_device();
            if DevFs::register_tpm_device(Arc::clone(&device)).is_err() {
                continue;
            }
            let root = DevFs::new()
                .mount("devtmpfs", MountFlags::empty())
                .expect("devtmpfs mount");
            let Ok(node) = root.lookup(DevFs::TPM_DEVICE_NAME) else {
                let _ = DevFs::unregister_tpm_device();
                continue;
            };
            let entry_ok = char::entry(DevFs::TPM_DEVICE_NAME).is_some_and(|entry| {
                entry.major == DevFs::TPM_MAJOR && entry.minor == DevFs::TPM_MINOR
            });
            let numbers_ok = char_device_numbers().iter().any(|(name, major, minor)| {
                name == DevFs::TPM_DEVICE_NAME
                    && *major == DevFs::TPM_MAJOR
                    && *minor == DevFs::TPM_MINOR
            });
            let duplicate = DevFs::register_tpm_device(Arc::clone(&device));
            let node_ok = node.file_type() == FileType::CharDevice
                && node.mode().get() == S_IFCHR | CHAR_PERMISSIONS
                && node.ino() == char::entry(DevFs::TPM_DEVICE_NAME).map_or(Ino::new(0), |e| e.ino)
                && entry_ok
                && numbers_ok
                && duplicate == Err(KernelError::AlreadyExists);
            if !node_ok {
                let _ = DevFs::unregister_tpm_device();
                continue;
            }
            let removed = DevFs::unregister_tpm_device().is_ok();
            let fresh = DevFs::new()
                .mount("devtmpfs", MountFlags::empty())
                .expect("devtmpfs mount");
            if removed
                && matches!(
                    fresh.lookup(DevFs::TPM_DEVICE_NAME),
                    Err(KernelError::NotFound)
                )
            {
                completed = true;
                break;
            }
        }
        assert!(completed, "tpm0 registration test could not complete");
        assert_eq!(DevFs::unregister_tpm_device(), Err(KernelError::NotFound));
        let root = DevFs::new()
            .mount("devtmpfs", MountFlags::empty())
            .expect("devtmpfs mount");
        assert!(matches!(
            root.lookup(DevFs::TPM_DEVICE_NAME),
            Err(KernelError::NotFound)
        ));
    }
}
