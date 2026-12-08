//! Overlay filesystem: read-only lower layer plus writable upper layer.
//!
//! The driver merges two resolved directory trees. Lookups and reads come
//! from the upper layer when it has the entry, otherwise from the lower layer.
//! Mutations always land in the upper layer; writing a lower-only file first
//! copies its data up. Deleting an entry that still exists in the lower layer
//! leaves a whiteout file named `.wh.<name>` in the upper directory.
//!
//! This is deliberately a small overlay: no xattrs, ACLs, opaque directories,
//! redirect directories or metadata copy-up of directories beyond the mode
//! needed to create children. The work directory is validated but unused, and
//! the `.wh.` namespace is reserved in the upper layer.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::path;
use crate::vfs::{DirEntry, FileSystem, FileType, Inode, InodeRef, S_IFDIR};

/// Prefix of upper-layer whiteout files.
pub const WHITEOUT_PREFIX: &str = ".wh.";
/// XOR bit that keeps lower inode numbers distinct from upper ones.
pub const LOWER_INO_FLAG: u64 = 1 << 63;
/// Permissions reported for overlay directories.
const DIR_MODE: u32 = 0o755;
/// Whiteout file permissions; the file is hidden from the merged namespace.
const WHITEOUT_MODE: u32 = 0o600;
/// Chunk size used to copy lower data during copy-up.
const COPY_CHUNK: usize = 512;
/// Root name placeholder.
const ROOT_NAME: &str = "";

/// Lower/upper/work path triple from a mount-data string.
///
/// Kept for callers that parse the textual configuration; mounting consumes
/// resolved [`InodeRef`] roots through [`OverlayFs::new`] instead.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverlayConfig {
    pub lower: String,
    pub upper: String,
    pub work: String,
}

impl OverlayConfig {
    pub fn new(lower: &str, upper: &str, work: &str) -> Self {
        Self {
            lower: String::from(lower),
            upper: String::from(upper),
            work: String::from(work),
        }
    }
}

/// Directory handle used to reach the upper counterpart of a directory.
///
/// Children hold an `Arc` of their parent, so copy-up can create missing
/// upper directories lazily without keeping an `Arc` back to the inode.
struct OverlayDir {
    name: String,
    parent: Option<Arc<OverlayDir>>,
    upper: Arc<SpinLock<Option<InodeRef>>>,
    ino: SpinLock<Ino>,
    readonly: bool,
}

impl OverlayDir {
    fn upper(&self) -> Option<InodeRef> {
        self.upper.lock().clone()
    }

    fn ino(&self) -> Ino {
        *self.ino.lock()
    }

    fn set_upper(&self, upper: &InodeRef) {
        *self.upper.lock() = Some(Arc::clone(upper));
        *self.ino.lock() = upper.ino();
    }

    /// Return this directory's upper inode, copying the directory chain up
    /// when it only exists in the lower layer.
    fn ensure_upper(&self) -> KernelResult<InodeRef> {
        if self.readonly {
            return Err(KernelError::Abi(Errno::EROFS));
        }
        if let Some(upper) = self.upper() {
            return Ok(upper);
        }
        let Some(parent) = &self.parent else {
            return Err(KernelError::InvalidArgument);
        };
        let parent_upper = parent.ensure_upper()?;
        if let Some(existing) = optional_lookup(&parent_upper, &self.name)? {
            if !existing.file_type().is_dir() {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
            self.set_upper(&existing);
            return Ok(existing);
        }
        match parent_upper.mkdir(&self.name, Mode::new(DIR_MODE)) {
            Ok(upper) => {
                self.set_upper(&upper);
                Ok(upper)
            }
            Err(KernelError::AlreadyExists) => {
                let existing = parent_upper.lookup(&self.name)?;
                if !existing.file_type().is_dir() {
                    return Err(KernelError::Abi(Errno::ENOTDIR));
                }
                self.set_upper(&existing);
                Ok(existing)
            }
            Err(error) => Err(error),
        }
    }
}

/// One merged overlay inode.
struct OverlayInode {
    name: String,
    lower: Option<InodeRef>,
    upper: Arc<SpinLock<Option<InodeRef>>>,
    parent: Option<Arc<OverlayDir>>,
    dir: Option<Arc<OverlayDir>>,
    readonly: bool,
}

impl OverlayInode {
    fn new(
        name: &str,
        upper: Option<InodeRef>,
        lower: Option<InodeRef>,
        parent: Option<Arc<OverlayDir>>,
        readonly: bool,
    ) -> KernelResult<Self> {
        let Some(source) = upper.as_ref().or(lower.as_ref()) else {
            return Err(KernelError::NotFound);
        };
        let file_type = source.file_type();
        let ino = effective_ino(upper.as_ref(), lower.as_ref());
        let cell = Arc::new(SpinLock::new(upper));
        let dir = if file_type.is_dir() {
            Some(Arc::new(OverlayDir {
                name: String::from(name),
                parent: parent.clone(),
                upper: Arc::clone(&cell),
                ino: SpinLock::new(ino),
                readonly,
            }))
        } else {
            None
        };
        Ok(Self {
            name: String::from(name),
            lower,
            upper: cell,
            parent,
            dir,
            readonly,
        })
    }

    fn upper(&self) -> Option<InodeRef> {
        self.upper.lock().clone()
    }

    fn dir(&self) -> KernelResult<&Arc<OverlayDir>> {
        self.dir.as_ref().ok_or(KernelError::Abi(Errno::ENOTDIR))
    }

    /// Upper directory for this inode, copying it up when necessary.
    fn upper_dir(&self) -> KernelResult<InodeRef> {
        if self.readonly {
            return Err(KernelError::Abi(Errno::EROFS));
        }
        self.dir()?.ensure_upper()
    }

    /// Look up a child in the lower layer only.
    fn lower_lookup(&self, name: &str) -> KernelResult<Option<InodeRef>> {
        match &self.lower {
            Some(lower) if lower.file_type().is_dir() => optional_lookup(lower, name),
            _ => Ok(None),
        }
    }

    fn whiteout(&self, upper_dir: &InodeRef, name: &str) -> KernelResult<()> {
        let Some(whiteout) = whiteout_for(name)? else {
            return Err(KernelError::Abi(Errno::ENAMETOOLONG));
        };
        match upper_dir.create(&whiteout, Mode::new(WHITEOUT_MODE)) {
            Ok(_) => Ok(()),
            Err(KernelError::AlreadyExists) => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn is_hidden(&self, upper_dir: &InodeRef, name: &str) -> KernelResult<bool> {
        let Some(whiteout) = whiteout_for(name)? else {
            return Ok(false);
        };
        Ok(optional_lookup(upper_dir, &whiteout)?.is_some())
    }

    /// Copy a lower file into the upper parent and cache the new inode.
    fn copy_up(&self) -> KernelResult<InodeRef> {
        if self.readonly {
            return Err(KernelError::Abi(Errno::EROFS));
        }
        if let Some(upper) = self.upper() {
            return Ok(upper);
        }
        let Some(lower) = &self.lower else {
            return Err(KernelError::NotFound);
        };
        if lower.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        if !matches!(lower.file_type(), FileType::File) {
            return Err(KernelError::NotSupported);
        }
        let Some(parent) = &self.parent else {
            return Err(KernelError::InvalidArgument);
        };
        let parent_upper = parent.ensure_upper()?;
        if let Some(existing) = optional_lookup(&parent_upper, &self.name)? {
            if existing.file_type().is_dir() {
                return Err(KernelError::Abi(Errno::EISDIR));
            }
            *self.upper.lock() = Some(Arc::clone(&existing));
            return Ok(existing);
        }
        let upper = parent_upper.create(&self.name, Mode::new(lower.mode().get() & 0o7777))?;
        copy_data(lower, &upper)?;
        *self.upper.lock() = Some(Arc::clone(&upper));
        Ok(upper)
    }

    fn create_entry(&self, name: &str, mode: Mode, dir: bool) -> KernelResult<InodeRef> {
        validate_new_name(name)?;
        let upper_dir = self.upper_dir()?;
        match self.lookup(name) {
            Ok(_) => return Err(KernelError::AlreadyExists),
            Err(KernelError::NotFound) => {}
            Err(error) => return Err(error),
        }
        if let Some(whiteout) = whiteout_for(name)? {
            match upper_dir.unlink(&whiteout) {
                Ok(()) | Err(KernelError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        let upper = if dir {
            upper_dir.mkdir(name, Mode::new(DIR_MODE))?
        } else {
            upper_dir.create(name, mode)?
        };
        Ok(Arc::new(Self::new(
            name,
            Some(upper),
            None,
            Some(Arc::clone(self.dir()?)),
            self.readonly,
        )?))
    }
}

impl Inode for OverlayInode {
    fn ino(&self) -> Ino {
        effective_ino(self.upper().as_ref(), self.lower.as_ref())
    }

    fn mode(&self) -> Mode {
        match self.upper() {
            Some(upper) if upper.file_type().is_dir() => Mode::new(S_IFDIR | DIR_MODE),
            Some(upper) => upper.mode(),
            None => match self.lower.as_ref() {
                Some(lower) if lower.file_type().is_dir() => Mode::new(S_IFDIR | DIR_MODE),
                Some(lower) => lower.mode(),
                None => Mode::new(0),
            },
        }
    }

    fn size(&self) -> u64 {
        match self.upper() {
            Some(upper) => upper.size(),
            None => self.lower.as_ref().map_or(0, |lower| lower.size()),
        }
    }

    fn file_type(&self) -> FileType {
        match self.upper() {
            Some(upper) => upper.file_type(),
            None => self
                .lower
                .as_ref()
                .map_or(FileType::Unknown, |lower| lower.file_type()),
        }
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        let dir = self.dir()?;
        path::validate_name(name)?;
        if let Some(upper) = dir.upper() {
            if let Some(whiteout) = whiteout_for(name)?
                && optional_lookup(&upper, &whiteout)?.is_some()
            {
                return Err(KernelError::NotFound);
            }
            if let Some(child) = optional_lookup(&upper, name)? {
                // Upper `.wh.*` entries are internal metadata, never visible.
                if name.starts_with(WHITEOUT_PREFIX) {
                    return Err(KernelError::NotFound);
                }
                let lower = self.lower_lookup(name)?;
                return Ok(Arc::new(Self::new(
                    name,
                    Some(child),
                    lower,
                    Some(Arc::clone(dir)),
                    self.readonly,
                )?));
            }
        }
        match self.lower_lookup(name)? {
            Some(lower) => Ok(Arc::new(Self::new(
                name,
                None,
                Some(lower),
                Some(Arc::clone(dir)),
                self.readonly,
            )?)),
            None => Err(KernelError::NotFound),
        }
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        let dir = self.dir()?;
        let own_ino = self.ino();
        let parent_ino = dir.parent.as_ref().map_or(own_ino, |parent| parent.ino());
        let mut lower_entries = BTreeMap::new();
        let mut upper_entries = BTreeMap::new();
        let mut hidden = BTreeSet::new();
        if let Some(upper) = dir.upper() {
            for entry in upper.readdir()? {
                if entry.name == "." || entry.name == ".." {
                    continue;
                }
                if let Some(rest) = entry.name.strip_prefix(WHITEOUT_PREFIX) {
                    hidden.insert(String::from(rest));
                    continue;
                }
                upper_entries.insert(entry.name.clone(), entry);
            }
        }
        if let Some(lower) = &self.lower
            && lower.file_type().is_dir()
        {
            for entry in lower.readdir()? {
                if entry.name == "." || entry.name == ".." {
                    continue;
                }
                if hidden.contains(&entry.name) || upper_entries.contains_key(&entry.name) {
                    continue;
                }
                lower_entries.insert(
                    entry.name.clone(),
                    DirEntry::new(
                        entry.name,
                        Ino::new(entry.ino.get() ^ LOWER_INO_FLAG),
                        entry.file_type,
                    ),
                );
            }
        }
        let mut merged = lower_entries;
        for (name, entry) in upper_entries {
            if hidden.contains(&name) {
                continue;
            }
            merged.insert(name, entry);
        }
        let mut entries = Vec::with_capacity(merged.len() + 2);
        entries.push(DirEntry::new(String::from("."), own_ino, FileType::Dir));
        entries.push(DirEntry::new(String::from(".."), parent_ino, FileType::Dir));
        entries.extend(merged.into_values());
        Ok(entries)
    }

    fn create(&self, name: &str, mode: Mode) -> KernelResult<InodeRef> {
        self.create_entry(name, mode, false)
    }

    fn mkdir(&self, name: &str, mode: Mode) -> KernelResult<InodeRef> {
        self.create_entry(name, mode, true)
    }

    fn unlink(&self, name: &str) -> KernelResult<()> {
        validate_new_name(name)?;
        let upper_dir = self.upper_dir()?;
        if self.is_hidden(&upper_dir, name)? {
            return Err(KernelError::NotFound);
        }
        let upper = optional_lookup(&upper_dir, name)?;
        let lower = self.lower_lookup(name)?;
        if upper.is_none() && lower.is_none() {
            return Err(KernelError::NotFound);
        }
        if lower.is_some() && whiteout_for(name)?.is_none() {
            return Err(KernelError::Abi(Errno::ENAMETOOLONG));
        }
        if let Some(upper) = &upper {
            if upper.file_type().is_dir() {
                return Err(KernelError::Abi(Errno::EISDIR));
            }
            upper_dir.unlink(name)?;
        } else if lower
            .as_ref()
            .is_some_and(|lower| lower.file_type().is_dir())
        {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        if lower.is_some() {
            self.whiteout(&upper_dir, name)?;
        }
        Ok(())
    }

    fn rmdir(&self, name: &str) -> KernelResult<()> {
        validate_new_name(name)?;
        let upper_dir = self.upper_dir()?;
        if self.is_hidden(&upper_dir, name)? {
            return Err(KernelError::NotFound);
        }
        let upper = optional_lookup(&upper_dir, name)?;
        let lower = self.lower_lookup(name)?;
        if upper.is_none() && lower.is_none() {
            return Err(KernelError::NotFound);
        }
        if lower.is_some() && whiteout_for(name)?.is_none() {
            return Err(KernelError::Abi(Errno::ENAMETOOLONG));
        }
        if let Some(upper) = &upper {
            if !upper.file_type().is_dir() {
                return Err(KernelError::Abi(Errno::ENOTDIR));
            }
        } else if !lower
            .as_ref()
            .is_some_and(|lower| lower.file_type().is_dir())
        {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        let child = Arc::new(Self::new(
            name,
            upper.clone(),
            lower.clone(),
            Some(Arc::clone(self.dir()?)),
            self.readonly,
        )?);
        let entries = child.readdir()?;
        if entries
            .iter()
            .any(|entry| entry.name != "." && entry.name != "..")
        {
            return Err(KernelError::Abi(Errno::ENOTEMPTY));
        }
        if let Some(upper) = &upper {
            // Remove whiteout bookkeeping files so the underlying rmdir sees
            // an empty directory.
            for entry in upper.readdir()? {
                if entry.name.starts_with(WHITEOUT_PREFIX) {
                    match upper.unlink(&entry.name) {
                        Ok(()) | Err(KernelError::NotFound) => {}
                        Err(error) => return Err(error),
                    }
                }
            }
            upper_dir.rmdir(name)?;
        }
        if lower.is_some() {
            self.whiteout(&upper_dir, name)?;
        }
        Ok(())
    }

    fn read(&self, offset: u64, buffer: &mut [u8]) -> KernelResult<usize> {
        if self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        match self.upper() {
            Some(upper) => upper.read(offset, buffer),
            None => self
                .lower
                .as_ref()
                .ok_or(KernelError::NotFound)?
                .read(offset, buffer),
        }
    }

    fn write(&self, offset: u64, data: &[u8]) -> KernelResult<usize> {
        match self.file_type() {
            FileType::File => {}
            FileType::Dir => return Err(KernelError::Abi(Errno::EISDIR)),
            _ => return Err(KernelError::NotSupported),
        }
        self.copy_up()?.write(offset, data)
    }

    fn truncate(&self, size: u64) -> KernelResult<()> {
        match self.file_type() {
            FileType::File => {}
            FileType::Dir => return Err(KernelError::Abi(Errno::EISDIR)),
            _ => return Err(KernelError::NotSupported),
        }
        self.copy_up()?.truncate(size)
    }
}

/// A lower/upper/work overlay instance.
pub struct OverlayFs {
    lower: InodeRef,
    upper: InodeRef,
    work: InodeRef,
}

impl OverlayFs {
    /// Build an overlay over three already-resolved directories.
    ///
    /// All three roots must be directories; otherwise the call fails with
    /// `ENOTDIR`. The work directory is validated for future atomic copy-up
    /// support but is not used by the current implementation.
    pub fn new(lower: InodeRef, upper: InodeRef, work: InodeRef) -> KernelResult<Self> {
        require_dir(&lower)?;
        require_dir(&upper)?;
        require_dir(&work)?;
        Ok(Self { lower, upper, work })
    }

    pub fn lower(&self) -> &InodeRef {
        &self.lower
    }

    pub fn upper(&self) -> &InodeRef {
        &self.upper
    }

    pub fn work(&self) -> &InodeRef {
        &self.work
    }
}

impl FileSystem for OverlayFs {
    fn name(&self) -> &'static str {
        "overlay"
    }

    fn mount(&self, _source: &str, flags: MountFlags) -> KernelResult<InodeRef> {
        let readonly = flags.contains(MountFlags::RDONLY);
        let lower = Some(Arc::clone(&self.lower));
        let upper = if readonly {
            None
        } else {
            Some(Arc::clone(&self.upper))
        };
        let ino = effective_ino(upper.as_ref(), lower.as_ref());
        let cell = Arc::new(SpinLock::new(upper));
        let dir = Arc::new(OverlayDir {
            name: String::from(ROOT_NAME),
            parent: None,
            upper: Arc::clone(&cell),
            ino: SpinLock::new(ino),
            readonly,
        });
        Ok(Arc::new(OverlayInode {
            name: String::from(ROOT_NAME),
            lower,
            upper: cell,
            parent: None,
            dir: Some(dir),
            readonly,
        }))
    }
}

fn require_dir(inode: &InodeRef) -> KernelResult<()> {
    if inode.file_type().is_dir() {
        Ok(())
    } else {
        Err(KernelError::Abi(Errno::ENOTDIR))
    }
}

fn optional_lookup(inode: &InodeRef, name: &str) -> KernelResult<Option<InodeRef>> {
    match inode.lookup(name) {
        Ok(child) => Ok(Some(child)),
        Err(KernelError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

fn effective_ino(upper: Option<&InodeRef>, lower: Option<&InodeRef>) -> Ino {
    if let Some(upper) = upper {
        upper.ino()
    } else if let Some(lower) = lower {
        Ino::new(lower.ino().get() ^ LOWER_INO_FLAG)
    } else {
        Ino::new(LOWER_INO_FLAG)
    }
}

fn whiteout_for(name: &str) -> KernelResult<Option<String>> {
    if name.len() + WHITEOUT_PREFIX.len() > path::MAX_NAME_LEN {
        return Ok(None);
    }
    let mut whiteout = String::with_capacity(WHITEOUT_PREFIX.len() + name.len());
    whiteout.push_str(WHITEOUT_PREFIX);
    whiteout.push_str(name);
    Ok(Some(whiteout))
}

fn validate_new_name(name: &str) -> KernelResult<()> {
    path::validate_name(name)?;
    if name.starts_with(WHITEOUT_PREFIX) {
        return Err(KernelError::InvalidArgument);
    }
    Ok(())
}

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

#[cfg(test)]
mod tests;
