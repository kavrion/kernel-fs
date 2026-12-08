//! Minimal read-only procfs.
//!
//! procfs is a synthetic filesystem normally generated from kernel state, but
//! the current implementation is static: [`ProcFs::mount`] materializes a
//! private [`Tmpfs`] tree with fixed contents. `uptime`, `meminfo`, `mounts`,
//! `self/status` and the `1/` directory do not track live kernel or process
//! state yet.
//!
//! Every inode is wrapped in [`ProcNode`], which delegates reads and metadata
//! and rejects every mutation with `EROFS`. This makes the tree read-only even
//! when a caller mounts it without `MountFlags::RDONLY`; the kernel mount
//! helper still forces the flag for `proc`.

use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::tmpfs::Tmpfs;
use crate::vfs::{DirEntry, FileSystem, Inode, InodeRef, S_IFDIR};

/// Root directory mode: read-only and executable.
const ROOT_MODE: u32 = S_IFDIR | 0o555;
/// Subdirectory mode.
const DIR_MODE: u32 = 0o555;
/// Static file mode.
const FILE_MODE: u32 = 0o444;

/// Fixed `uptime` contents (seconds idle, seconds total).
const UPTIME: &[u8] = b"0.00 0.00\n";
/// Fixed `meminfo` contents. The values are plausible placeholders, not a
/// memory-manager snapshot.
const MEMINFO: &[u8] = b"MemTotal:        1024000 kB\n\
MemFree:          921600 kB\n\
MemAvailable:     972800 kB\n\
Buffers:            8192 kB\n\
Cached:            32768 kB\n";
/// Fixed `version` contents.
const VERSION: &[u8] = b"Linux version 0.1.0 (kavrion) #1\n";
/// Fixed `cmdline` contents.
const CMDLINE: &[u8] = b"init\n";
/// Fixed `filesystems` contents.
const FILESYSTEMS: &[u8] = b"nodev\tproc\nnodev\ttmpfs\n";
/// Fixed `mounts` contents. It does not reflect the real mount table.
const MOUNTS: &[u8] = b"proc /proc proc ro 0 0\n";
/// Fixed per-process `status` contents.
const STATUS: &[u8] = b"Name:\tbusybox\nPid:\t1\nUid:\t0\nGid:\t0\n";

/// Root-level static files.
const ROOT_FILES: [(&str, &[u8]); 6] = [
    ("uptime", UPTIME),
    ("meminfo", MEMINFO),
    ("version", VERSION),
    ("cmdline", CMDLINE),
    ("filesystems", FILESYSTEMS),
    ("mounts", MOUNTS),
];
/// Per-process static files.
const PROCESS_FILES: [(&str, &[u8]); 2] = [("status", STATUS), ("cmdline", CMDLINE)];
/// Directory used for every (currently fictitious) process.
const PROCESS_DIRS: [&str; 2] = ["self", "1"];

/// procfs driver.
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
        build_tree()
    }
}

/// Read-only wrapper over one tmpfs inode.
struct ProcNode {
    inner: InodeRef,
    mode: Option<Mode>,
}

impl ProcNode {
    /// Wrap a child inode, keeping its mode.
    fn wrap(inner: InodeRef) -> InodeRef {
        Arc::new(Self { inner, mode: None })
    }
}

impl Inode for ProcNode {
    fn ino(&self) -> Ino {
        self.inner.ino()
    }

    fn mode(&self) -> Mode {
        match self.mode {
            Some(mode) => mode,
            None => self.inner.mode(),
        }
    }

    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        self.inner.lookup(name).map(Self::wrap)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        self.inner.readdir()
    }

    fn create(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn mkdir(&self, _name: &str, _mode: Mode) -> KernelResult<InodeRef> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn unlink(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn rmdir(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        self.inner.read(offset, buf)
    }

    fn write(&self, _offset: u64, _data: &[u8]) -> KernelResult<usize> {
        Err(KernelError::Abi(Errno::EROFS))
    }

    fn truncate(&self, _size: u64) -> KernelResult<()> {
        Err(KernelError::Abi(Errno::EROFS))
    }
}

/// Build a fresh static proc tree and return its read-only root.
fn build_tree() -> KernelResult<InodeRef> {
    let tmpfs = Tmpfs::new();
    let inner = tmpfs.root();
    for (name, contents) in ROOT_FILES {
        write_file(&inner, name, contents)?;
    }
    for dir_name in PROCESS_DIRS {
        let dir = inner.mkdir(dir_name, Mode::new(DIR_MODE))?;
        for (name, contents) in PROCESS_FILES {
            write_file(&dir, name, contents)?;
        }
    }
    Ok(Arc::new(ProcNode {
        inner,
        mode: Some(Mode::new(ROOT_MODE)),
    }))
}

/// Create `name` under `parent` and fill it with `contents`.
fn write_file(parent: &InodeRef, name: &str, contents: &[u8]) -> KernelResult<()> {
    let file = parent.create(name, Mode::new(FILE_MODE))?;
    file.write(0, contents)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::{File, FileType, Vfs};
    use kernel_abi::flags::OpenFlags;

    fn mount_ro() -> InodeRef {
        ProcFs::new()
            .mount("proc", MountFlags::RDONLY)
            .expect("proc mount")
    }

    fn read_all(node: &InodeRef) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut offset = 0;
        loop {
            let mut chunk = [0u8; 64];
            let read = node.read(offset, &mut chunk).unwrap();
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
            offset += read as u64;
        }
        bytes
    }

    #[test]
    fn root_directory_is_read_only_and_lists_static_entries() {
        let root = mount_ro();
        assert_eq!(root.file_type(), FileType::Dir);
        assert_eq!(root.mode(), Mode::new(S_IFDIR | 0o555));

        let entries = root.readdir().unwrap();
        for name in [
            "self",
            "1",
            "uptime",
            "version",
            "meminfo",
            "cmdline",
            "filesystems",
            "mounts",
        ] {
            assert!(
                entries.iter().any(|entry| entry.name == name),
                "missing {name}"
            );
        }
        let version = root.lookup("version").unwrap();
        assert_eq!(version.file_type(), FileType::File);
        assert_eq!(version.mode(), Mode::new(0o100000 | 0o444));
    }

    #[test]
    fn static_files_have_the_expected_contents() {
        let root = mount_ro();
        assert_eq!(read_all(&root.lookup("version").unwrap()), VERSION);
        assert_eq!(read_all(&root.lookup("uptime").unwrap()), UPTIME);
        assert_eq!(read_all(&root.lookup("cmdline").unwrap()), CMDLINE);
        assert_eq!(read_all(&root.lookup("filesystems").unwrap()), FILESYSTEMS);
        assert_eq!(read_all(&root.lookup("mounts").unwrap()), MOUNTS);
        let meminfo = read_all(&root.lookup("meminfo").unwrap());
        for key in [
            b"MemTotal:".as_slice(),
            b"MemFree:",
            b"MemAvailable:",
            b"Buffers:",
            b"Cached:",
        ] {
            assert!(
                meminfo.windows(key.len()).any(|window| window == key),
                "missing meminfo key"
            );
        }
    }

    #[test]
    fn process_directories_share_the_static_status() {
        let root = mount_ro();
        for name in PROCESS_DIRS {
            let dir = root.lookup(name).unwrap();
            assert_eq!(dir.file_type(), FileType::Dir);
            assert_eq!(dir.mode(), Mode::new(S_IFDIR | 0o555));
            assert_eq!(read_all(&dir.lookup("status").unwrap()), STATUS);
            assert_eq!(read_all(&dir.lookup("cmdline").unwrap()), CMDLINE);
        }
    }

    #[test]
    fn mutations_fail_with_erofs() {
        let root = mount_ro();
        let version = root.lookup("version").unwrap();
        assert_eq!(
            version.write(0, b"x").unwrap_err(),
            KernelError::Abi(Errno::EROFS)
        );
        assert_eq!(
            version.truncate(0).unwrap_err(),
            KernelError::Abi(Errno::EROFS)
        );
        assert_eq!(
            root.create("new", Mode::new(0o644)).err().unwrap(),
            KernelError::Abi(Errno::EROFS)
        );
        assert_eq!(
            root.mkdir("new", Mode::new(0o755)).err().unwrap(),
            KernelError::Abi(Errno::EROFS)
        );
        assert_eq!(
            root.unlink("version").unwrap_err(),
            KernelError::Abi(Errno::EROFS)
        );
        assert_eq!(
            root.rmdir("self").unwrap_err(),
            KernelError::Abi(Errno::EROFS)
        );
    }

    #[test]
    fn vfs_mount_is_read_only_for_writers() {
        let fs = ProcFs::new();
        let mut vfs = Vfs::new();
        vfs.mount_fs("/proc", &fs, "proc", MountFlags::RDONLY)
            .unwrap();

        assert_eq!(read_all(&vfs.resolve("/proc/version").unwrap()), VERSION);
        assert_eq!(
            vfs.open("/proc/version", OpenFlags::RDWR).err().unwrap(),
            KernelError::Abi(Errno::EROFS)
        );
        let mut reader = vfs.open("/proc/version", OpenFlags::RDONLY).unwrap();
        assert_eq!(
            reader.write(b"x").unwrap_err(),
            KernelError::Abi(Errno::EBADF)
        );
    }
}
