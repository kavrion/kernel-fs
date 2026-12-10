//! 9P2000.L client and read-only filesystem.
//!
//! [`NinePFs`] mounts a 9P share exported by QEMU (`mount_tag=host0`): it
//! negotiates `Tversion`, attaches fid 0 as the root, and exposes the tree as
//! immutable [`Inode`] objects. Every operation walks from the persistent root
//! fid into a temporary fid, reads metadata with `Tgetattr`, performs the
//! request (`Tread`, directory reads) and always clunks the temporary fid.
//!
//! The transport is the [`NinePChannel`] trait: it serializes one
//! request/response pair and owns the virtio queue or socket. Messages and
//! all variable-length fields are bounds-checked; malformed replies become
//! [`KernelError::Corrupted`], never a panic. The negotiated msize is capped
//! at [`MAX_MSIZE`] and each `Tread` is limited to `msize - header`.
//!
//! Writes, truncation, links, xattrs and metadata updates are outside this
//! read-only client and return [`KernelError::NotSupported`].

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::path;
use crate::vfs::{CacheId, DirEntry, FileSystem, FileType, Inode, InodeRef, StatFs, next_fs_id};

/// Maximum message size accepted by this client.
pub const MAX_MSIZE: u32 = 8192;
/// Smallest negotiated msize; enough for headers and one dirent.
const MIN_MSIZE: u32 = 512;
/// 9P message header: `size:u32, type:u8, tag:u16`.
const IOHDRSZ: usize = 7;
/// Tag used by this synchronous, one-request-at-a-time client.
const REQUEST_TAG: u16 = 0;
/// `NOFID`: sent as the attach `afid`.
const NOFID: u32 = u32::MAX;
/// Persistent root fid.
const ROOT_FID: u32 = 0;
/// Names per `Twalk`; the 9P2000.L limit.
const MAX_WALK: usize = 16;
/// `O_RDONLY` in the 9P2000.L (Linux open flags) encoding.
const O_RDONLY: u32 = 0;
/// `P9_GETATTR_BASIC`: mode, nlink, uid, gid, rdev, times, ino and size.
const GETATTR_BASIC: u64 = 0x7ff;

const VERSION: &str = "9P2000.L";
const TVERSION: u8 = 100;
const RVERSION: u8 = 101;
const TATTACH: u8 = 104;
const RATTACH: u8 = 105;
const RLERROR: u8 = 7;
const TWALK: u8 = 110;
const RWALK: u8 = 111;
const TLOPEN: u8 = 112;
const RLOPEN: u8 = 113;
const TREAD: u8 = 116;
const RREAD: u8 = 117;
const TREADDIR: u8 = 40;
const RREADDIR: u8 = 41;
const TCLUNK: u8 = 120;
const RCLUNK: u8 = 121;
const TGETATTR: u8 = 24;
const RGETATTR: u8 = 25;

/// Qid type bit for directories.
const QT_DIR: u8 = 0x80;
/// Qid type bit for symbolic links.
const QT_SYMLINK: u8 = 0x02;

/// 9P qid: a filesystem-wide object identity plus type/version flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Qid {
    /// Qid type bits (`QT_DIR`, `QT_SYMLINK`, ...).
    pub qtype: u8,
    /// Version counter used for cache invalidation.
    pub version: u32,
    /// Unique object identifier (the inode number).
    pub path: u64,
}

/// Transport channel that sends one 9P message and returns the response.
///
/// The channel owns its serialization; responses are copied into `response`.
pub trait NinePChannel: Send + Sync {
    fn request(&self, request: &[u8], response: &mut [u8]) -> KernelResult<usize>;
}

struct NinePState {
    channel: Arc<dyn NinePChannel>,
    fs_id: u64,
    msize: u32,
    next_fid: AtomicU32,
    tag: String,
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
        let state = Arc::new(NinePState {
            channel,
            fs_id: next_fs_id(),
            msize,
            next_fid: AtomicU32::new(1),
            tag: String::from(tag),
        });
        let root_qid = state.attach()?;
        let attr = state.getattr(ROOT_FID)?;
        let root: InodeRef = Arc::new(NinePInode {
            state: Arc::clone(&state),
            path: String::new(),
            qid: root_qid,
            mode: Mode::new(attr.mode),
            size: attr.size,
        });
        Ok(Self { state, root })
    }

    /// Mounted root inode.
    pub fn root(&self) -> InodeRef {
        Arc::clone(&self.root)
    }

    /// Filesystem instance identifier used in cache keys.
    pub fn fs_id(&self) -> u64 {
        self.state.fs_id
    }

    /// Negotiated (and capped) message size.
    pub fn msize(&self) -> u32 {
        self.state.msize
    }

    /// Attach name (QEMU mount tag).
    pub fn tag(&self) -> &str {
        &self.state.tag
    }
}

impl FileSystem for NinePFs {
    fn name(&self) -> &'static str {
        "9p"
    }

    fn mount(&self, _source: &str, _flags: MountFlags) -> KernelResult<InodeRef> {
        Ok(self.root())
    }

    /// The 9P protocol has no portable capacity information in this client.
    fn statfs(&self) -> KernelResult<StatFs> {
        Ok(StatFs {
            block_size: 4096,
            name_len: path::MAX_NAME_LEN as u32,
            ..StatFs::default()
        })
    }
}

/// One read-only 9P inode identified by its path below the mount root.
pub struct NinePInode {
    state: Arc<NinePState>,
    path: String,
    qid: Qid,
    mode: Mode,
    size: u64,
}

impl NinePInode {
    /// Qid returned by the attach or getattr that produced this inode.
    pub fn qid(&self) -> Qid {
        self.qid
    }

    /// Relative path below the mount root (empty for the root).
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Filesystem instance identifier shared with [`NinePFs`].
    pub fn fs_id(&self) -> u64 {
        self.state.fs_id
    }

    fn new(state: &Arc<NinePState>, path: String, attr: Attr) -> Self {
        Self {
            state: Arc::clone(state),
            path,
            qid: attr.qid,
            mode: Mode::new(attr.mode),
            size: attr.size,
        }
    }
}

impl Inode for NinePInode {
    fn ino(&self) -> Ino {
        Ino::new(self.qid.path)
    }

    fn mode(&self) -> Mode {
        self.mode
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn file_type(&self) -> FileType {
        FileType::from_mode(self.mode)
    }

    fn cache_id(&self) -> Option<CacheId> {
        None
    }

    fn cache_sharable(&self) -> bool {
        false
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        if !self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        path::validate_name(name)?;
        let child = join_path(&self.path, name);
        let fid = self.state.walk_path(&child)?;
        let attr = self.state.getattr(fid.fid())?;
        Ok(Arc::new(Self::new(&self.state, child, attr)))
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        if !self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        let fid = self.state.walk_path(&self.path)?;
        self.state.open(fid.fid())?;
        let max = self.state.max_read();
        let mut offset = 0u64;
        let mut entries = Vec::new();
        loop {
            let data = self.state.readdir_chunk(fid.fid(), offset, max)?;
            if data.is_empty() {
                break;
            }
            let Some(next) = parse_dirents(&data, &mut entries)? else {
                break;
            };
            if next == offset {
                return Err(KernelError::Corrupted);
            }
            offset = next;
        }
        Ok(entries)
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        if self.file_type().is_dir() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let fid = self.state.walk_path(&self.path)?;
        self.state.open(fid.fid())?;
        let max = self.state.max_read() as usize;
        let mut total = 0usize;
        while total < buf.len() {
            let off = offset
                .checked_add(total as u64)
                .ok_or(KernelError::Abi(Errno::EOVERFLOW))?;
            let want = core::cmp::min(buf.len() - total, max);
            let data = self.state.read_chunk(fid.fid(), off, want as u32)?;
            if data.is_empty() {
                break;
            }
            let dst = buf
                .get_mut(total..total + data.len())
                .ok_or(KernelError::Corrupted)?;
            dst.copy_from_slice(&data);
            total += data.len();
        }
        Ok(total)
    }

    fn get_xattr(&self, _name: &str) -> KernelResult<Arc<[u8]>> {
        Err(KernelError::NotSupported)
    }

    fn set_xattr(&self, _name: &str, _value: &[u8], _flags: u32) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }

    fn list_xattrs(&self) -> KernelResult<Vec<String>> {
        Err(KernelError::NotSupported)
    }

    fn remove_xattr(&self, _name: &str) -> KernelResult<()> {
        Err(KernelError::NotSupported)
    }
}

struct Attr {
    qid: Qid,
    mode: u32,
    size: u64,
}

impl NinePState {
    fn call(&self, request: &[u8]) -> KernelResult<Vec<u8>> {
        transact(&*self.channel, request, self.msize)
    }

    fn alloc_fid(&self) -> KernelResult<u32> {
        let fid = self.next_fid.fetch_add(1, Ordering::Relaxed);
        if fid == 0 || fid == NOFID {
            return Err(KernelError::NoMemory);
        }
        Ok(fid)
    }

    fn max_read(&self) -> u32 {
        self.msize - (IOHDRSZ as u32 + 4)
    }

    fn attach(&self) -> KernelResult<Qid> {
        let mut w = Writer::new(TATTACH);
        w.u32(ROOT_FID);
        w.u32(NOFID);
        w.string("root")?;
        w.string(&self.tag)?;
        w.u32(0);
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, RATTACH)?;
        let qid = r.qid()?;
        r.done()?;
        Ok(qid)
    }

    fn getattr(&self, fid: u32) -> KernelResult<Attr> {
        let mut w = Writer::new(TGETATTR);
        w.u32(fid);
        w.u64(GETATTR_BASIC);
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, RGETATTR)?;
        r.u64()?;
        let qid = r.qid()?;
        let mode = r.u32()?;
        r.u32()?;
        r.u32()?;
        r.u64()?;
        r.u64()?;
        let size = r.u64()?;
        for _ in 0..12 {
            r.u64()?;
        }
        r.done()?;
        Ok(Attr { qid, mode, size })
    }

    fn open(&self, fid: u32) -> KernelResult<Qid> {
        let mut w = Writer::new(TLOPEN);
        w.u32(fid);
        w.u32(O_RDONLY);
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, RLOPEN)?;
        let qid = r.qid()?;
        r.u32()?;
        r.done()?;
        Ok(qid)
    }

    fn read_chunk(&self, fid: u32, offset: u64, count: u32) -> KernelResult<Vec<u8>> {
        self.read_message(TREAD, RREAD, fid, offset, count)
    }

    fn readdir_chunk(&self, fid: u32, offset: u64, count: u32) -> KernelResult<Vec<u8>> {
        self.read_message(TREADDIR, RREADDIR, fid, offset, count)
    }

    fn read_message(
        &self,
        request_type: u8,
        response_type: u8,
        fid: u32,
        offset: u64,
        count: u32,
    ) -> KernelResult<Vec<u8>> {
        let mut w = Writer::new(request_type);
        w.u32(fid);
        w.u64(offset);
        w.u32(count);
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, response_type)?;
        let len = r.u32()? as usize;
        if len > count as usize {
            return Err(KernelError::Corrupted);
        }
        let data = r.bytes(len)?.to_vec();
        r.done()?;
        Ok(data)
    }

    fn clunk(&self, fid: u32) -> KernelResult<()> {
        let mut w = Writer::new(TCLUNK);
        w.u32(fid);
        let response = self.call(&w.finish()?)?;
        let r = expect(&response, RCLUNK)?;
        r.done()
    }

    fn walk_path(&self, path: &str) -> KernelResult<TempFid<'_>> {
        let parts = split_path(path)?;
        if parts.is_empty() {
            return self.walk_step(ROOT_FID, &[]);
        }
        let mut current: Option<TempFid<'_>> = None;
        for chunk in parts.chunks(MAX_WALK) {
            let from = current.as_ref().map_or(ROOT_FID, TempFid::fid);
            current = Some(self.walk_step(from, chunk)?);
        }
        current.ok_or(KernelError::Corrupted)
    }

    fn walk_step(&self, from: u32, names: &[&str]) -> KernelResult<TempFid<'_>> {
        if names.len() > MAX_WALK {
            return Err(KernelError::InvalidArgument);
        }
        let newfid = self.alloc_fid()?;
        let mut guard = TempFid {
            state: self,
            fid: newfid,
            armed: true,
        };
        let mut w = Writer::new(TWALK);
        w.u32(from);
        w.u32(newfid);
        w.u16(names.len() as u16);
        for name in names {
            if let Err(error) = w.string(name) {
                guard.armed = false;
                return Err(error);
            }
        }
        let response = self.call(&w.finish()?)?;
        let mut r = Reader::new(&response);
        r.u32()?;
        let kind = r.u8()?;
        r.u16()?;
        if kind == RLERROR {
            let code = r.u32()?;
            r.done()?;
            guard.armed = false;
            return Err(map_errno(code));
        }
        if kind != RWALK {
            return Err(KernelError::Corrupted);
        }
        let nwqid = r.u16()? as usize;
        if nwqid > names.len() {
            return Err(KernelError::Corrupted);
        }
        for _ in 0..nwqid {
            r.qid()?;
        }
        r.done()?;
        if names.is_empty() {
            return if nwqid == 0 {
                Ok(guard)
            } else {
                Err(KernelError::Corrupted)
            };
        }
        if nwqid == 0 {
            guard.armed = false;
            return Err(KernelError::Abi(Errno::ENOENT));
        }
        if nwqid < names.len() {
            return Err(KernelError::Abi(Errno::ENOENT));
        }
        Ok(guard)
    }
}

/// Owned temporary fid; dropping it sends `Tclunk`.
struct TempFid<'a> {
    state: &'a NinePState,
    fid: u32,
    armed: bool,
}

impl TempFid<'_> {
    fn fid(&self) -> u32 {
        self.fid
    }
}

impl Drop for TempFid<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.state.clunk(self.fid);
        }
    }
}

fn negotiate(channel: &Arc<dyn NinePChannel>) -> KernelResult<u32> {
    let mut w = Writer::new(TVERSION);
    w.u32(MAX_MSIZE);
    w.string(VERSION)?;
    let request = w.finish()?;
    let response = transact(&**channel, &request, MAX_MSIZE)?;
    let mut r = expect(&response, RVERSION)?;
    let server_msize = r.u32()?;
    let version = r.string()?;
    r.done()?;
    if version != VERSION {
        return Err(KernelError::NotSupported);
    }
    let msize = server_msize.min(MAX_MSIZE);
    if msize < MIN_MSIZE {
        return Err(KernelError::Corrupted);
    }
    Ok(msize)
}

fn transact(channel: &dyn NinePChannel, request: &[u8], msize: u32) -> KernelResult<Vec<u8>> {
    if request.len() > msize as usize {
        return Err(KernelError::InvalidArgument);
    }
    let mut response = vec![0u8; msize as usize];
    let len = channel.request(request, &mut response)?;
    if len < IOHDRSZ || len > response.len() {
        return Err(KernelError::Corrupted);
    }
    let mut r = Reader::new(&response[..len]);
    let size = r.u32()? as usize;
    if size < IOHDRSZ || size > len {
        return Err(KernelError::Corrupted);
    }
    response.truncate(size);
    Ok(response)
}

fn expect<'a>(data: &'a [u8], expected: u8) -> KernelResult<Reader<'a>> {
    let mut r = Reader::new(data);
    r.u32()?;
    let kind = r.u8()?;
    r.u16()?;
    if kind == RLERROR {
        let code = r.u32()?;
        r.done()?;
        return Err(map_errno(code));
    }
    if kind != expected {
        return Err(KernelError::Corrupted);
    }
    Ok(r)
}

fn map_errno(code: u32) -> KernelError {
    let Ok(code) = i32::try_from(code) else {
        return KernelError::Io;
    };
    match Errno::from_i32(code) {
        Some(errno) => KernelError::Abi(errno),
        None => KernelError::Io,
    }
}

fn split_path(path: &str) -> KernelResult<Vec<&str>> {
    if path.len() > path::MAX_PATH_LEN {
        return Err(KernelError::Abi(Errno::ENAMETOOLONG));
    }
    if path.is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = Vec::new();
    for component in path.split('/') {
        path::validate_name(component)?;
        parts.push(component);
    }
    if parts.len() > path::MAX_DEPTH {
        return Err(KernelError::Abi(Errno::ELOOP));
    }
    Ok(parts)
}

fn join_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        return String::from(name);
    }
    let mut path = String::with_capacity(parent.len() + 1 + name.len());
    path.push_str(parent);
    path.push('/');
    path.push_str(name);
    path
}

fn parse_dirents(data: &[u8], entries: &mut Vec<DirEntry>) -> KernelResult<Option<u64>> {
    let mut r = Reader::new(data);
    let mut last = None;
    while r.remaining() > 0 {
        let qid = r.qid()?;
        let offset = r.u64()?;
        last = Some(offset);
        let dtype = r.u8()?;
        let name = r.string()?;
        if name.is_empty()
            || name.len() > path::MAX_NAME_LEN
            || name.contains('/')
            || name.as_bytes().contains(&0)
        {
            return Err(KernelError::Corrupted);
        }
        entries.push(DirEntry::new(
            String::from(name),
            Ino::new(qid.path),
            dirent_type(dtype, qid.qtype),
        ));
    }
    Ok(last)
}

fn dirent_type(dtype: u8, qid_type: u8) -> FileType {
    match dtype {
        1 => FileType::Fifo,
        2 => FileType::CharDevice,
        4 => FileType::Dir,
        6 => FileType::BlockDevice,
        8 => FileType::File,
        10 => FileType::Symlink,
        12 => FileType::Socket,
        _ if qid_type & QT_DIR != 0 => FileType::Dir,
        _ if qid_type & QT_SYMLINK != 0 => FileType::Symlink,
        _ => FileType::File,
    }
}

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn new(kind: u8) -> Self {
        let mut buf = vec![0u8; IOHDRSZ];
        if let Some(slot) = buf.get_mut(4) {
            *slot = kind;
        }
        if let Some(slot) = buf.get_mut(5..7) {
            slot.copy_from_slice(&REQUEST_TAG.to_le_bytes());
        }
        Self { buf }
    }

    #[cfg(test)]
    fn u8(&mut self, value: u8) {
        self.buf.push(value);
    }

    fn u16(&mut self, value: u16) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    #[cfg(test)]
    fn qid(&mut self, qid: Qid) {
        self.u8(qid.qtype);
        self.u32(qid.version);
        self.u64(qid.path);
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    fn string(&mut self, value: &str) -> KernelResult<()> {
        let len = u16::try_from(value.len()).map_err(|_| KernelError::InvalidArgument)?;
        self.u16(len);
        self.bytes(value.as_bytes());
        Ok(())
    }

    fn finish(mut self) -> KernelResult<Vec<u8>> {
        let size = u32::try_from(self.buf.len()).map_err(|_| KernelError::InvalidArgument)?;
        let header = self.buf.get_mut(0..4).ok_or(KernelError::Corrupted)?;
        header.copy_from_slice(&size.to_le_bytes());
        Ok(self.buf)
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn bytes(&mut self, len: usize) -> KernelResult<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or(KernelError::Corrupted)?;
        let bytes = self.data.get(self.pos..end).ok_or(KernelError::Corrupted)?;
        self.pos = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> KernelResult<u8> {
        self.bytes(1)?
            .first()
            .copied()
            .ok_or(KernelError::Corrupted)
    }

    fn u16(&mut self) -> KernelResult<u16> {
        let bytes = self.bytes(2)?;
        let array: [u8; 2] = bytes.try_into().map_err(|_| KernelError::Corrupted)?;
        Ok(u16::from_le_bytes(array))
    }

    fn u32(&mut self) -> KernelResult<u32> {
        let bytes = self.bytes(4)?;
        let array: [u8; 4] = bytes.try_into().map_err(|_| KernelError::Corrupted)?;
        Ok(u32::from_le_bytes(array))
    }

    fn u64(&mut self) -> KernelResult<u64> {
        let bytes = self.bytes(8)?;
        let array: [u8; 8] = bytes.try_into().map_err(|_| KernelError::Corrupted)?;
        Ok(u64::from_le_bytes(array))
    }

    fn string(&mut self) -> KernelResult<&'a str> {
        let len = self.u16()? as usize;
        core::str::from_utf8(self.bytes(len)?).map_err(|_| KernelError::Corrupted)
    }

    fn qid(&mut self) -> KernelResult<Qid> {
        Ok(Qid {
            qtype: self.u8()?,
            version: self.u32()?,
            path: self.u64()?,
        })
    }

    fn done(&self) -> KernelResult<()> {
        if self.remaining() == 0 {
            Ok(())
        } else {
            Err(KernelError::Corrupted)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;
    use std::sync::Mutex;

    const ROOT: u64 = 1;
    const HELLO: u64 = 2;
    const DIR: u64 = 3;
    const NESTED: u64 = 4;
    const DENIED: u64 = 5;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Fault {
        OversizedVersion,
        TruncatedAttach,
        MalformedWalk,
        GetattrError,
        ReadError,
        MalformedDirent,
        HugeRead,
    }

    struct MockState {
        fids: BTreeMap<u32, u64>,
        reads: Vec<u32>,
        clunks: usize,
        last_walk: usize,
        attach_tag: Option<String>,
        server_msize: u32,
        version: String,
        fault: Option<Fault>,
    }

    #[derive(Clone)]
    struct MockChannel {
        state: Arc<Mutex<MockState>>,
    }

    impl MockChannel {
        fn new() -> Self {
            Self {
                state: Arc::new(Mutex::new(MockState {
                    fids: BTreeMap::new(),
                    reads: Vec::new(),
                    clunks: 0,
                    last_walk: 0,
                    attach_tag: None,
                    server_msize: MAX_MSIZE,
                    version: String::from(VERSION),
                    fault: None,
                })),
            }
        }

        fn set_fault(&self, fault: Option<Fault>) {
            self.state.lock().unwrap().fault = fault;
        }

        fn set_server_msize(&self, msize: u32) {
            self.state.lock().unwrap().server_msize = msize;
        }

        fn set_version(&self, version: &str) {
            self.state.lock().unwrap().version = String::from(version);
        }

        fn active(&self) -> Vec<u32> {
            self.state.lock().unwrap().fids.keys().copied().collect()
        }

        fn clunks(&self) -> usize {
            self.state.lock().unwrap().clunks
        }

        fn last_walk(&self) -> usize {
            self.state.lock().unwrap().last_walk
        }

        fn attach_tag(&self) -> Option<String> {
            self.state.lock().unwrap().attach_tag.clone()
        }

        fn read_counts(&self) -> Vec<u32> {
            self.state.lock().unwrap().reads.clone()
        }
    }

    fn send(mut msg: Vec<u8>, response: &mut [u8], tag: u16) -> KernelResult<usize> {
        if msg.len() > response.len() {
            return Err(KernelError::Corrupted);
        }
        let header = msg.get_mut(5..7).ok_or(KernelError::Corrupted)?;
        header.copy_from_slice(&tag.to_le_bytes());
        response
            .get_mut(..msg.len())
            .ok_or(KernelError::Corrupted)?
            .copy_from_slice(&msg);
        Ok(msg.len())
    }

    fn error_msg(errno: Errno) -> Vec<u8> {
        let mut w = Writer::new(RLERROR);
        w.u32(errno.as_i32() as u32);
        w.finish().unwrap()
    }

    fn node_dir(id: u64) -> bool {
        id == ROOT || id == DIR
    }

    fn node_qid(id: u64) -> Qid {
        Qid {
            qtype: if node_dir(id) { QT_DIR } else { 0 },
            version: 0,
            path: id,
        }
    }

    fn node_mode(id: u64) -> u32 {
        if node_dir(id) { 0o040755 } else { 0o100644 }
    }

    fn node_data(id: u64) -> &'static [u8] {
        match id {
            HELLO => b"hello world\n",
            NESTED => b"nested\n",
            DENIED => b"denied\n",
            _ => b"",
        }
    }

    fn child(id: u64, name: &str) -> Option<u64> {
        match (id, name) {
            (ROOT, "hello.txt") => Some(HELLO),
            (ROOT, "dir") => Some(DIR),
            (ROOT, "denied") => Some(DENIED),
            (DIR, "nested.txt") => Some(NESTED),
            _ => None,
        }
    }

    fn push_dirent(out: &mut Vec<u8>, qid: Qid, offset: u64, dtype: u8, name: &str) {
        out.push(qid.qtype);
        out.extend_from_slice(&qid.version.to_le_bytes());
        out.extend_from_slice(&qid.path.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        out.push(dtype);
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
    }

    fn dir_bytes(id: u64) -> Vec<u8> {
        let mut out = Vec::new();
        let mut offset = 1u64;
        push_dirent(&mut out, node_qid(id), offset, 4, ".");
        offset += 1;
        push_dirent(&mut out, node_qid(ROOT), offset, 4, "..");
        offset += 1;
        let children: &[(u64, u8, &str)] = match id {
            ROOT => &[
                (HELLO, 8, "hello.txt"),
                (DIR, 4, "dir"),
                (DENIED, 8, "denied"),
            ],
            DIR => &[(NESTED, 8, "nested.txt")],
            _ => &[],
        };
        for (child_id, dtype, name) in children {
            push_dirent(&mut out, node_qid(*child_id), offset, *dtype, name);
            offset += 1;
        }
        out
    }

    impl NinePChannel for MockChannel {
        fn request(&self, request: &[u8], response: &mut [u8]) -> KernelResult<usize> {
            let mut state = self.state.lock().unwrap();
            let mut r = Reader::new(request);
            r.u32()?;
            let kind = r.u8()?;
            let tag = r.u16()?;
            match kind {
                TVERSION => {
                    let client_msize = r.u32()?;
                    let version = r.string()?;
                    r.done()?;
                    if client_msize == 0 || client_msize > MAX_MSIZE || version != VERSION {
                        return send(error_msg(Errno::EINVAL), response, tag);
                    }
                    if state.fault == Some(Fault::OversizedVersion) {
                        let mut msg = vec![0u8; IOHDRSZ];
                        msg.get_mut(0..4)
                            .ok_or(KernelError::Corrupted)?
                            .copy_from_slice(&64u32.to_le_bytes());
                        if let Some(slot) = msg.get_mut(4) {
                            *slot = RVERSION;
                        }
                        return send(msg, response, tag);
                    }
                    let mut w = Writer::new(RVERSION);
                    w.u32(state.server_msize);
                    w.string(&state.version)?;
                    send(w.finish()?, response, tag)
                }
                TATTACH => {
                    let fid = r.u32()?;
                    let afid = r.u32()?;
                    let uname = r.string()?;
                    let aname = r.string()?;
                    let n_uname = r.u32()?;
                    r.done()?;
                    if fid != ROOT_FID || afid != NOFID || uname != "root" || n_uname != 0 {
                        return send(error_msg(Errno::EINVAL), response, tag);
                    }
                    state.attach_tag = Some(String::from(aname));
                    if state.fault == Some(Fault::TruncatedAttach) {
                        let w = Writer::new(RATTACH);
                        return send(w.finish()?, response, tag);
                    }
                    state.fids.insert(fid, ROOT);
                    let mut w = Writer::new(RATTACH);
                    w.qid(node_qid(ROOT));
                    send(w.finish()?, response, tag)
                }
                TWALK => {
                    let fid = r.u32()?;
                    let newfid = r.u32()?;
                    let count = r.u16()? as usize;
                    if count > MAX_WALK {
                        return send(error_msg(Errno::EINVAL), response, tag);
                    }
                    let mut names = Vec::with_capacity(count);
                    for _ in 0..count {
                        names.push(String::from(r.string()?));
                    }
                    r.done()?;
                    state.last_walk = count;
                    let Some(base) = state.fids.get(&fid).copied() else {
                        return send(error_msg(Errno::EBADF), response, tag);
                    };
                    let mut cur = base;
                    if state.fault == Some(Fault::MalformedWalk) {
                        state.fids.insert(newfid, cur);
                        let mut w = Writer::new(RWALK);
                        w.u16(1);
                        return send(w.finish()?, response, tag);
                    }
                    let mut qids = Vec::new();
                    for name in &names {
                        let Some(next) = child(cur, name) else {
                            break;
                        };
                        cur = next;
                        qids.push(node_qid(cur));
                    }
                    if !qids.is_empty() || names.is_empty() {
                        state.fids.insert(newfid, cur);
                    }
                    if qids.is_empty() && !names.is_empty() {
                        return send(error_msg(Errno::ENOENT), response, tag);
                    }
                    let mut w = Writer::new(RWALK);
                    w.u16(qids.len() as u16);
                    for qid in qids {
                        w.qid(qid);
                    }
                    send(w.finish()?, response, tag)
                }
                TLOPEN => {
                    let fid = r.u32()?;
                    let flags = r.u32()?;
                    r.done()?;
                    let Some(node) = state.fids.get(&fid).copied() else {
                        return send(error_msg(Errno::EBADF), response, tag);
                    };
                    if flags != O_RDONLY {
                        return send(error_msg(Errno::EINVAL), response, tag);
                    }
                    if node == DENIED {
                        return send(error_msg(Errno::EACCES), response, tag);
                    }
                    let mut w = Writer::new(RLOPEN);
                    w.qid(node_qid(node));
                    w.u32(0);
                    send(w.finish()?, response, tag)
                }
                TREAD => {
                    let fid = r.u32()?;
                    let offset = r.u64()?;
                    let count = r.u32()?;
                    r.done()?;
                    state.reads.push(count);
                    let Some(node) = state.fids.get(&fid).copied() else {
                        return send(error_msg(Errno::EBADF), response, tag);
                    };
                    if state.fault == Some(Fault::ReadError) {
                        return send(error_msg(Errno::EIO), response, tag);
                    }
                    if state.fault == Some(Fault::HugeRead) {
                        let mut w = Writer::new(RREAD);
                        w.u32(2);
                        w.bytes(&[0]);
                        return send(w.finish()?, response, tag);
                    }
                    if state.fault == Some(Fault::MalformedDirent) && node_dir(node) {
                        let mut w = Writer::new(RREAD);
                        w.u32(5);
                        w.bytes(&[0xff; 5]);
                        return send(w.finish()?, response, tag);
                    }
                    let bytes = if node_dir(node) {
                        dir_bytes(node)
                    } else {
                        node_data(node).to_vec()
                    };
                    let start = usize::try_from(offset)
                        .unwrap_or(usize::MAX)
                        .min(bytes.len());
                    let len = (count as usize).min(bytes.len() - start);
                    let mut w = Writer::new(RREAD);
                    w.u32(len as u32);
                    w.bytes(&bytes[start..start + len]);
                    send(w.finish()?, response, tag)
                }
                TREADDIR => {
                    let fid = r.u32()?;
                    let offset = r.u64()?;
                    let count = r.u32()?;
                    r.done()?;
                    let Some(node) = state.fids.get(&fid).copied() else {
                        return send(error_msg(Errno::EBADF), response, tag);
                    };
                    if state.fault == Some(Fault::MalformedDirent) && node_dir(node) {
                        let mut w = Writer::new(RREADDIR);
                        w.u32(5);
                        w.bytes(&[0xff; 5]);
                        return send(w.finish()?, response, tag);
                    }
                    let bytes = if offset == 0 {
                        dir_bytes(node)
                    } else {
                        Vec::new()
                    };
                    let len = (count as usize).min(bytes.len());
                    let mut w = Writer::new(RREADDIR);
                    w.u32(len as u32);
                    w.bytes(&bytes[..len]);
                    send(w.finish()?, response, tag)
                }
                TGETATTR => {
                    let fid = r.u32()?;
                    r.u64()?;
                    r.done()?;
                    let Some(node) = state.fids.get(&fid).copied() else {
                        return send(error_msg(Errno::EBADF), response, tag);
                    };
                    if state.fault == Some(Fault::GetattrError) {
                        return send(error_msg(Errno::EIO), response, tag);
                    }
                    let size = if node_dir(node) {
                        0
                    } else {
                        node_data(node).len() as u64
                    };
                    let mut w = Writer::new(RGETATTR);
                    w.u64(GETATTR_BASIC);
                    w.qid(node_qid(node));
                    w.u32(node_mode(node));
                    w.u32(0);
                    w.u32(0);
                    w.u64(1);
                    w.u64(0);
                    w.u64(size);
                    w.u64(4096);
                    w.u64(1);
                    for _ in 0..8 {
                        w.u64(0);
                    }
                    w.u64(0);
                    w.u64(0);
                    send(w.finish()?, response, tag)
                }
                TCLUNK => {
                    let fid = r.u32()?;
                    r.done()?;
                    state.clunks += 1;
                    if state.fids.remove(&fid).is_none() {
                        return send(error_msg(Errno::EBADF), response, tag);
                    }
                    let w = Writer::new(RCLUNK);
                    send(w.finish()?, response, tag)
                }
                _ => send(error_msg(Errno::ENOSYS), response, tag),
            }
        }
    }

    fn mount() -> (MockChannel, NinePFs) {
        let mock = MockChannel::new();
        let fs = NinePFs::new(Arc::new(mock.clone()), "host0").unwrap();
        (mock, fs)
    }

    #[test]
    fn mount_handshake_and_root() {
        let (mock, fs) = mount();
        assert_eq!(fs.name(), "9p");
        assert_eq!(fs.tag(), "host0");
        assert_eq!(fs.msize(), MAX_MSIZE);
        assert_eq!(fs.statfs().unwrap().block_size, 4096);
        let root = fs.mount("host0", MountFlags::empty()).unwrap();
        assert_eq!(root.ino(), Ino::new(ROOT));
        assert_eq!(root.mode(), Mode::new(0o040755));
        assert_eq!(root.file_type(), FileType::Dir);
        assert_eq!(root.size(), 0);
        assert_eq!(root.cache_id(), None);
        assert!(!root.cache_sharable());
        assert_eq!(mock.attach_tag(), Some(String::from("host0")));
        assert_eq!(mock.active(), vec![ROOT_FID]);
    }

    #[test]
    fn lookup_read_and_read_only_errors() {
        let (mock, fs) = mount();
        let root = fs.root();
        let hello = root.lookup("hello.txt").unwrap();
        assert_eq!(hello.ino(), Ino::new(HELLO));
        assert_eq!(hello.file_type(), FileType::File);
        assert_eq!(hello.size(), 12);
        let mut buf = [0u8; 12];
        assert_eq!(hello.read(0, &mut buf).unwrap(), 12);
        assert_eq!(&buf, b"hello world\n");
        let mut tail = [0u8; 4];
        assert_eq!(hello.read(6, &mut tail).unwrap(), 4);
        assert_eq!(&tail, b"worl");
        let mut eof = [0u8; 4];
        assert_eq!(hello.read(100, &mut eof).unwrap(), 0);
        assert_eq!(hello.write(0, b"x").unwrap_err(), KernelError::NotSupported);
        assert_eq!(hello.truncate(0).unwrap_err(), KernelError::NotSupported);
        assert_eq!(
            hello.get_xattr("user.x").unwrap_err(),
            KernelError::NotSupported
        );
        assert_eq!(hello.list_xattrs().unwrap_err(), KernelError::NotSupported);
        for name in ["", ".", "..", "a/b", "/"] {
            assert_eq!(
                root.lookup(name).err().unwrap(),
                KernelError::InvalidArgument
            );
        }
        assert_eq!(
            root.lookup("missing").err().unwrap(),
            KernelError::Abi(Errno::ENOENT)
        );
        assert_eq!(
            hello.lookup("x").err().unwrap(),
            KernelError::Abi(Errno::ENOTDIR)
        );
        assert_eq!(mock.active(), vec![ROOT_FID]);
    }

    #[test]
    fn nested_lookup_and_partial_walk_cleanup() {
        let (mock, fs) = mount();
        let dir = fs.root().lookup("dir").unwrap();
        assert_eq!(dir.file_type(), FileType::Dir);
        let nested = dir.lookup("nested.txt").unwrap();
        assert_eq!(nested.ino(), Ino::new(NESTED));
        let mut buf = [0u8; 7];
        assert_eq!(nested.read(0, &mut buf).unwrap(), 7);
        assert_eq!(&buf, b"nested\n");
        assert_eq!(mock.last_walk(), 2);
        assert_eq!(
            dir.lookup("missing").err().unwrap(),
            KernelError::Abi(Errno::ENOENT)
        );
        assert_eq!(mock.active(), vec![ROOT_FID]);
    }

    #[test]
    fn readdir_parses_dotl_entries_and_types() {
        let (mock, fs) = mount();
        let entries = fs.root().readdir().unwrap();
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec![".", "..", "hello.txt", "dir", "denied"]);
        let hello = entries
            .iter()
            .find(|entry| entry.name == "hello.txt")
            .unwrap();
        assert_eq!(hello.ino, Ino::new(HELLO));
        assert_eq!(hello.file_type, FileType::File);
        let sub = entries.iter().find(|entry| entry.name == "dir").unwrap();
        assert_eq!(sub.ino, Ino::new(DIR));
        assert_eq!(sub.file_type, FileType::Dir);
        let nested = fs.root().lookup("dir").unwrap().readdir().unwrap();
        assert!(
            nested
                .iter()
                .any(|entry| entry.name == "nested.txt" && entry.file_type == FileType::File)
        );
        let file = fs.root().lookup("hello.txt").unwrap();
        assert_eq!(
            file.readdir().unwrap_err(),
            KernelError::Abi(Errno::ENOTDIR)
        );
        let mut one = [0u8; 1];
        assert_eq!(
            fs.root().read(0, &mut one).unwrap_err(),
            KernelError::Abi(Errno::EISDIR)
        );
        assert_eq!(mock.active(), vec![ROOT_FID]);
    }

    #[test]
    fn getattr_error_releases_walk_fid() {
        let (mock, fs) = mount();
        mock.set_fault(Some(Fault::GetattrError));
        assert_eq!(
            fs.root().lookup("hello.txt").err().unwrap(),
            KernelError::Abi(Errno::EIO)
        );
        assert_eq!(mock.active(), vec![ROOT_FID]);
        assert!(mock.clunks() > 0);
    }

    #[test]
    fn open_error_releases_fid_and_maps_errno() {
        let (mock, fs) = mount();
        let denied = fs.root().lookup("denied").unwrap();
        let mut buf = [0u8; 1];
        assert_eq!(
            denied.read(0, &mut buf).unwrap_err(),
            KernelError::Abi(Errno::EACCES)
        );
        assert_eq!(mock.active(), vec![ROOT_FID]);
    }

    #[test]
    fn read_error_releases_fid_and_maps_errno() {
        let (mock, fs) = mount();
        let hello = fs.root().lookup("hello.txt").unwrap();
        mock.set_fault(Some(Fault::ReadError));
        let mut buf = [0u8; 4];
        assert_eq!(
            hello.read(0, &mut buf).unwrap_err(),
            KernelError::Abi(Errno::EIO)
        );
        assert_eq!(mock.active(), vec![ROOT_FID]);
    }

    #[test]
    fn malformed_walk_reply_is_corrupted_and_clunks() {
        let (mock, fs) = mount();
        mock.set_fault(Some(Fault::MalformedWalk));
        assert_eq!(
            fs.root().lookup("hello.txt").err().unwrap(),
            KernelError::Corrupted
        );
        assert_eq!(mock.active(), vec![ROOT_FID]);
    }

    #[test]
    fn malformed_dirent_reply_is_corrupted() {
        let (mock, fs) = mount();
        mock.set_fault(Some(Fault::MalformedDirent));
        assert_eq!(fs.root().readdir().unwrap_err(), KernelError::Corrupted);
        assert_eq!(mock.active(), vec![ROOT_FID]);
    }

    #[test]
    fn rread_count_beyond_payload_is_rejected() {
        let (mock, fs) = mount();
        let hello = fs.root().lookup("hello.txt").unwrap();
        mock.set_fault(Some(Fault::HugeRead));
        let mut buf = [0u8; 4];
        assert_eq!(hello.read(0, &mut buf).unwrap_err(), KernelError::Corrupted);
        assert_eq!(mock.active(), vec![ROOT_FID]);
    }

    #[test]
    fn truncated_attach_body_is_rejected() {
        let mock = MockChannel::new();
        mock.set_fault(Some(Fault::TruncatedAttach));
        assert_eq!(
            NinePFs::new(Arc::new(mock), "host0").err(),
            Some(KernelError::Corrupted)
        );
    }

    #[test]
    fn oversized_version_reply_is_rejected() {
        let mock = MockChannel::new();
        mock.set_fault(Some(Fault::OversizedVersion));
        assert_eq!(
            NinePFs::new(Arc::new(mock), "host0").err(),
            Some(KernelError::Corrupted)
        );
    }

    #[test]
    fn version_mismatch_is_not_supported() {
        let mock = MockChannel::new();
        mock.set_version("9P2000");
        assert_eq!(
            NinePFs::new(Arc::new(mock), "host0").err(),
            Some(KernelError::NotSupported)
        );
    }

    #[test]
    fn msize_is_capped_and_reads_are_split() {
        let mock = MockChannel::new();
        mock.set_server_msize(65536);
        let fs = NinePFs::new(Arc::new(mock.clone()), "host0").unwrap();
        assert_eq!(fs.msize(), MAX_MSIZE);
        let hello = fs.root().lookup("hello.txt").unwrap();
        let mut buf = [0u8; 9000];
        assert_eq!(hello.read(0, &mut buf).unwrap(), 12);
        assert_eq!(mock.read_counts().first().copied(), Some(MAX_MSIZE - 11));
        assert_eq!(mock.active(), vec![ROOT_FID]);
    }
}
