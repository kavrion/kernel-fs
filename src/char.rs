//! Dynamic character devices and device-memory mapping tokens.
//!
//! `devtmpfs` owns the static `/dev` nodes (`null`, `zero`, `console`, ...).
//! This module adds the dynamic half: a kernel driver can publish a character
//! node such as `dri/card0` at any time and the mounted devtmpfs tree resolves
//! it live. Nested names create the intermediate directories on demand, so
//! `/dev/dri/card0` exists only while an entry for that exact name is
//! registered.
//!
//! [`CharDevice`] is deliberately small and object-safe. It performs I/O on
//! caller-provided buffers and receives the raw third `ioctl` argument; the
//! implementation in the kernel validates that argument with its user-copy
//! helpers before touching memory, which keeps this crate free of user
//! pointers. Host tests implement the trait with in-memory mock nodes.
//!
//! Device `mmap` support is expressed as a [`DeviceMapping`]: a page list with
//! retain/release hooks. The VFS registry below assigns each live mapping a
//! token; a process VMA stores only that token, so `Vma` stays `Copy`.
//! `register_device_mapping` seeds the token with the pages mapped by the
//! first VMA, `retain_device_mapping` accounts for `fork` copies and
//! `release_device_mapping` runs on every `munmap`, `mprotect` split teardown,
//! `exec` and `exit`.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::Errno;
use kernel_abi::types::Ino;
use kernel_core::mem::PAGE_SIZE;
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::vfs::FileType;

/// Linux `POLLIN`, so a default device reports readable readiness.
pub const CHAR_POLLIN: i16 = 0x0001;
/// Linux `POLLOUT`, so a default device reports writable readiness.
pub const CHAR_POLLOUT: i16 = 0x0004;

/// Maximum accepted device-name length (`NAME_MAX`).
pub const MAX_CHAR_NAME_LEN: usize = 255;
/// Maximum supported nesting depth (`dri/card0` is two components).
pub const MAX_CHAR_DEPTH: usize = 4;
/// Maximum length of one name component.
const MAX_COMPONENT_LEN: usize = 64;
/// First inode number handed out to a dynamic character entry or directory.
const FIRST_CHAR_INO: u64 = 512;

/// One open character device.
///
/// The kernel stores one `Arc<dyn CharDevice>` per open file descriptor. A
/// device that needs per-open state overrides [`CharDevice::open`] and returns
/// a fresh object; otherwise the registered node is shared.
pub trait CharDevice: Send + Sync {
    /// Read at `offset` into `buffer`. Streams may ignore `offset`.
    fn read(&self, _offset: u64, _buffer: &mut [u8]) -> KernelResult<usize> {
        Err(KernelError::Abi(Errno::ENOTTY))
    }

    /// Write `data` at `offset`. Streams may ignore `offset`.
    fn write(&self, _offset: u64, _data: &[u8]) -> KernelResult<usize> {
        Err(KernelError::Abi(Errno::ENOTTY))
    }

    /// Perform an ioctl with the raw third syscall argument.
    ///
    /// The caller (`kernel`) validates the argument as a user pointer before
    /// dereferencing it; this trait never receives a kernel reference to user
    /// memory.
    fn ioctl(&self, _request: u32, _arg: u64) -> KernelResult<i64> {
        Err(KernelError::Abi(Errno::ENOTTY))
    }

    /// Readiness bits for `poll`/`epoll`.
    ///
    /// The default reports the requested read/write directions as ready,
    /// which matches a memory-backed device that never blocks.
    fn poll(&self, events: i16) -> i16 {
        events & (CHAR_POLLIN | CHAR_POLLOUT)
    }

    /// Acquire the device memory mapped at `offset`.
    ///
    /// Returns `Ok(None)` when the node does not support `mmap`. The returned
    /// mapping is registered by the caller with
    /// [`register_device_mapping`].
    fn mmap(&self, _offset: u64, _length: u64) -> KernelResult<Option<Arc<dyn DeviceMapping>>> {
        Ok(None)
    }

    /// Create per-open state for this node.
    ///
    /// `None` means the registered object itself is the open file. A driver
    /// that keeps handle tables per file returns `Some(Arc::new(...))`.
    fn open(&self) -> KernelResult<Option<Arc<dyn CharDevice>>> {
        Ok(None)
    }

    /// Whether `TCGETS` and the terminal ioctls apply to this node.
    fn is_tty(&self) -> bool {
        false
    }
}

/// A page list owned by a character device and shared with user VMAs.
///
/// Implementations must keep the pages alive while at least one page is
/// retained. `retain`/`release` receive page-aligned ranges inside
/// `0..len_pages()` so VMA splits, fork copies and teardown are accounted for.
pub trait DeviceMapping: Send + Sync {
    /// Total mapping length in bytes, rounded up to a 4 KiB page.
    fn len(&self) -> u64;

    /// Whether the mapping has no bytes (never true for a live mapping).
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of 4 KiB pages in the mapping.
    fn len_pages(&self) -> u64 {
        self.len().div_ceil(PAGE_SIZE as u64)
    }

    /// Physical address of page `index`, or `None` when out of range.
    fn page_physical(&self, index: u64) -> Option<u64>;

    /// Account for one more reference to `pages` pages starting at
    /// `first_page`.
    fn retain(&self, first_page: u64, pages: u64);

    /// Release one reference to `pages` pages starting at `first_page`.
    fn release(&self, first_page: u64, pages: u64);
}

/// One registered character node.
#[derive(Clone)]
pub struct CharDeviceEntry {
    pub ino: Ino,
    pub major: u32,
    pub minor: u32,
    pub device: Arc<dyn CharDevice>,
}

/// Immediate child of a dynamic character directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CharDirEntry {
    pub name: String,
    pub ino: Ino,
    pub is_dir: bool,
}

impl CharDirEntry {
    /// File type used in `readdir`.
    pub const fn file_type(&self) -> FileType {
        if self.is_dir {
            FileType::Dir
        } else {
            FileType::CharDevice
        }
    }
}

struct CharRegistry {
    devices: BTreeMap<String, CharDeviceEntry>,
    dirs: BTreeMap<String, Ino>,
    next_ino: u64,
}

impl CharRegistry {
    const fn new() -> Self {
        Self {
            devices: BTreeMap::new(),
            dirs: BTreeMap::new(),
            next_ino: FIRST_CHAR_INO,
        }
    }

    fn allocate_ino(&mut self) -> Ino {
        let ino = Ino::new(self.next_ino);
        self.next_ino = self.next_ino.saturating_add(1);
        ino
    }

    fn ensure_dir(&mut self, prefix: &str) -> Ino {
        if let Some(ino) = self.dirs.get(prefix) {
            return *ino;
        }
        let ino = self.allocate_ino();
        self.dirs.insert(String::from(prefix), ino);
        ino
    }

    fn prune_dirs(&mut self) {
        let mut live = BTreeMap::new();
        for name in self.devices.keys() {
            for prefix in prefixes(name) {
                if let Some(ino) = self.dirs.get(&prefix) {
                    live.insert(prefix, *ino);
                }
            }
        }
        self.dirs = live;
    }
}

/// Registro global de nodos de caracteres indexado por la ruta relativa.
static CHAR_REGISTRY: SpinLock<CharRegistry> = SpinLock::new(CharRegistry::new());

/// Valida un nombre dinámico: componentes no vacíos, sin `.`/`..`, acotado.
fn valid_char_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_CHAR_NAME_LEN || name.contains('\0') {
        return false;
    }
    let mut depth = 0;
    for component in name.split('/') {
        depth += 1;
        if component.is_empty()
            || component == "."
            || component == ".."
            || component.len() > MAX_COMPONENT_LEN
        {
            return false;
        }
    }
    !name.starts_with('/') && !name.ends_with('/') && depth <= MAX_CHAR_DEPTH
}

/// Every parent prefix of `name`, outermost first (`a/b/c` -> `a`, `a/b`).
fn prefixes(name: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut cursor = 0;
    while let Some(offset) = name[cursor..].find('/') {
        let end = cursor + offset;
        if end == 0 {
            break;
        }
        result.push(String::from(&name[..end]));
        cursor = end + 1;
    }
    result
}

/// Register `device` as `name` (for example `dri/card0`).
///
/// A duplicate name returns [`KernelError::AlreadyExists`] and a malformed
/// name returns [`KernelError::InvalidArgument`]. Intermediate directories
/// are created on demand and receive stable inode numbers until the last
/// entry below them disappears.
pub fn register(
    name: &str,
    major: u32,
    minor: u32,
    device: Arc<dyn CharDevice>,
) -> KernelResult<()> {
    if !valid_char_name(name) {
        return Err(KernelError::InvalidArgument);
    }
    let mut registry = CHAR_REGISTRY.lock();
    if registry.devices.contains_key(name) || registry.dirs.contains_key(name) {
        return Err(KernelError::AlreadyExists);
    }
    let mut prefix = String::new();
    for component in name.split('/') {
        if !prefix.is_empty() {
            if registry.devices.contains_key(&prefix) {
                return Err(KernelError::AlreadyExists);
            }
            registry.ensure_dir(&prefix);
            prefix.push('/');
        }
        prefix.push_str(component);
    }
    // A new file cannot shadow a directory that already has children.
    let child_prefix = {
        let mut text = String::from(name);
        text.push('/');
        text
    };
    if registry
        .devices
        .keys()
        .any(|existing| existing.starts_with(child_prefix.as_str()))
    {
        return Err(KernelError::AlreadyExists);
    }
    let ino = registry.allocate_ino();
    registry.devices.insert(
        String::from(name),
        CharDeviceEntry {
            ino,
            major,
            minor,
            device,
        },
    );
    Ok(())
}

/// Retire the node registered as `name`.
///
/// Empty parent directories disappear with the last child. A missing name
/// returns [`KernelError::NotFound`].
pub fn unregister(name: &str) -> KernelResult<()> {
    let mut registry = CHAR_REGISTRY.lock();
    if registry.devices.remove(name).is_none() {
        return Err(KernelError::NotFound);
    }
    registry.prune_dirs();
    Ok(())
}

/// Clone the entry registered as `name`.
pub fn entry(name: &str) -> Option<CharDeviceEntry> {
    CHAR_REGISTRY.lock().devices.get(name).cloned()
}

/// Clone the device behind `name`.
pub fn device(name: &str) -> KernelResult<Arc<dyn CharDevice>> {
    entry(name)
        .map(|entry| entry.device)
        .ok_or(KernelError::NotFound)
}

/// Names of every registered character node, ordered.
pub fn names() -> Vec<String> {
    CHAR_REGISTRY.lock().devices.keys().cloned().collect()
}

/// Inode of the dynamic directory `prefix`, if it exists.
pub fn directory(prefix: &str) -> Option<Ino> {
    if prefix.is_empty() {
        return Some(Ino::new(1));
    }
    CHAR_REGISTRY.lock().dirs.get(prefix).copied()
}

/// Whether `prefix` names a live dynamic directory or a direct entry.
pub fn has_name(prefix: &str) -> bool {
    let registry = CHAR_REGISTRY.lock();
    registry.devices.contains_key(prefix) || registry.dirs.contains_key(prefix)
}

/// Immediate children of `prefix` (the empty string is the `/dev` root).
///
/// Direct character entries and subdirectories are returned once each, sorted
/// by name. Inode numbers of files come from their registration and are
/// stable for the lifetime of the entry.
pub fn dir_entries(prefix: &str) -> Vec<CharDirEntry> {
    let registry = CHAR_REGISTRY.lock();
    if !prefix.is_empty() && !registry.dirs.contains_key(prefix) {
        return Vec::new();
    }
    let mut entries: BTreeMap<String, CharDirEntry> = BTreeMap::new();
    let head = if prefix.is_empty() {
        String::new()
    } else {
        let mut text = String::from(prefix);
        text.push('/');
        text
    };
    for (name, entry) in &registry.devices {
        let Some(rest) = name.strip_prefix(head.as_str()) else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        match rest.find('/') {
            Some(offset) => {
                let component = &rest[..offset];
                let full = format!("{head}{component}");
                let ino = registry.dirs.get(&full).copied().unwrap_or(entry.ino);
                entries.insert(
                    String::from(component),
                    CharDirEntry {
                        name: String::from(component),
                        ino,
                        is_dir: true,
                    },
                );
            }
            None => {
                entries.insert(
                    String::from(rest),
                    CharDirEntry {
                        name: String::from(rest),
                        ino: entry.ino,
                        is_dir: false,
                    },
                );
            }
        }
    }
    // A directory can exist before its first child only transiently because
    // registration inserts the child in the same critical section; still,
    // include it for completeness.
    for (path, ino) in &registry.dirs {
        if let Some(rest) = path.strip_prefix(head.as_str())
            && !rest.is_empty()
            && !rest.contains('/')
        {
            entries.entry(String::from(rest)).or_insert(CharDirEntry {
                name: String::from(rest),
                ino: *ino,
                is_dir: true,
            });
        }
    }
    entries.into_values().collect()
}

/// Drop every character node and directory and reset the inode counter.
///
/// Host tests call this between cases; the boot path never needs it.
pub fn reset() {
    let mut registry = CHAR_REGISTRY.lock();
    registry.devices.clear();
    registry.dirs.clear();
    registry.next_ino = FIRST_CHAR_INO;
}

/// One live device mapping in the VMA registry.
struct DeviceMappingEntry {
    mapping: Arc<dyn DeviceMapping>,
    live_pages: u64,
}

/// Next token handed to a process VMA. Token zero is reserved.
static NEXT_MAPPING_TOKEN: AtomicU64 = AtomicU64::new(1);
static DEVICE_MAPPINGS: SpinLock<BTreeMap<u64, DeviceMappingEntry>> =
    SpinLock::new(BTreeMap::new());

/// Register `mapping` with an initial reference to `pages` pages.
///
/// The token is stored in a device VMA. The caller must have acquired those
/// pages from the device, so releasing the token balances the device's own
/// mapping count.
pub fn register_device_mapping(mapping: &Arc<dyn DeviceMapping>, pages: u64) -> u64 {
    let token = NEXT_MAPPING_TOKEN.fetch_add(1, Ordering::Relaxed);
    let token = if token == 0 {
        NEXT_MAPPING_TOKEN.fetch_add(1, Ordering::Relaxed)
    } else {
        token
    };
    let mut registry = DEVICE_MAPPINGS.lock();
    registry.insert(
        token,
        DeviceMappingEntry {
            mapping: Arc::clone(mapping),
            live_pages: pages,
        },
    );
    token
}

/// Clone the mapping registered under `token`.
pub fn device_mapping(token: u64) -> Option<Arc<dyn DeviceMapping>> {
    DEVICE_MAPPINGS
        .lock()
        .get(&token)
        .map(|entry| Arc::clone(&entry.mapping))
}

/// Account for a forked copy of `pages` device pages.
///
/// The VMA token must still be registered; a missing token is
/// [`KernelError::NotFound`]. The mapping's own retain hook runs after the
/// registry lock is released.
pub fn retain_device_mapping(token: u64, first_page: u64, pages: u64) -> KernelResult<()> {
    let mapping = {
        let mut registry = DEVICE_MAPPINGS.lock();
        let entry = registry.get_mut(&token).ok_or(KernelError::NotFound)?;
        entry.live_pages = entry.live_pages.saturating_add(pages);
        Arc::clone(&entry.mapping)
    };
    mapping.retain(first_page, pages);
    Ok(())
}

/// Release `pages` device pages from the VMA token.
///
/// Once the last page is released the token is retired and the mapping is
/// dropped. A missing token is [`KernelError::NotFound`]; teardown paths treat
/// that as already released.
pub fn release_device_mapping(token: u64, first_page: u64, pages: u64) -> KernelResult<()> {
    let mapping = {
        let mut registry = DEVICE_MAPPINGS.lock();
        let entry = registry.get_mut(&token).ok_or(KernelError::NotFound)?;
        entry.live_pages = entry.live_pages.saturating_sub(pages);
        if entry.live_pages == 0 {
            let entry = registry.remove(&token).ok_or(KernelError::NotFound)?;
            entry.mapping
        } else {
            Arc::clone(&entry.mapping)
        }
    };
    mapping.release(first_page, pages);
    Ok(())
}

/// Drop every mapping token.
///
/// Host tests call this between cases. Dropping a mapping must not free pages
/// that another token still references; tests use one token at a time.
pub fn reset_device_mappings() {
    DEVICE_MAPPINGS.lock().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_validated_and_prefixes_enumerated() {
        assert!(valid_char_name("dri/card0"));
        assert!(valid_char_name("dri/card0/hdmi"));
        assert!(valid_char_name("vda1"));
        for name in ["", "/", "dri/", "/dri", "dri//card0", ".", "..", "a/../b"] {
            assert!(!valid_char_name(name), "{name}");
        }
        assert!(!valid_char_name(&"a".repeat(MAX_CHAR_NAME_LEN + 1)));
        assert!(!valid_char_name("a/b/c/d/e"));

        assert_eq!(prefixes("dri/card0"), vec![String::from("dri")]);
        assert_eq!(
            prefixes("a/b/c"),
            vec![String::from("a"), String::from("a/b")]
        );
    }
    struct MockMapping {
        pages: u64,
        retained: AtomicU64,
        released: AtomicU64,
    }

    impl DeviceMapping for MockMapping {
        fn len(&self) -> u64 {
            self.pages * PAGE_SIZE as u64
        }

        fn page_physical(&self, index: u64) -> Option<u64> {
            (index < self.pages).then_some(0x2000_0000 + index * PAGE_SIZE as u64)
        }

        fn retain(&self, _first_page: u64, pages: u64) {
            self.retained.fetch_add(pages, Ordering::Relaxed);
        }

        fn release(&self, _first_page: u64, pages: u64) {
            self.released.fetch_add(pages, Ordering::Relaxed);
        }
    }

    #[test]
    fn device_mapping_tokens_retain_and_release_until_the_last_page() {
        reset_device_mappings();
        let mock = Arc::new(MockMapping {
            pages: 2,
            retained: AtomicU64::new(0),
            released: AtomicU64::new(0),
        });
        let mapping = Arc::clone(&mock) as Arc<dyn DeviceMapping>;
        let token = register_device_mapping(&mapping, 2);
        assert_ne!(token, 0);
        assert!(device_mapping(token).is_some());
        assert_eq!(
            device_mapping(token).unwrap().page_physical(0),
            Some(0x2000_0000)
        );
        assert_eq!(device_mapping(token).unwrap().page_physical(2), None);

        retain_device_mapping(token, 0, 2).unwrap();
        assert_eq!(mock.retained.load(Ordering::Relaxed), 2);

        release_device_mapping(token, 0, 1).unwrap();
        assert_eq!(mock.released.load(Ordering::Relaxed), 1);
        assert!(device_mapping(token).is_some());
        release_device_mapping(token, 0, 1).unwrap();
        assert_eq!(mock.released.load(Ordering::Relaxed), 2);
        assert!(device_mapping(token).is_some());
        release_device_mapping(token, 0, 2).unwrap();
        assert_eq!(mock.released.load(Ordering::Relaxed), 4);
        assert!(device_mapping(token).is_none());
        assert_eq!(
            release_device_mapping(token, 0, 1),
            Err(KernelError::NotFound)
        );
        assert_eq!(
            retain_device_mapping(token, 0, 1),
            Err(KernelError::NotFound)
        );
        reset_device_mappings();
    }
}
