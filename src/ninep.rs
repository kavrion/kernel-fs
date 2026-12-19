//! 9P2000.L client and read-write filesystem.
//!
//! [`NinePFs`] mounts a 9P share exported by QEMU (`mount_tag=host0`): it
//! negotiates `Tversion`, attaches fid 0 as the root, and exposes the tree as
//! [`Inode`](crate::vfs::Inode) objects. Every operation walks from the
//! persistent root fid into temporary fids, reads metadata with `Tgetattr`,
//! performs the request (`Tread`, `Twrite`, create/mkdir/symlink/link/rename/
//! unlink/setattr) and always clunks the temporary fids.
//!
//! The transport is the [`NinePChannel`] trait: it serializes one
//! request/response pair and owns the virtio queue or socket. Messages and
//! all variable-length fields are bounds-checked; malformed replies become
//! [`KernelError::Corrupted`](kernel_core::KernelError::Corrupted), never a
//! panic. The negotiated msize is capped at [`MAX_MSIZE`], each `Tread` is
//! limited to `msize - header` and each `Twrite` is split into chunks of
//! `msize - 23` bytes.
//!
//! Extended attributes are not implemented and keep returning
//! [`KernelError::NotSupported`](kernel_core::KernelError::NotSupported).
//! Symbolic links are read through `Treadlink`; a write or truncate on a link
//! fails with `EINVAL`.
//!
//! # Rename and cached paths
//!
//! [`NinePInode`] stores the path below the mount root that was used to build
//! it. Rename is executed on the parent with `Trenameat` and does not rewrite
//! handles created before the call: such wrappers keep the old path and their
//! next operation fails with `ENOENT` (or reaches a replacement). The VFS has
//! no dentry cache, so a fresh lookup always resolves the new name.

mod inode;
mod proto;

#[cfg(test)]
mod tests;

pub use self::inode::NinePInode;
pub use self::proto::{MAX_MSIZE, Qid};

use alloc::string::String;
use alloc::sync::Arc;

use kernel_abi::Errno;
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::path;
use crate::vfs::{FileSystem, InodeRef, StatFs, next_fs_id};

use self::proto::{NinePState, ROOT_FID, negotiate};

/// Transport channel that sends one 9P message and returns the response.
///
/// The channel owns its serialization; responses are copied into `response`.
pub trait NinePChannel: Send + Sync {
    fn request(&self, request: &[u8], response: &mut [u8]) -> KernelResult<usize>;
}

/// Shared client state plus the mounted root inode.
///
/// `NinePInode` holds `Arc<NinePState>`, so the filesystem can be dropped
/// after mounting while the root keeps the channel alive. There is no
/// `NinePFs` <-> root cycle.
pub struct NinePFs {
    state: Arc<NinePState>,
    root: InodeRef,
}

impl NinePFs {
    /// Negotiate 9P2000.L, attach `tag` as root and read the root metadata.
    pub fn new(channel: Arc<dyn NinePChannel>, tag: &str) -> KernelResult<Self> {
        let msize = negotiate(&channel)?;
        let state = Arc::new(NinePState::new(channel, next_fs_id(), msize, tag));
        let root_qid = state.attach()?;
        let mut attr = state.getattr(ROOT_FID)?;
        if attr.qid != root_qid {
            attr.qid = root_qid;
        }
        let root: InodeRef = Arc::new(NinePInode::new(&state, String::new(), attr));
        Ok(Self { state, root })
    }

    /// Mounted root inode.
    pub fn root(&self) -> InodeRef {
        Arc::clone(&self.root)
    }

    /// Filesystem instance identifier used in cache keys.
    pub fn fs_id(&self) -> u64 {
        self.state.fs_id()
    }

    /// Negotiated (and capped) message size.
    pub fn msize(&self) -> u32 {
        self.state.msize()
    }

    /// Attach name (QEMU mount tag).
    pub fn tag(&self) -> &str {
        self.state.tag()
    }
}

impl FileSystem for NinePFs {
    fn name(&self) -> &'static str {
        "9p"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Ok(self.root())
    }

    /// Query live capacity through `Tstatfs`.
    fn statfs(&self) -> KernelResult<StatFs> {
        match self.state.statfs() {
            Ok(statfs) => Ok(statfs),
            Err(KernelError::NotSupported) | Err(KernelError::Abi(Errno::ENOSYS)) => Ok(StatFs {
                block_size: 4096,
                name_len: path::MAX_NAME_LEN as u32,
                ..StatFs::default()
            }),
            Err(error) => Err(error),
        }
    }

    /// Flush the export root with `Tfsync`; files are flushed per write by the
    /// server and there is no dirty-fid list in this synchronous client.
    fn sync(&self) -> KernelResult<()> {
        self.state.fsync(ROOT_FID, 0)
    }
}
