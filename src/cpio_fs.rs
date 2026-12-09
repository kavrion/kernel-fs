//! Read-only cpio (initramfs) filesystem.
//!
//! The boot code parses the newc archive and hands the kernel a list of
//! [`CpioEntrySpec`] values. [`CpioFs`] indexes the subtree selected by a
//! mount prefix and exposes it as immutable [`Inode`] objects. The archive is
//! never copied: file payloads and symlink targets stay as slices of the
//! original image.
//!
//! Prefixes let the kernel mount `usr`, `lib` and `lib64` at their usual
//! locations without rebuilding the archive. Missing parent directories are
//! synthesized, inode numbers are assigned over the sorted relative paths and
//! the root is always inode 1.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::path;
use crate::vfs::{
    CacheId, DirEntry, FileSystem, FileType, Inode, InodeRef, S_IFDIR, S_IFMT, next_fs_id,
};

/// One entry supplied by the caller, already parsed from a cpio image.
#[derive(Clone, Copy, Debug)]
pub struct CpioEntrySpec {
    pub name: &'static str,
    pub mode: u32,
    pub data: &'static [u8],
}

/// Inode number reserved for the mount root.
const ROOT_INO: u64 = 1;
/// Mode of the root and of synthesized parent directories.
const DIR_MODE: u32 = S_IFDIR | 0o755;

struct CpioNode {
    ino: u64,
    mode: u32,
    size: u64,
    data: &'static [u8],
    children: BTreeSet<String>,
}

impl CpioNode {
    fn dir(ino: u64) -> Self {
        Self {
            ino,
            mode: DIR_MODE,
            size: 0,
            data: &[],
            children: BTreeSet::new(),
        }
    }

    fn file_type(&self) -> FileType {
        FileType::from_mode(Mode::new(self.mode))
    }
}

struct CpioIndex {
    fs_id: u64,
    nodes: BTreeMap<String, CpioNode>,
}

/// A read-only view over entries parsed from a newc archive.
pub struct CpioFs {
    index: Arc<CpioIndex>,
    root: InodeRef,
}

impl CpioFs {
    /// Index the entries selected by `prefix`.
    ///
    /// `prefix` is normalized by dropping leading, trailing and repeated
    /// slashes; `"."` components are ignored and `".."` is rejected with
    /// [`KernelError::InvalidArgument`]. Entries are validated before use:
    /// empty names, NUL bytes and `".."` components are rejected with
    /// [`KernelError::Corrupted`]. Entries outside the prefix are ignored and
    /// a prefix that matches nothing yields an empty root directory.
    pub fn new(prefix: &str, entries: &[CpioEntrySpec]) -> KernelResult<Self> {
        let prefix = normalize_prefix(prefix)?;

        let mut nodes = BTreeMap::new();
        nodes.insert(String::new(), CpioNode::dir(0));
        for entry in entries {
            if entry.name.is_empty() {
                return Err(KernelError::Corrupted);
            }
            let name = normalize_entry(entry.name)?;
            let Some(relative) = relative_to_prefix(&name, &prefix) else {
                continue;
            };
            if relative.is_empty() {
                if is_dir_mode(entry.mode)
                    && let Some(root) = nodes.get_mut("")
                {
                    root.mode = entry.mode;
                }
                continue;
            }
            insert_entry(&mut nodes, relative, entry.mode, entry.data);
        }

        let mut ino = ROOT_INO;
        for node in nodes.values_mut() {
            node.ino = ino;
            ino = ino.saturating_add(1);
        }

        let index = Arc::new(CpioIndex {
            fs_id: next_fs_id(),
            nodes,
        });
        let root: InodeRef = CpioInode::from_path(&index, "").ok_or(KernelError::Corrupted)?;
        Ok(Self { index, root })
    }

    /// Root inode of this view.
    pub fn root(&self) -> InodeRef {
        Arc::clone(&self.root)
    }

    /// Filesystem instance identifier used in inode cache keys.
    pub fn fs_id(&self) -> u64 {
        self.index.fs_id
    }
}

impl FileSystem for CpioFs {
    fn name(&self) -> &'static str {
        "cpio"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Ok(self.root())
    }
}

struct CpioInode {
    index: Arc<CpioIndex>,
    path: String,
    ino: Ino,
    mode: Mode,
    size: u64,
    file_type: FileType,
    data: &'static [u8],
}

impl CpioInode {
    fn from_path(index: &Arc<CpioIndex>, path: &str) -> Option<Arc<Self>> {
        let node = index.nodes.get(path)?;
        let mode = Mode::new(node.mode);
        Some(Arc::new(Self {
            index: Arc::clone(index),
            path: String::from(path),
            ino: Ino::new(node.ino),
            mode,
            size: node.size,
            file_type: FileType::from_mode(mode),
            data: node.data,
        }))
    }
}

impl Inode for CpioInode {
    fn ino(&self) -> Ino {
        self.ino
    }

    fn mode(&self) -> Mode {
        self.mode
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn file_type(&self) -> FileType {
        self.file_type
    }

    fn cache_id(&self) -> Option<CacheId> {
        Some((self.index.fs_id, self.ino.get()))
    }

    fn cache_sharable(&self) -> bool {
        true
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        path::validate_name(name)?;
        if !self.file_type.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        let child = join_name(&self.path, name);
        let inode = CpioInode::from_path(&self.index, &child).ok_or(KernelError::NotFound)?;
        Ok(inode)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        if !self.file_type.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        let node = self
            .index
            .nodes
            .get(&self.path)
            .ok_or(KernelError::Corrupted)?;
        let parent_ino = if self.path.is_empty() {
            self.ino
        } else {
            let parent_path = match self.path.rfind('/') {
                Some(index) => &self.path[..index],
                None => "",
            };
            let parent = self
                .index
                .nodes
                .get(parent_path)
                .ok_or(KernelError::Corrupted)?;
            Ino::new(parent.ino)
        };

        let mut entries = Vec::with_capacity(node.children.len() + 2);
        entries.push(DirEntry::new(String::from("."), self.ino, FileType::Dir));
        entries.push(DirEntry::new(String::from(".."), parent_ino, FileType::Dir));
        for name in &node.children {
            let child_path = join_name(&self.path, name);
            let child = self
                .index
                .nodes
                .get(&child_path)
                .ok_or(KernelError::Corrupted)?;
            entries.push(DirEntry::new(
                name.clone(),
                Ino::new(child.ino),
                child.file_type(),
            ));
        }
        Ok(entries)
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        if self.file_type.is_dir() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        let start = usize::try_from(offset).map_err(|_| KernelError::InvalidArgument)?;
        if start >= self.data.len() {
            return Ok(0);
        }
        let count = core::cmp::min(buf.len(), self.data.len() - start);
        buf[..count].copy_from_slice(&self.data[start..start + count]);
        Ok(count)
    }
}

/// Normalize a mount prefix by dropping slashes and `.` components.
fn normalize_prefix(prefix: &str) -> KernelResult<String> {
    let mut normalized = String::with_capacity(prefix.len());
    for component in prefix.split('/') {
        match component {
            "" | "." => {}
            ".." => return Err(KernelError::InvalidArgument),
            _ => {
                path::validate_name(component)?;
                if !normalized.is_empty() {
                    normalized.push('/');
                }
                normalized.push_str(component);
            }
        }
    }
    Ok(normalized)
}

/// Normalize an archive entry name; `..` means the image is malformed.
fn normalize_entry(name: &str) -> KernelResult<String> {
    let mut normalized = String::with_capacity(name.len());
    for component in name.split('/') {
        match component {
            "" | "." => {}
            ".." => return Err(KernelError::Corrupted),
            _ => {
                path::validate_name(component).map_err(|_| KernelError::Corrupted)?;
                if !normalized.is_empty() {
                    normalized.push('/');
                }
                normalized.push_str(component);
            }
        }
    }
    Ok(normalized)
}

/// Return the path below `prefix`, or `None` when the entry is outside it.
fn relative_to_prefix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_empty() {
        Some(path)
    } else if path == prefix {
        Some("")
    } else {
        path.strip_prefix(prefix)?.strip_prefix('/')
    }
}

/// Insert one entry, synthesizing any missing parent directories.
fn insert_entry(
    nodes: &mut BTreeMap<String, CpioNode>,
    relative: &str,
    mode: u32,
    data: &'static [u8],
) {
    let is_dir = is_dir_mode(mode);
    let mut parent = String::new();
    let mut components = relative.split('/').peekable();
    while let Some(component) = components.next() {
        let path = join_name(&parent, component);
        if components.peek().is_none() {
            let children = match nodes.get(&path) {
                Some(existing) if existing.file_type().is_dir() && is_dir => {
                    existing.children.clone()
                }
                _ => BTreeSet::new(),
            };
            nodes.insert(
                path.clone(),
                CpioNode {
                    ino: 0,
                    mode,
                    size: if is_dir { 0 } else { data.len() as u64 },
                    data: if is_dir { &[] } else { data },
                    children,
                },
            );
        } else {
            match nodes.get(&path) {
                Some(existing) if !existing.file_type().is_dir() => return,
                Some(_) => {}
                None => {
                    nodes.insert(path.clone(), CpioNode::dir(0));
                }
            }
        }
        if let Some(node) = nodes.get_mut(&parent) {
            node.children.insert(String::from(component));
        }
        parent = path;
    }
}

fn is_dir_mode(mode: u32) -> bool {
    mode & S_IFMT == S_IFDIR
}

fn join_name(parent: &str, name: &str) -> String {
    let mut path = String::with_capacity(parent.len() + name.len() + 1);
    path.push_str(parent);
    if !parent.is_empty() {
        path.push('/');
    }
    path.push_str(name);
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE_MODE: u32 = 0o100_644;
    const SECRET_MODE: u32 = 0o100_600;
    const SYMLINK_MODE: u32 = 0o120_777;

    fn entry(name: &'static str, mode: u32, data: &'static [u8]) -> CpioEntrySpec {
        CpioEntrySpec { name, mode, data }
    }

    fn file(name: &'static str, data: &'static [u8]) -> CpioEntrySpec {
        entry(name, FILE_MODE, data)
    }

    fn dir(name: &'static str) -> CpioEntrySpec {
        entry(name, DIR_MODE, b"")
    }

    fn symlink(name: &'static str, target: &'static [u8]) -> CpioEntrySpec {
        entry(name, SYMLINK_MODE, target)
    }

    #[test]
    fn file_lookup_and_read() {
        let entries = [file("etc/motd", b"hello world")];
        let fs = CpioFs::new("", &entries).unwrap();
        let root = fs.root();
        assert_eq!(root.ino(), Ino::new(1));
        assert_eq!(root.file_type(), FileType::Dir);

        let etc = root.lookup("etc").unwrap();
        assert_eq!(etc.file_type(), FileType::Dir);
        let motd = etc.lookup("motd").unwrap();
        assert_eq!(motd.file_type(), FileType::File);
        assert_eq!(motd.size(), 11);

        let mut head = [0u8; 5];
        assert_eq!(motd.read(0, &mut head).unwrap(), 5);
        assert_eq!(&head, b"hello");
        let mut tail = [0u8; 8];
        assert_eq!(motd.read(6, &mut tail).unwrap(), 5);
        assert_eq!(&tail[..5], b"world");
        assert_eq!(motd.read(11, &mut tail).unwrap(), 0);
        assert_eq!(motd.read(100, &mut tail).unwrap(), 0);

        assert_eq!(
            motd.write(0, b"x").err().unwrap(),
            KernelError::NotSupported
        );
        assert_eq!(
            etc.read(0, &mut head).err().unwrap(),
            KernelError::Abi(Errno::EISDIR)
        );
        assert_eq!(
            motd.readdir().err().unwrap(),
            KernelError::Abi(Errno::ENOTDIR)
        );
        assert_eq!(
            motd.lookup("child").err().unwrap(),
            KernelError::Abi(Errno::ENOTDIR)
        );
    }

    #[test]
    fn synthetic_parent_directories() {
        let entries = [entry("opt/data/deep/file", SECRET_MODE, b"x")];
        let fs = CpioFs::new("", &entries).unwrap();
        let opt = fs.root().lookup("opt").unwrap();
        assert_eq!(opt.file_type(), FileType::Dir);
        assert_eq!(opt.mode().get(), DIR_MODE);

        let deep = opt.lookup("data").unwrap().lookup("deep").unwrap();
        let file = deep.lookup("file").unwrap();
        assert_eq!(file.file_type(), FileType::File);
        assert_eq!(file.mode().get(), SECRET_MODE);
        assert_eq!(opt.readdir().unwrap().len(), 3);
    }

    #[test]
    fn symlinks_and_sorted_readdir() {
        let entries = [
            file("d/z", b"z"),
            file("d/a", b"a"),
            file("d/m", b"m"),
            symlink("d/link", b"target"),
        ];
        let fs = CpioFs::new("", &entries).unwrap();
        let root_ino = fs.root().ino();
        let dir = fs.root().lookup("d").unwrap();

        let entries = dir.readdir().unwrap();
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, [".", "..", "a", "link", "m", "z"]);
        assert_eq!(entries[1].ino, root_ino);

        let link = dir.lookup("link").unwrap();
        assert_eq!(link.file_type(), FileType::Symlink);
        assert_eq!(link.size(), 6);
        let mut target = [0u8; 8];
        assert_eq!(link.read(0, &mut target).unwrap(), 6);
        assert_eq!(&target[..6], b"target");
    }

    #[test]
    fn prefix_selects_only_the_requested_subtree() {
        let entries = [
            dir("usr"),
            file("usr/bin/sh", b"sh"),
            file("usr/lib/libc.so", b"libc"),
            file("etc/passwd", b"root"),
            symlink("lib64/ld.so", b"usr/lib/ld.so"),
        ];

        let usr = CpioFs::new("/usr/", &entries).unwrap();
        let root_entries = usr.root().readdir().unwrap();
        let names: Vec<&str> = root_entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, [".", "..", "bin", "lib"]);
        assert_eq!(
            usr.root().lookup("etc").err().unwrap(),
            KernelError::NotFound
        );
        assert!(usr.root().lookup("bin").unwrap().lookup("sh").is_ok());

        let lib64 = CpioFs::new("lib64", &entries).unwrap();
        assert_eq!(
            lib64.root().lookup("ld.so").unwrap().file_type(),
            FileType::Symlink
        );
        assert_eq!(
            lib64.root().lookup("usr").err().unwrap(),
            KernelError::NotFound
        );
    }

    #[test]
    fn missing_prefix_yields_an_empty_root() {
        let entries = [file("etc/passwd", b"root")];
        let fs = CpioFs::new("missing", &entries).unwrap();
        let root = fs.root();
        assert_eq!(root.ino(), Ino::new(1));
        let entries = root.readdir().unwrap();
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, [".", ".."]);
        assert_eq!(root.lookup("etc").err().unwrap(), KernelError::NotFound);
    }

    #[test]
    fn inode_numbers_follow_sorted_paths_and_cache_ids_are_scoped() {
        let entries = [file("b", b"b"), file("a", b"a"), dir("c")];
        let first = CpioFs::new("", &entries).unwrap();
        let second = CpioFs::new("", &entries).unwrap();

        assert_eq!(first.root().ino(), Ino::new(1));
        assert_eq!(first.root().lookup("a").unwrap().ino(), Ino::new(2));
        assert_eq!(first.root().lookup("b").unwrap().ino(), Ino::new(3));
        assert_eq!(first.root().lookup("c").unwrap().ino(), Ino::new(4));

        let a = first.root().lookup("a").unwrap();
        assert_eq!(a.cache_id(), Some((first.fs_id(), 2)));
        assert_eq!(a.cache_id(), first.root().lookup("a").unwrap().cache_id());
        assert_ne!(
            first.root().cache_id().unwrap().0,
            second.root().cache_id().unwrap().0
        );
        assert_eq!(second.root().lookup("a").unwrap().ino(), Ino::new(2));
    }

    #[test]
    fn invalid_names_and_prefixes_are_rejected() {
        let traversal = [entry("../escape", FILE_MODE, b"x")];
        assert_eq!(
            CpioFs::new("", &traversal).err().unwrap(),
            KernelError::Corrupted
        );

        let empty = [entry("", FILE_MODE, b"")];
        assert_eq!(
            CpioFs::new("", &empty).err().unwrap(),
            KernelError::Corrupted
        );

        let nul = [entry("a\0b", FILE_MODE, b"")];
        assert_eq!(CpioFs::new("", &nul).err().unwrap(), KernelError::Corrupted);

        assert_eq!(
            CpioFs::new("..", &[]).err().unwrap(),
            KernelError::InvalidArgument
        );
    }

    #[test]
    fn filesystem_contract_ignores_source_and_flags() {
        let entries = [file("f", b"x")];
        let fs = CpioFs::new("", &entries).unwrap();
        assert_eq!(fs.name(), "cpio");
        let root = fs.mount("no-source", MountFlags::RDONLY).unwrap();
        assert_eq!(root.ino(), Ino::new(1));
        assert!(root.lookup("f").is_ok());
    }
}
