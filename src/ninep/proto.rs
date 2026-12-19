use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use kernel_abi::Errno;
use kernel_abi::structs::Timespec;
use kernel_abi::types::Ino;
use kernel_core::{KernelError, KernelResult};

use crate::path;
use crate::vfs::{DirEntry, FileType};

use super::NinePChannel;

/// Maximum message size accepted by this client.
pub const MAX_MSIZE: u32 = 8192;
/// Smallest negotiated msize; enough for headers and one dirent.
pub(super) const MIN_MSIZE: u32 = 512;
/// 9P message header: `size:u32, type:u8, tag:u16`.
pub(super) const IOHDRSZ: usize = 7;
/// Tag used by this synchronous, one-request-at-a-time client.
pub(super) const REQUEST_TAG: u16 = 0;
/// `NOFID`: sent as the attach `afid`.
pub(super) const NOFID: u32 = u32::MAX;
/// Persistent root fid.
pub(super) const ROOT_FID: u32 = 0;
/// Names per `Twalk`; the 9P2000.L limit.
pub(super) const MAX_WALK: usize = 16;
/// `O_RDONLY` in the 9P2000.L (Linux open flags) encoding.
pub(super) const O_RDONLY: u32 = 0;
/// `O_WRONLY` in the 9P2000.L (Linux open flags) encoding.
pub(super) const O_WRONLY: u32 = 0o1;
/// `O_CREAT` in the 9P2000.L (Linux open flags) encoding.
pub(super) const O_CREAT: u32 = 0o100;
/// Linux `AT_REMOVEDIR`, used by `Tunlinkat` for `rmdir`.
pub(super) const AT_REMOVEDIR: u32 = 0x200;
/// `Tsetattr` valid bit for the mode.
pub(super) const SETATTR_MODE: u32 = 1;
/// `Tsetattr` valid bit for the owner user ID.
pub(super) const SETATTR_UID: u32 = 2;
/// `Tsetattr` valid bit for the owner group ID.
pub(super) const SETATTR_GID: u32 = 4;
/// `Tsetattr` valid bit for the file size.
pub(super) const SETATTR_SIZE: u32 = 8;
/// `Tsetattr` valid bit for the access time.
pub(super) const SETATTR_ATIME: u32 = 16;
/// `Tsetattr` valid bit for the modification time.
pub(super) const SETATTR_MTIME: u32 = 32;
/// `Tsetattr` flag: the supplied access time is explicit, not "now".
pub(super) const SETATTR_ATIME_SET: u32 = 0x80;
/// `Tsetattr` flag: the supplied modification time is explicit, not "now".
pub(super) const SETATTR_MTIME_SET: u32 = 0x100;
/// `P9_GETATTR_BASIC`: mode, nlink, uid, gid, rdev, times, ino and size.
pub(super) const GETATTR_BASIC: u64 = 0x7ff;
/// Fixed `Twrite` header: 9P header plus fid, offset and count.
pub(super) const WRITE_HDRSZ: u32 = IOHDRSZ as u32 + 4 + 8 + 4;

pub(super) const VERSION: &str = "9P2000.L";
pub(super) const TVERSION: u8 = 100;
pub(super) const RVERSION: u8 = 101;
pub(super) const TATTACH: u8 = 104;
pub(super) const RATTACH: u8 = 105;
pub(super) const RLERROR: u8 = 7;
pub(super) const TSTATFS: u8 = 8;
pub(super) const RSTATFS: u8 = 9;
pub(super) const TLCREATE: u8 = 14;
pub(super) const RLCREATE: u8 = 15;
pub(super) const TSYMLINK: u8 = 16;
pub(super) const RSYMLINK: u8 = 17;
pub(super) const TMKNOD: u8 = 18;
pub(super) const RMKNOD: u8 = 19;
pub(super) const TREADLINK: u8 = 22;
pub(super) const RREADLINK: u8 = 23;
pub(super) const TGETATTR: u8 = 24;
pub(super) const RGETATTR: u8 = 25;
pub(super) const TSETATTR: u8 = 26;
pub(super) const RSETATTR: u8 = 27;
pub(super) const TREADDIR: u8 = 40;
pub(super) const RREADDIR: u8 = 41;
pub(super) const TFSYNC: u8 = 50;
pub(super) const RFSYNC: u8 = 51;
pub(super) const TLINK: u8 = 70;
pub(super) const RLINK: u8 = 71;
pub(super) const TMKDIR: u8 = 72;
pub(super) const RMKDIR: u8 = 73;
pub(super) const TRENAMEAT: u8 = 74;
pub(super) const RRENAMEAT: u8 = 75;
pub(super) const TUNLINKAT: u8 = 76;
pub(super) const RUNLINKAT: u8 = 77;
pub(super) const TWALK: u8 = 110;
pub(super) const RWALK: u8 = 111;
pub(super) const TLOPEN: u8 = 112;
pub(super) const RLOPEN: u8 = 113;
pub(super) const TREAD: u8 = 116;
pub(super) const RREAD: u8 = 117;
pub(super) const TWRITE: u8 = 118;
pub(super) const RWRITE: u8 = 119;
pub(super) const TCLUNK: u8 = 120;
pub(super) const RCLUNK: u8 = 121;

/// Qid type bit for directories.
pub(super) const QT_DIR: u8 = 0x80;
/// Qid type bit for symbolic links.
pub(super) const QT_SYMLINK: u8 = 0x02;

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

pub(super) struct NinePState {
    channel: Arc<dyn NinePChannel>,
    fs_id: u64,
    msize: u32,
    next_fid: AtomicU32,
    tag: String,
}

impl NinePState {
    pub(super) fn new(channel: Arc<dyn NinePChannel>, fs_id: u64, msize: u32, tag: &str) -> Self {
        Self {
            channel,
            fs_id,
            msize,
            next_fid: AtomicU32::new(1),
            tag: String::from(tag),
        }
    }

    pub(super) fn fs_id(&self) -> u64 {
        self.fs_id
    }

    pub(super) fn msize(&self) -> u32 {
        self.msize
    }

    pub(super) fn tag(&self) -> &str {
        &self.tag
    }
}

pub(super) struct Attr {
    pub(super) qid: Qid,
    pub(super) mode: u32,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) nlink: u32,
    pub(super) size: u64,
    pub(super) atime: Timespec,
    pub(super) mtime: Timespec,
    pub(super) ctime: Timespec,
}

impl NinePState {
    pub(super) fn call(&self, request: &[u8]) -> KernelResult<Vec<u8>> {
        transact(&*self.channel, request, self.msize)
    }

    pub(super) fn alloc_fid(&self) -> KernelResult<u32> {
        let fid = self.next_fid.fetch_add(1, Ordering::Relaxed);
        if fid == 0 || fid == NOFID {
            return Err(KernelError::NoMemory);
        }
        Ok(fid)
    }

    pub(super) fn max_read(&self) -> u32 {
        self.msize - (IOHDRSZ as u32 + 4)
    }

    pub(super) fn max_write(&self) -> u32 {
        self.msize - WRITE_HDRSZ
    }

    pub(super) fn attach(&self) -> KernelResult<Qid> {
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

    pub(super) fn getattr(&self, fid: u32) -> KernelResult<Attr> {
        let mut w = Writer::new(TGETATTR);
        w.u32(fid);
        w.u64(GETATTR_BASIC);
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, RGETATTR)?;
        r.u64()?;
        let qid = r.qid()?;
        let mode = r.u32()?;
        let uid = r.u32()?;
        let gid = r.u32()?;
        let nlink = r.u64()?;
        r.u64()?;
        let size = r.u64()?;
        r.u64()?;
        r.u64()?;
        let atime = Timespec::new(r.u64()? as i64, r.u64()? as i64);
        let mtime = Timespec::new(r.u64()? as i64, r.u64()? as i64);
        let ctime = Timespec::new(r.u64()? as i64, r.u64()? as i64);
        for _ in 0..4 {
            r.u64()?;
        }
        r.done()?;
        Ok(Attr {
            qid,
            mode,
            uid,
            gid,
            nlink: u32::try_from(nlink).unwrap_or(u32::MAX),
            size,
            atime,
            mtime,
            ctime,
        })
    }

    pub(super) fn walk_attr(&self, path: &str) -> KernelResult<Attr> {
        let fid = self.walk_path(path)?;
        self.getattr(fid.fid())
    }

    pub(super) fn open(&self, fid: u32, flags: u32) -> KernelResult<Qid> {
        let mut w = Writer::new(TLOPEN);
        w.u32(fid);
        w.u32(flags);
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, RLOPEN)?;
        let qid = r.qid()?;
        r.u32()?;
        r.done()?;
        Ok(qid)
    }

    pub(super) fn read_chunk(&self, fid: u32, offset: u64, count: u32) -> KernelResult<Vec<u8>> {
        self.read_message(TREAD, RREAD, fid, offset, count)
    }

    pub(super) fn readdir_chunk(&self, fid: u32, offset: u64, count: u32) -> KernelResult<Vec<u8>> {
        self.read_message(TREADDIR, RREADDIR, fid, offset, count)
    }

    pub(super) fn read_message(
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

    pub(super) fn clunk(&self, fid: u32) -> KernelResult<()> {
        let mut w = Writer::new(TCLUNK);
        w.u32(fid);
        let response = self.call(&w.finish()?)?;
        let r = expect(&response, RCLUNK)?;
        r.done()
    }

    pub(super) fn fsync(&self, fid: u32, datasync: u32) -> KernelResult<()> {
        let mut w = Writer::new(TFSYNC);
        w.u32(fid);
        w.u32(datasync);
        let response = self.call(&w.finish()?)?;
        let r = expect(&response, RFSYNC)?;
        r.done()
    }

    pub(super) fn statfs(&self) -> KernelResult<crate::vfs::StatFs> {
        let mut w = Writer::new(TSTATFS);
        w.u32(ROOT_FID);
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, RSTATFS)?;
        let _kind = r.u32()?;
        let block_size = r.u32()?;
        let blocks = r.u64()?;
        let blocks_free = r.u64()?;
        let blocks_available = r.u64()?;
        let files = r.u64()?;
        let files_free = r.u64()?;
        let _fsid = r.u64()?;
        let name_len = r.u32()?;
        r.done()?;
        Ok(crate::vfs::StatFs {
            block_size: block_size.max(1),
            blocks,
            blocks_free,
            blocks_available,
            files,
            files_free,
            name_len,
        })
    }

    /// `Tlcreate` on a temporary directory fid; the fid becomes the new file
    /// and is clunked when the guard drops.
    pub(super) fn lcreate(
        &self,
        dir: &str,
        name: &str,
        flags: u32,
        mode: u32,
        gid: u32,
    ) -> KernelResult<Attr> {
        let fid = self.walk_path(dir)?;
        let mut w = Writer::new(TLCREATE);
        w.u32(fid.fid());
        w.string(name)?;
        w.u32(flags);
        w.u32(mode);
        w.u32(gid);
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, RLCREATE)?;
        let reply_qid = r.qid()?;
        r.u32()?;
        r.done()?;
        let mut attr = self.getattr(fid.fid())?;
        attr.qid = reply_qid;
        Ok(attr)
    }

    pub(super) fn mkdir(&self, dir: &str, name: &str, mode: u32, gid: u32) -> KernelResult<Attr> {
        let fid = self.walk_path(dir)?;
        let mut w = Writer::new(TMKDIR);
        w.u32(fid.fid());
        w.string(name)?;
        w.u32(mode);
        w.u32(gid);
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, RMKDIR)?;
        let reply_qid = r.qid()?;
        r.done()?;
        let mut attr = self.walk_attr(&join_path(dir, name))?;
        attr.qid = reply_qid;
        Ok(attr)
    }

    pub(super) fn symlink(
        &self,
        dir: &str,
        name: &str,
        target: &str,
        gid: u32,
    ) -> KernelResult<Attr> {
        let fid = self.walk_path(dir)?;
        let mut w = Writer::new(TSYMLINK);
        w.u32(fid.fid());
        w.string(name)?;
        w.string(target)?;
        w.u32(gid);
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, RSYMLINK)?;
        let reply_qid = r.qid()?;
        r.done()?;
        let mut attr = self.walk_attr(&join_path(dir, name))?;
        attr.qid = reply_qid;
        Ok(attr)
    }

    pub(super) fn mknod(
        &self,
        dir: &str,
        name: &str,
        mode: u32,
        major: u32,
        minor: u32,
        gid: u32,
    ) -> KernelResult<Attr> {
        let fid = self.walk_path(dir)?;
        let mut w = Writer::new(TMKNOD);
        w.u32(fid.fid());
        w.string(name)?;
        w.u32(mode);
        w.u32(major);
        w.u32(minor);
        w.u32(gid);
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, RMKNOD)?;
        let reply_qid = r.qid()?;
        r.done()?;
        let mut attr = self.walk_attr(&join_path(dir, name))?;
        attr.qid = reply_qid;
        Ok(attr)
    }

    pub(super) fn link(&self, target: &str, dir: &str, name: &str) -> KernelResult<()> {
        let target_fid = self.walk_path(target)?;
        let dir_fid = self.walk_path(dir)?;
        let mut w = Writer::new(TLINK);
        w.u32(dir_fid.fid());
        w.u32(target_fid.fid());
        w.string(name)?;
        let response = self.call(&w.finish()?)?;
        let r = expect(&response, RLINK)?;
        r.done()
    }

    pub(super) fn renameat(
        &self,
        old_dir: &str,
        old_name: &str,
        new_dir: &str,
        new_name: &str,
    ) -> KernelResult<()> {
        let old_fid = self.walk_path(old_dir)?;
        let new_fid = self.walk_path(new_dir)?;
        let mut w = Writer::new(TRENAMEAT);
        w.u32(old_fid.fid());
        w.string(old_name)?;
        w.u32(new_fid.fid());
        w.string(new_name)?;
        let response = self.call(&w.finish()?)?;
        let r = expect(&response, RRENAMEAT)?;
        r.done()
    }

    pub(super) fn unlinkat(&self, dir: &str, name: &str, flags: u32) -> KernelResult<()> {
        let fid = self.walk_path(dir)?;
        let mut w = Writer::new(TUNLINKAT);
        w.u32(fid.fid());
        w.string(name)?;
        w.u32(flags);
        let response = self.call(&w.finish()?)?;
        let r = expect(&response, RUNLINKAT)?;
        r.done()
    }

    pub(super) fn readlink(&self, path: &str) -> KernelResult<String> {
        let fid = self.walk_path(path)?;
        let mut w = Writer::new(TREADLINK);
        w.u32(fid.fid());
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, RREADLINK)?;
        let target = r.string()?;
        if target.len() > path::MAX_PATH_LEN {
            return Err(KernelError::Corrupted);
        }
        let target = String::from(target);
        r.done()?;
        Ok(target)
    }

    pub(super) fn write_chunk(&self, fid: u32, offset: u64, data: &[u8]) -> KernelResult<u32> {
        let len = u32::try_from(data.len()).map_err(|_| KernelError::InvalidArgument)?;
        let mut w = Writer::new(TWRITE);
        w.u32(fid);
        w.u64(offset);
        w.u32(len);
        w.bytes(data);
        let response = self.call(&w.finish()?)?;
        let mut r = expect(&response, RWRITE)?;
        let count = r.u32()?;
        r.done()?;
        if count > len {
            return Err(KernelError::Corrupted);
        }
        Ok(count)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn setattr(
        &self,
        path: &str,
        valid: u32,
        mode: u32,
        uid: u32,
        gid: u32,
        size: u64,
        atime: Timespec,
        mtime: Timespec,
    ) -> KernelResult<()> {
        let fid = self.walk_path(path)?;
        let mut w = Writer::new(TSETATTR);
        w.u32(fid.fid());
        w.u32(valid);
        w.u32(mode);
        w.u32(uid);
        w.u32(gid);
        w.u64(size);
        w.u64(atime.tv_sec as u64);
        w.u64(atime.tv_nsec as u64);
        w.u64(mtime.tv_sec as u64);
        w.u64(mtime.tv_nsec as u64);
        let response = self.call(&w.finish()?)?;
        let r = expect(&response, RSETATTR)?;
        r.done()
    }

    pub(super) fn walk_path(&self, path: &str) -> KernelResult<TempFid<'_>> {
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

    pub(super) fn walk_step(&self, from: u32, names: &[&str]) -> KernelResult<TempFid<'_>> {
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
pub(super) struct TempFid<'a> {
    state: &'a NinePState,
    fid: u32,
    armed: bool,
}

impl TempFid<'_> {
    pub(super) fn fid(&self) -> u32 {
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

pub(super) fn negotiate(channel: &Arc<dyn NinePChannel>) -> KernelResult<u32> {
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

pub(super) fn transact(
    channel: &dyn NinePChannel,
    request: &[u8],
    msize: u32,
) -> KernelResult<Vec<u8>> {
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

pub(super) fn expect<'a>(data: &'a [u8], expected: u8) -> KernelResult<Reader<'a>> {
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

pub(super) fn map_errno(code: u32) -> KernelError {
    let Ok(code) = i32::try_from(code) else {
        return KernelError::Io;
    };
    match Errno::from_i32(code) {
        Some(errno) => KernelError::Abi(errno),
        None => KernelError::Io,
    }
}

pub(super) fn split_path(path: &str) -> KernelResult<Vec<&str>> {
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

pub(super) fn join_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        return String::from(name);
    }
    let mut path = String::with_capacity(parent.len() + 1 + name.len());
    path.push_str(parent);
    path.push('/');
    path.push_str(name);
    path
}

pub(super) fn parse_dirents(data: &[u8], entries: &mut Vec<DirEntry>) -> KernelResult<Option<u64>> {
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

pub(super) fn dirent_type(dtype: u8, qid_type: u8) -> FileType {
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

pub(super) struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub(super) fn new(kind: u8) -> Self {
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
    pub(super) fn u8(&mut self, value: u8) {
        self.buf.push(value);
    }

    pub(super) fn u16(&mut self, value: u16) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn u32(&mut self, value: u32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn u64(&mut self, value: u64) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    #[cfg(test)]
    pub(super) fn qid(&mut self, qid: Qid) {
        self.u8(qid.qtype);
        self.u32(qid.version);
        self.u64(qid.path);
    }

    pub(super) fn bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub(super) fn string(&mut self, value: &str) -> KernelResult<()> {
        let len = u16::try_from(value.len()).map_err(|_| KernelError::InvalidArgument)?;
        self.u16(len);
        self.bytes(value.as_bytes());
        Ok(())
    }

    pub(super) fn finish(mut self) -> KernelResult<Vec<u8>> {
        let size = u32::try_from(self.buf.len()).map_err(|_| KernelError::InvalidArgument)?;
        let header = self.buf.get_mut(0..4).ok_or(KernelError::Corrupted)?;
        header.copy_from_slice(&size.to_le_bytes());
        Ok(self.buf)
    }
}

pub(super) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(super) fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub(super) fn bytes(&mut self, len: usize) -> KernelResult<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or(KernelError::Corrupted)?;
        let bytes = self.data.get(self.pos..end).ok_or(KernelError::Corrupted)?;
        self.pos = end;
        Ok(bytes)
    }

    pub(super) fn u8(&mut self) -> KernelResult<u8> {
        self.bytes(1)?
            .first()
            .copied()
            .ok_or(KernelError::Corrupted)
    }

    pub(super) fn u16(&mut self) -> KernelResult<u16> {
        let bytes = self.bytes(2)?;
        let array: [u8; 2] = bytes.try_into().map_err(|_| KernelError::Corrupted)?;
        Ok(u16::from_le_bytes(array))
    }

    pub(super) fn u32(&mut self) -> KernelResult<u32> {
        let bytes = self.bytes(4)?;
        let array: [u8; 4] = bytes.try_into().map_err(|_| KernelError::Corrupted)?;
        Ok(u32::from_le_bytes(array))
    }

    pub(super) fn u64(&mut self) -> KernelResult<u64> {
        let bytes = self.bytes(8)?;
        let array: [u8; 8] = bytes.try_into().map_err(|_| KernelError::Corrupted)?;
        Ok(u64::from_le_bytes(array))
    }

    pub(super) fn string(&mut self) -> KernelResult<&'a str> {
        let len = self.u16()? as usize;
        core::str::from_utf8(self.bytes(len)?).map_err(|_| KernelError::Corrupted)
    }

    pub(super) fn qid(&mut self) -> KernelResult<Qid> {
        Ok(Qid {
            qtype: self.u8()?,
            version: self.u32()?,
            path: self.u64()?,
        })
    }

    pub(super) fn done(&self) -> KernelResult<()> {
        if self.remaining() == 0 {
            Ok(())
        } else {
            Err(KernelError::Corrupted)
        }
    }
}
