//! Static devtmpfs with real character device nodes.
//!
//! Every [`DevFs::mount`] builds a fresh, fixed tree with the usual nodes plus
//! the PTY entry points:
//!
//! | Node | Read | Write |
//! |---|---|---|
//! | `null` | EOF (`0`) | discards, returns `len` |
//! | `zero` | fills with zeros | discards, returns `len` |
//! | `full` | fills with zeros | `ENOSPC` |
//! | `random`, `urandom` | xorshift64* bytes | discards, returns `len` |
//! | `console`, `tty` | console callback | console callback |
//! | `ptmx` | `ENXIO` (opened through the descriptor layer) | `ENXIO` |
//! | `pts/` | directory; slaves are resolved by the descriptor layer | - |
//!
//! There is no driver model and no hotplug: the tree never changes while it is
//! mounted, and block devices are not represented. The two random nodes are
//! **not** a CSPRNG; they only provide non-repeating boot-time data. Console
//! and tty delegate to function pointers installed by the kernel through
//! [`set_console_io`]; without them both operations fail with `ENXIO`. Reads
//! may block until the first byte because the kernel callback wraps the
//! polling UART read. `ptmx` and the dynamic `pts/N` opens are intercepted by
//! the kernel before the VFS, so this driver only exposes their metadata.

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

use crate::mount::MountFlags;
use crate::vfs::{DirEntry, FileSystem, FileType, Inode, InodeRef, S_IFCHR, S_IFDIR};

/// Inode number of the devtmpfs root.
const ROOT_INO: u64 = 1;
/// First inode number handed out to a device node.
const FIRST_NODE_INO: u64 = 2;
/// Permissions of the regular character devices.
const DEVICE_PERMISSIONS: u32 = 0o666;
/// Permissions of `console` and `tty`.
const CONSOLE_PERMISSIONS: u32 = 0o600;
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

/// Fixed node table: name, kind and POSIX permissions.
const NODES: [(&str, DevKind, u32); 8] = [
    ("console", DevKind::Console, CONSOLE_PERMISSIONS),
    ("full", DevKind::Full, DEVICE_PERMISSIONS),
    ("null", DevKind::Null, DEVICE_PERMISSIONS),
    ("ptmx", DevKind::Ptmx, DEVICE_PERMISSIONS),
    ("random", DevKind::Random, DEVICE_PERMISSIONS),
    ("tty", DevKind::Console, CONSOLE_PERMISSIONS),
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
    mode: Mode,
    kind: DevKind,
    state: AtomicU64,
}

impl DevInode {
    fn new(ino: Ino, kind: DevKind, permissions: u32) -> Self {
        let seed = cpu::rdtsc() ^ ino.get();
        let seed = if seed == 0 { FALLBACK_SEED } else { seed };
        Self {
            ino,
            mode: Mode::new(S_IFCHR | permissions),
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
        self.mode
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

/// Read-only root directory of the static devtmpfs tree.
struct DevDirectory {
    ino: Ino,
    mode: Mode,
    children: BTreeMap<String, InodeRef>,
}

impl Inode for DevDirectory {
    fn ino(&self) -> Ino {
        self.ino
    }

    fn mode(&self) -> Mode {
        self.mode
    }

    fn size(&self) -> u64 {
        0
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        if name.is_empty() || name == "." || name == ".." {
            return Err(KernelError::InvalidArgument);
        }
        self.children
            .get(name)
            .map(Arc::clone)
            .ok_or(KernelError::NotFound)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        let mut entries = Vec::with_capacity(self.children.len() + 2);
        entries.push(DirEntry::new(String::from("."), self.ino, FileType::Dir));
        // The devtmpfs root is its own parent.
        entries.push(DirEntry::new(String::from(".."), self.ino, FileType::Dir));
        for (name, node) in &self.children {
            entries.push(DirEntry::new(name.clone(), node.ino(), node.file_type()));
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
                mode: Mode::new(S_IFDIR | 0o755),
                children: BTreeMap::new(),
            }) as InodeRef,
        );
        Arc::new(DevDirectory {
            ino: Ino::new(ROOT_INO),
            mode: Mode::new(S_IFDIR | 0o755),
            children,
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
mod tests {
    use super::*;
    use crate::vfs::{S_IFMT, S_IFREG};
    use core::sync::atomic::AtomicUsize;

    static TEST_LOCK: SpinLock<()> = SpinLock::new(());
    static CONSOLE_BYTES: AtomicUsize = AtomicUsize::new(0);
    static CONSOLE_INPUT: AtomicU64 = AtomicU64::new(0);

    fn test_write(data: &[u8]) {
        CONSOLE_BYTES.fetch_add(data.len(), Ordering::Relaxed);
    }

    fn test_read(buffer: &mut [u8]) -> usize {
        if buffer.is_empty() {
            return 0;
        }
        buffer[0] = CONSOLE_INPUT.load(Ordering::Relaxed) as u8;
        1
    }

    fn mounted() -> InodeRef {
        DevFs::new().mount("devtmpfs", MountFlags::empty()).unwrap()
    }

    #[test]
    fn mount_builds_the_expected_tree() {
        let root = mounted();
        assert_eq!(root.file_type(), FileType::Dir);
        assert_eq!(root.ino(), Ino::new(ROOT_INO));

        let mut names: Vec<String> = root
            .readdir()
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        names.sort();
        let expected = [
            ".", "..", "console", "full", "null", "ptmx", "pts", "random", "tty", "urandom", "zero",
        ];
        assert_eq!(names, expected);

        let entries = root.readdir().unwrap();
        assert_eq!(entries.len(), 11);
        assert!(
            entries
                .iter()
                .any(|entry| entry.name == "." && entry.ino == root.ino())
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry.name == ".." && entry.ino == root.ino())
        );

        assert_eq!(
            root.lookup("null").unwrap().file_type(),
            FileType::CharDevice
        );
        assert_eq!(root.lookup("missing").err().unwrap(), KernelError::NotFound);
        assert_eq!(
            root.lookup("..").err().unwrap(),
            KernelError::InvalidArgument
        );
    }

    #[test]
    fn nodes_are_character_devices() {
        let root = mounted();
        for name in ["null", "zero", "full", "random", "urandom", "ptmx"] {
            let node = root.lookup(name).unwrap();
            assert_eq!(node.file_type(), FileType::CharDevice);
            assert_eq!(node.mode().get() & S_IFMT, S_IFCHR);
            assert_eq!(node.mode().get(), S_IFCHR | 0o666);
            assert_eq!(node.size(), 0);
        }
        for name in ["console", "tty"] {
            let node = root.lookup(name).unwrap();
            assert_eq!(node.file_type(), FileType::CharDevice);
            assert_eq!(node.mode().get(), S_IFCHR | 0o600);
        }
        let pts = root.lookup("pts").unwrap();
        assert_eq!(pts.file_type(), FileType::Dir);
        assert_eq!(pts.mode().get(), S_IFDIR | 0o755);
        assert_eq!(pts.readdir().unwrap().len(), 2);
        assert_ne!(root.mode().get() & S_IFMT, S_IFREG);
    }

    #[test]
    fn null_zero_and_full_behave() {
        let root = mounted();
        let null = root.lookup("null").unwrap();
        let mut untouched = [0xaau8; 8];
        assert_eq!(null.read(0, &mut untouched).unwrap(), 0);
        assert_eq!(untouched, [0xaau8; 8]);
        assert_eq!(null.write(0, b"discard").unwrap(), 7);

        let zero = root.lookup("zero").unwrap();
        let mut zeros = [0xffu8; 16];
        assert_eq!(zero.read(123, &mut zeros).unwrap(), 16);
        assert_eq!(zeros, [0u8; 16]);
        assert_eq!(zero.write(0, b"ignored").unwrap(), 7);

        let full = root.lookup("full").unwrap();
        let mut full_buffer = [0xffu8; 4];
        assert_eq!(full.read(0, &mut full_buffer).unwrap(), 4);
        assert_eq!(full_buffer, [0u8; 4]);
        assert_eq!(
            full.write(0, b"x").err().unwrap(),
            KernelError::Abi(Errno::ENOSPC)
        );
    }

    #[test]
    fn random_is_seeded_per_node() {
        let root = mounted();
        let random = root.lookup("random").unwrap();
        let urandom = root.lookup("urandom").unwrap();

        let mut first = [0u8; 64];
        assert_eq!(random.read(0, &mut first).unwrap(), 64);
        assert!(first.iter().any(|byte| *byte != 0));

        let mut second = [0u8; 64];
        assert_eq!(random.read(0, &mut second).unwrap(), 64);
        assert_ne!(first, second);

        let mut other = [0u8; 64];
        assert_eq!(urandom.read(0, &mut other).unwrap(), 64);
        assert_ne!(first, other);

        assert_eq!(random.write(0, b"seed").unwrap(), 4);
        assert_eq!(urandom.write(0, b"seed").unwrap(), 4);
    }

    #[test]
    fn console_uses_installed_callbacks() {
        let _guard = TEST_LOCK.lock();
        *CONSOLE_IO.lock() = None;
        CONSOLE_BYTES.store(0, Ordering::Relaxed);
        CONSOLE_INPUT.store(b'Z' as u64, Ordering::Relaxed);

        let root = mounted();
        for name in ["console", "tty"] {
            let node = root.lookup(name).unwrap();
            assert_eq!(
                node.read(0, &mut [0u8; 4]).err().unwrap(),
                KernelError::Abi(Errno::ENXIO)
            );
            assert_eq!(
                node.write(0, b"x").err().unwrap(),
                KernelError::Abi(Errno::ENXIO)
            );
        }

        set_console_io(test_write, test_read).unwrap();
        assert_eq!(
            set_console_io(test_write, test_read).err().unwrap(),
            KernelError::AlreadyExists
        );

        let console = root.lookup("console").unwrap();
        assert_eq!(console.write(0, b"hello").unwrap(), 5);
        assert_eq!(CONSOLE_BYTES.load(Ordering::Relaxed), 5);

        let mut input = [0u8; 4];
        assert_eq!(console.read(0, &mut input).unwrap(), 1);
        assert_eq!(input[0], b'Z');

        *CONSOLE_IO.lock() = None;
        assert_eq!(
            console.read(0, &mut input).err().unwrap(),
            KernelError::Abi(Errno::ENXIO)
        );
    }

    #[test]
    fn mutations_are_not_supported() {
        let root = mounted();
        let null = root.lookup("null").unwrap();
        assert_eq!(
            root.create("new", Mode::new(0o644)).err().unwrap(),
            KernelError::NotSupported
        );
        assert_eq!(
            root.mkdir("dir", Mode::new(0o755)).err().unwrap(),
            KernelError::NotSupported
        );
        assert_eq!(
            root.unlink("null").err().unwrap(),
            KernelError::NotSupported
        );
        assert_eq!(null.truncate(0).err().unwrap(), KernelError::NotSupported);
        assert_eq!(
            root.read(0, &mut [0u8; 1]).err().unwrap(),
            KernelError::NotSupported
        );
    }
}
