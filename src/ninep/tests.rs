use super::proto::*;
use super::*;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use std::sync::Mutex;

use kernel_abi::Errno;
use kernel_abi::structs::Timespec;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};

use crate::mount::MountFlags;
use crate::vfs::{FileSystem, FileType, S_IFIFO, S_IFMT, S_IFREG};

const ROOT: u64 = 1;
const HELLO: u64 = 2;
const DIR: u64 = 3;
const NESTED: u64 = 4;
const DENIED: u64 = 5;
const FIRST_NEW: u64 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    OversizedVersion,
    TruncatedAttach,
    MalformedWalk,
    GetattrError,
    ReadError,
    MalformedDirent,
    HugeRead,
    CreateError,
    MalformedCreate,
    WriteError,
    HugeWrite,
    MalformedWrite,
    MkdirError,
    MalformedMkdir,
    LinkError,
    RenameError,
    MalformedRename,
    UnlinkError,
    MalformedUnlink,
    SymlinkError,
    MknodError,
    ReadlinkError,
    SetattrError,
    MalformedSetattr,
}

#[derive(Clone, Debug)]
struct MockNode {
    qtype: u8,
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u32,
    data: Vec<u8>,
    children: BTreeMap<String, u64>,
    parent: u64,
    atime: Timespec,
    mtime: Timespec,
    ctime: Timespec,
}

impl MockNode {
    fn file(mode: u32, data: &[u8]) -> Self {
        Self {
            qtype: 0,
            mode,
            uid: 0,
            gid: 0,
            nlink: 1,
            data: data.to_vec(),
            children: BTreeMap::new(),
            parent: 0,
            atime: Timespec::ZERO,
            mtime: Timespec::ZERO,
            ctime: Timespec::ZERO,
        }
    }

    fn dir(mode: u32) -> Self {
        Self {
            qtype: QT_DIR,
            mode,
            uid: 0,
            gid: 0,
            nlink: 2,
            data: Vec::new(),
            children: BTreeMap::new(),
            parent: 0,
            atime: Timespec::ZERO,
            mtime: Timespec::ZERO,
            ctime: Timespec::ZERO,
        }
    }

    fn symlink(target: &str) -> Self {
        Self {
            qtype: QT_SYMLINK,
            mode: 0o120777,
            uid: 0,
            gid: 0,
            nlink: 1,
            data: target.as_bytes().to_vec(),
            children: BTreeMap::new(),
            parent: 0,
            atime: Timespec::ZERO,
            mtime: Timespec::ZERO,
            ctime: Timespec::ZERO,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SetattrCall {
    valid: u32,
    mode: u32,
    uid: u32,
    gid: u32,
    size: u64,
    atime: Timespec,
    mtime: Timespec,
}

struct MockState {
    nodes: BTreeMap<u64, MockNode>,
    fids: BTreeMap<u32, u64>,
    reads: Vec<u32>,
    writes: Vec<u32>,
    clunks: usize,
    last_walk: usize,
    attach_tag: Option<String>,
    server_msize: u32,
    version: String,
    fault: Option<Fault>,
    next_node: u64,
    last_rename: Option<(String, String)>,
    last_setattr: Option<SetattrCall>,
    syncs: usize,
}

#[derive(Clone)]
struct MockChannel {
    state: Arc<Mutex<MockState>>,
}

fn dtype(qtype: u8) -> u8 {
    if qtype & QT_DIR != 0 {
        4
    } else if qtype & QT_SYMLINK != 0 {
        10
    } else {
        8
    }
}

impl MockState {
    fn new() -> Self {
        let mut state = Self {
            nodes: BTreeMap::new(),
            fids: BTreeMap::new(),
            reads: Vec::new(),
            writes: Vec::new(),
            clunks: 0,
            last_walk: 0,
            attach_tag: None,
            server_msize: MAX_MSIZE,
            version: String::from(VERSION),
            fault: None,
            next_node: FIRST_NEW,
            last_rename: None,
            last_setattr: None,
            syncs: 0,
        };
        let mut root = MockNode::dir(0o040755);
        root.parent = ROOT;
        root.children.insert(String::from("hello.txt"), HELLO);
        root.children.insert(String::from("dir"), DIR);
        root.children.insert(String::from("denied"), DENIED);
        state.nodes.insert(ROOT, root);
        let mut hello = MockNode::file(0o100644, b"hello world\n");
        hello.parent = ROOT;
        state.nodes.insert(HELLO, hello);
        let mut dir = MockNode::dir(0o040755);
        dir.parent = ROOT;
        dir.children.insert(String::from("nested.txt"), NESTED);
        state.nodes.insert(DIR, dir);
        let mut nested = MockNode::file(0o100644, b"nested\n");
        nested.parent = DIR;
        state.nodes.insert(NESTED, nested);
        let mut denied = MockNode::file(0o100600, b"denied\n");
        denied.parent = ROOT;
        state.nodes.insert(DENIED, denied);
        state
    }

    fn add_node(&mut self, mut node: MockNode, parent: u64) -> u64 {
        node.parent = parent;
        let id = self.next_node;
        self.next_node += 1;
        self.nodes.insert(id, node);
        id
    }

    fn qid(&self, id: u64) -> Qid {
        let qtype = self.nodes.get(&id).map_or(0, |node| node.qtype);
        Qid {
            qtype,
            version: 0,
            path: id,
        }
    }

    fn is_dir(&self, id: u64) -> bool {
        self.nodes
            .get(&id)
            .is_some_and(|node| node.qtype & QT_DIR != 0)
    }

    fn child(&self, id: u64, name: &str) -> Option<u64> {
        self.nodes.get(&id)?.children.get(name).copied()
    }

    fn dir_bytes(&self, id: u64) -> Vec<u8> {
        let Some(node) = self.nodes.get(&id) else {
            return Vec::new();
        };
        let parent = if id == ROOT { id } else { node.parent };
        let children: Vec<(String, u64)> = node
            .children
            .iter()
            .map(|(name, child)| (name.clone(), *child))
            .collect();
        let mut out = Vec::new();
        let mut offset = 1u64;
        push_dirent(&mut out, self.qid(id), offset, 4, ".");
        offset += 1;
        push_dirent(&mut out, self.qid(parent), offset, 4, "..");
        offset += 1;
        for (name, child) in children {
            let qtype = self.nodes.get(&child).map_or(0, |entry| entry.qtype);
            push_dirent(&mut out, self.qid(child), offset, dtype(qtype), &name);
            offset += 1;
        }
        out
    }
}

impl MockChannel {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(MockState::new())),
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

    fn write_counts(&self) -> Vec<u32> {
        self.state.lock().unwrap().writes.clone()
    }

    fn last_rename(&self) -> Option<(String, String)> {
        self.state.lock().unwrap().last_rename.clone()
    }

    fn last_setattr(&self) -> Option<SetattrCall> {
        self.state.lock().unwrap().last_setattr
    }

    fn syncs(&self) -> usize {
        self.state.lock().unwrap().syncs
    }

    fn node(&self, id: u64) -> Option<MockNode> {
        self.state.lock().unwrap().nodes.get(&id).cloned()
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

fn push_dirent(out: &mut Vec<u8>, qid: Qid, offset: u64, dtype: u8, name: &str) {
    out.push(qid.qtype);
    out.extend_from_slice(&qid.version.to_le_bytes());
    out.extend_from_slice(&qid.path.to_le_bytes());
    out.extend_from_slice(&offset.to_le_bytes());
    out.push(dtype);
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(name.as_bytes());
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
                w.qid(state.qid(ROOT));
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
                let Some(mut cur) = state.fids.get(&fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                if state.fault == Some(Fault::MalformedWalk) {
                    state.fids.insert(newfid, cur);
                    let mut w = Writer::new(RWALK);
                    w.u16(1);
                    return send(w.finish()?, response, tag);
                }
                let mut qids = Vec::new();
                for name in &names {
                    if !state.is_dir(cur) {
                        break;
                    }
                    let Some(next) = state.child(cur, name) else {
                        break;
                    };
                    cur = next;
                    qids.push(state.qid(cur));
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
                if flags & 0o3 == 0o3 {
                    return send(error_msg(Errno::EINVAL), response, tag);
                }
                if node == DENIED {
                    return send(error_msg(Errno::EACCES), response, tag);
                }
                let mut w = Writer::new(RLOPEN);
                w.qid(state.qid(node));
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
                let bytes = state.dir_bytes(node);
                let bytes = if state.is_dir(node) {
                    bytes
                } else {
                    state
                        .nodes
                        .get(&node)
                        .map_or(Vec::new(), |entry| entry.data.clone())
                };
                if state.fault == Some(Fault::MalformedDirent) && state.is_dir(node) {
                    let mut w = Writer::new(RREAD);
                    w.u32(5);
                    w.bytes(&[0xff; 5]);
                    return send(w.finish()?, response, tag);
                }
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
                if state.fault == Some(Fault::MalformedDirent) && state.is_dir(node) {
                    let mut w = Writer::new(RREADDIR);
                    w.u32(5);
                    w.bytes(&[0xff; 5]);
                    return send(w.finish()?, response, tag);
                }
                let bytes = if offset == 0 {
                    state.dir_bytes(node)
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
                let Some(entry) = state.nodes.get(&node) else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                let size = if entry.qtype & QT_DIR != 0 {
                    0
                } else {
                    entry.data.len() as u64
                };
                let mut w = Writer::new(RGETATTR);
                w.u64(GETATTR_BASIC);
                w.qid(state.qid(node));
                w.u32(entry.mode);
                w.u32(entry.uid);
                w.u32(entry.gid);
                w.u64(entry.nlink as u64);
                w.u64(0);
                w.u64(size);
                w.u64(4096);
                w.u64(1);
                w.u64(entry.atime.tv_sec as u64);
                w.u64(entry.atime.tv_nsec as u64);
                w.u64(entry.mtime.tv_sec as u64);
                w.u64(entry.mtime.tv_nsec as u64);
                w.u64(entry.ctime.tv_sec as u64);
                w.u64(entry.ctime.tv_nsec as u64);
                for _ in 0..4 {
                    w.u64(0);
                }
                send(w.finish()?, response, tag)
            }
            TLCREATE => {
                let fid = r.u32()?;
                let name = String::from(r.string()?);
                let flags = r.u32()?;
                let mode = r.u32()?;
                let gid = r.u32()?;
                r.done()?;
                let Some(dir) = state.fids.get(&fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                if state.fault == Some(Fault::CreateError) {
                    return send(error_msg(Errno::EACCES), response, tag);
                }
                if !state.is_dir(dir) {
                    return send(error_msg(Errno::ENOTDIR), response, tag);
                }
                if state.child(dir, &name).is_some() {
                    return send(error_msg(Errno::EEXIST), response, tag);
                }
                if flags & O_CREAT == 0 {
                    return send(error_msg(Errno::EINVAL), response, tag);
                }
                let mut node = MockNode::file(FileType::File.to_mode() | (mode & 0o7777), b"");
                node.gid = gid;
                let id = state.add_node(node, dir);
                if let Some(entry) = state.nodes.get_mut(&dir) {
                    entry.children.insert(name, id);
                }
                state.fids.insert(fid, id);
                let qid = state.qid(id);
                let mut w = Writer::new(RLCREATE);
                w.qid(qid);
                if state.fault != Some(Fault::MalformedCreate) {
                    w.u32(0);
                }
                send(w.finish()?, response, tag)
            }
            TWRITE => {
                let fid = r.u32()?;
                let offset = r.u64()?;
                let count = r.u32()?;
                let data = r.bytes(count as usize)?.to_vec();
                r.done()?;
                state.writes.push(count);
                let Some(node) = state.fids.get(&fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                if state.fault == Some(Fault::WriteError) {
                    return send(error_msg(Errno::EIO), response, tag);
                }
                let Some(entry) = state.nodes.get_mut(&node) else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                if entry.qtype & (QT_DIR | QT_SYMLINK) != 0 {
                    return send(error_msg(Errno::EINVAL), response, tag);
                }
                let Some(end) = offset.checked_add(data.len() as u64) else {
                    return send(error_msg(Errno::EINVAL), response, tag);
                };
                let end = end as usize;
                if end > entry.data.len() {
                    entry.data.resize(end, 0);
                }
                entry.data[offset as usize..end].copy_from_slice(&data);
                if state.fault == Some(Fault::MalformedWrite) {
                    let w = Writer::new(RWRITE);
                    return send(w.finish()?, response, tag);
                }
                let count = if state.fault == Some(Fault::HugeWrite) {
                    count + 1
                } else {
                    count
                };
                let mut w = Writer::new(RWRITE);
                w.u32(count);
                send(w.finish()?, response, tag)
            }
            TMKDIR => {
                let fid = r.u32()?;
                let name = String::from(r.string()?);
                let mode = r.u32()?;
                let gid = r.u32()?;
                r.done()?;
                if state.fault == Some(Fault::MkdirError) {
                    return send(error_msg(Errno::EACCES), response, tag);
                }
                let Some(dir) = state.fids.get(&fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                if !state.is_dir(dir) {
                    return send(error_msg(Errno::ENOTDIR), response, tag);
                }
                if state.child(dir, &name).is_some() {
                    return send(error_msg(Errno::EEXIST), response, tag);
                }
                let mut node = MockNode::dir(FileType::Dir.to_mode() | (mode & 0o7777));
                node.gid = gid;
                let id = state.add_node(node, dir);
                if let Some(entry) = state.nodes.get_mut(&dir) {
                    entry.children.insert(name, id);
                }
                let qid = state.qid(id);
                let mut w = Writer::new(RMKDIR);
                if state.fault != Some(Fault::MalformedMkdir) {
                    w.qid(qid);
                }
                send(w.finish()?, response, tag)
            }
            TSYMLINK => {
                let fid = r.u32()?;
                let name = String::from(r.string()?);
                let target = String::from(r.string()?);
                let gid = r.u32()?;
                r.done()?;
                if state.fault == Some(Fault::SymlinkError) {
                    return send(error_msg(Errno::EACCES), response, tag);
                }
                let Some(dir) = state.fids.get(&fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                if !state.is_dir(dir) {
                    return send(error_msg(Errno::ENOTDIR), response, tag);
                }
                if state.child(dir, &name).is_some() {
                    return send(error_msg(Errno::EEXIST), response, tag);
                }
                let mut node = MockNode::symlink(&target);
                node.gid = gid;
                let id = state.add_node(node, dir);
                if let Some(entry) = state.nodes.get_mut(&dir) {
                    entry.children.insert(name, id);
                }
                let qid = state.qid(id);
                let mut w = Writer::new(RSYMLINK);
                w.qid(qid);
                send(w.finish()?, response, tag)
            }
            TMKNOD => {
                let fid = r.u32()?;
                let name = String::from(r.string()?);
                let mode = r.u32()?;
                let _major = r.u32()?;
                let _minor = r.u32()?;
                let gid = r.u32()?;
                r.done()?;
                if state.fault == Some(Fault::MknodError) {
                    return send(error_msg(Errno::EACCES), response, tag);
                }
                let Some(dir) = state.fids.get(&fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                if !state.is_dir(dir) {
                    return send(error_msg(Errno::ENOTDIR), response, tag);
                }
                if state.child(dir, &name).is_some() {
                    return send(error_msg(Errno::EEXIST), response, tag);
                }
                let mut node = MockNode::file(mode, b"");
                node.gid = gid;
                let id = state.add_node(node, dir);
                if let Some(entry) = state.nodes.get_mut(&dir) {
                    entry.children.insert(name, id);
                }
                let qid = state.qid(id);
                let mut w = Writer::new(RMKNOD);
                w.qid(qid);
                send(w.finish()?, response, tag)
            }
            TLINK => {
                let dir_fid = r.u32()?;
                let fid = r.u32()?;
                let name = String::from(r.string()?);
                r.done()?;
                if state.fault == Some(Fault::LinkError) {
                    return send(error_msg(Errno::EACCES), response, tag);
                }
                let Some(dir) = state.fids.get(&dir_fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                if !state.is_dir(dir) {
                    return send(error_msg(Errno::ENOTDIR), response, tag);
                }
                let Some(target) = state.fids.get(&fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                if state.child(dir, &name).is_some() {
                    return send(error_msg(Errno::EEXIST), response, tag);
                }
                if let Some(entry) = state.nodes.get_mut(&target) {
                    entry.nlink = entry.nlink.saturating_add(1);
                }
                if let Some(entry) = state.nodes.get_mut(&dir) {
                    entry.children.insert(name, target);
                }
                let w = Writer::new(RLINK);
                send(w.finish()?, response, tag)
            }
            TRENAMEAT => {
                let old_dir_fid = r.u32()?;
                let old_name = String::from(r.string()?);
                let new_dir_fid = r.u32()?;
                let new_name = String::from(r.string()?);
                r.done()?;
                if state.fault == Some(Fault::RenameError) {
                    return send(error_msg(Errno::EACCES), response, tag);
                }
                let Some(old_dir) = state.fids.get(&old_dir_fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                let Some(new_dir) = state.fids.get(&new_dir_fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                if !state.is_dir(old_dir) || !state.is_dir(new_dir) {
                    return send(error_msg(Errno::ENOTDIR), response, tag);
                }
                let Some(source) = state.child(old_dir, &old_name) else {
                    return send(error_msg(Errno::ENOENT), response, tag);
                };
                if old_dir == new_dir && old_name == new_name {
                    let w = Writer::new(RRENAMEAT);
                    return send(w.finish()?, response, tag);
                }
                if let Some(existing) = state.child(new_dir, &new_name) {
                    if existing == source {
                        let w = Writer::new(RRENAMEAT);
                        return send(w.finish()?, response, tag);
                    }
                    if state.is_dir(existing) {
                        let empty = state
                            .nodes
                            .get(&existing)
                            .is_some_and(|node| node.children.is_empty());
                        if !empty {
                            return send(error_msg(Errno::ENOTEMPTY), response, tag);
                        }
                    }
                    if let Some(entry) = state.nodes.get_mut(&new_dir) {
                        entry.children.remove(&new_name);
                    }
                    if let Some(entry) = state.nodes.get_mut(&existing)
                        && entry.qtype & QT_DIR == 0
                    {
                        entry.nlink = entry.nlink.saturating_sub(1);
                    }
                }
                if let Some(entry) = state.nodes.get_mut(&old_dir) {
                    entry.children.remove(&old_name);
                }
                if let Some(entry) = state.nodes.get_mut(&new_dir) {
                    entry.children.insert(new_name.clone(), source);
                }
                if let Some(entry) = state.nodes.get_mut(&source) {
                    entry.parent = new_dir;
                }
                state.last_rename = Some((old_name, new_name));
                if state.fault == Some(Fault::MalformedRename) {
                    let mut w = Writer::new(RRENAMEAT);
                    w.u32(0);
                    return send(w.finish()?, response, tag);
                }
                let w = Writer::new(RRENAMEAT);
                send(w.finish()?, response, tag)
            }
            TUNLINKAT => {
                let dir_fid = r.u32()?;
                let name = String::from(r.string()?);
                let flags = r.u32()?;
                r.done()?;
                if state.fault == Some(Fault::UnlinkError) {
                    return send(error_msg(Errno::EACCES), response, tag);
                }
                let Some(dir) = state.fids.get(&dir_fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                if !state.is_dir(dir) {
                    return send(error_msg(Errno::ENOTDIR), response, tag);
                }
                let Some(child) = state.child(dir, &name) else {
                    return send(error_msg(Errno::ENOENT), response, tag);
                };
                let is_dir = state.is_dir(child);
                if flags & AT_REMOVEDIR != 0 {
                    if !is_dir {
                        return send(error_msg(Errno::ENOTDIR), response, tag);
                    }
                    let non_empty = state
                        .nodes
                        .get(&child)
                        .is_some_and(|node| !node.children.is_empty());
                    if non_empty {
                        return send(error_msg(Errno::ENOTEMPTY), response, tag);
                    }
                } else if is_dir {
                    return send(error_msg(Errno::EISDIR), response, tag);
                }
                if let Some(entry) = state.nodes.get_mut(&dir) {
                    entry.children.remove(&name);
                }
                if !is_dir && let Some(entry) = state.nodes.get_mut(&child) {
                    entry.nlink = entry.nlink.saturating_sub(1);
                }
                if state.fault == Some(Fault::MalformedUnlink) {
                    let mut w = Writer::new(RUNLINKAT);
                    w.u32(0);
                    return send(w.finish()?, response, tag);
                }
                let w = Writer::new(RUNLINKAT);
                send(w.finish()?, response, tag)
            }
            TREADLINK => {
                let fid = r.u32()?;
                r.done()?;
                let Some(node) = state.fids.get(&fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                if state.fault == Some(Fault::ReadlinkError) {
                    return send(error_msg(Errno::EIO), response, tag);
                }
                let Some(entry) = state.nodes.get(&node) else {
                    return send(error_msg(Errno::ENOENT), response, tag);
                };
                if entry.qtype & QT_SYMLINK == 0 {
                    return send(error_msg(Errno::EINVAL), response, tag);
                }
                let Ok(target) = core::str::from_utf8(&entry.data) else {
                    return send(error_msg(Errno::EIO), response, tag);
                };
                let mut w = Writer::new(RREADLINK);
                w.string(target)?;
                send(w.finish()?, response, tag)
            }
            TSETATTR => {
                let fid = r.u32()?;
                let valid = r.u32()?;
                let mode = r.u32()?;
                let uid = r.u32()?;
                let gid = r.u32()?;
                let size = r.u64()?;
                let atime = Timespec::new(r.u64()? as i64, r.u64()? as i64);
                let mtime = Timespec::new(r.u64()? as i64, r.u64()? as i64);
                r.done()?;
                if state.fault == Some(Fault::SetattrError) {
                    return send(error_msg(Errno::EPERM), response, tag);
                }
                let Some(node) = state.fids.get(&fid).copied() else {
                    return send(error_msg(Errno::EBADF), response, tag);
                };
                let Some(entry) = state.nodes.get_mut(&node) else {
                    return send(error_msg(Errno::ENOENT), response, tag);
                };
                if valid & SETATTR_MODE != 0 {
                    entry.mode = (entry.mode & S_IFMT) | (mode & 0o7777);
                }
                if valid & SETATTR_UID != 0 {
                    entry.uid = uid;
                }
                if valid & SETATTR_GID != 0 {
                    entry.gid = gid;
                }
                if valid & SETATTR_SIZE != 0 && entry.qtype & QT_DIR == 0 {
                    let size = usize::try_from(size).map_err(|_| KernelError::InvalidArgument)?;
                    entry.data.resize(size, 0);
                }
                if valid & SETATTR_ATIME != 0 {
                    entry.atime = atime;
                }
                if valid & SETATTR_MTIME != 0 {
                    entry.mtime = mtime;
                }
                state.last_setattr = Some(SetattrCall {
                    valid,
                    mode,
                    uid,
                    gid,
                    size,
                    atime,
                    mtime,
                });
                let mut w = Writer::new(RSETATTR);
                if state.fault == Some(Fault::MalformedSetattr) {
                    w.u8(0);
                }
                send(w.finish()?, response, tag)
            }
            TFSYNC => {
                let _fid = r.u32()?;
                let _datasync = r.u32()?;
                r.done()?;
                state.syncs += 1;
                let w = Writer::new(RFSYNC);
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

fn mount_with_msize(msize: u32) -> (MockChannel, NinePFs) {
    let mock = MockChannel::new();
    mock.set_server_msize(msize);
    let fs = NinePFs::new(Arc::new(mock.clone()), "host0").unwrap();
    (mock, fs)
}

fn assert_fids_clean(mock: &MockChannel) {
    assert_eq!(mock.active(), vec![ROOT_FID]);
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
    assert_eq!(root.uid(), 0);
    assert_eq!(root.gid(), 0);
    assert_eq!(root.cache_id(), None);
    assert_eq!(root.filesystem_id(), Some(fs.fs_id()));
    assert!(!root.cache_sharable());
    assert_eq!(mock.attach_tag(), Some(String::from("host0")));
    assert_fids_clean(&mock);
    fs.sync().unwrap();
    assert_eq!(mock.syncs(), 1);
    assert_fids_clean(&mock);
}

#[test]
fn lookup_read_and_lookup_errors() {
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
    assert_fids_clean(&mock);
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
    assert_fids_clean(&mock);
}

#[test]
fn readdir_parses_dotl_entries_and_types() {
    let (mock, fs) = mount();
    let entries = fs.root().readdir().unwrap();
    let mut names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, vec![".", "..", "denied", "dir", "hello.txt"]);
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
    assert_fids_clean(&mock);
}

#[test]
fn create_write_read_and_truncate() {
    let (mock, fs) = mount();
    let root = fs.root();
    let file = root.create("new.txt", Mode::new(0o644)).unwrap();
    assert_eq!(file.file_type(), FileType::File);
    assert_eq!(file.mode(), Mode::new(0o100644));
    assert_eq!(file.size(), 0);
    assert_eq!(file.write(0, b"abc").unwrap(), 3);
    assert_eq!(file.size(), 3);
    assert_eq!(file.write(3, b"def").unwrap(), 3);
    assert_eq!(file.size(), 6);
    let mut buf = [0u8; 6];
    assert_eq!(file.read(0, &mut buf).unwrap(), 6);
    assert_eq!(&buf, b"abcdef");
    file.truncate(2).unwrap();
    assert_eq!(file.size(), 2);
    let mut short = [0u8; 4];
    assert_eq!(file.read(0, &mut short).unwrap(), 2);
    assert_eq!(&short[..2], b"ab");
    file.truncate(4).unwrap();
    let mut grown = [0u8; 4];
    assert_eq!(file.read(0, &mut grown).unwrap(), 4);
    assert_eq!(&grown, b"ab\0\0");
    assert_eq!(root.lookup("new.txt").unwrap().ino(), file.ino());
    assert_eq!(
        root.create("new.txt", Mode::new(0o644)).err().unwrap(),
        KernelError::Abi(Errno::EEXIST)
    );
    assert_fids_clean(&mock);
}

#[test]
fn write_splits_to_msize_and_rejects_oversized_count() {
    let (mock, fs) = mount_with_msize(512);
    assert_eq!(fs.msize(), 512);
    let file = fs.root().create("big", Mode::new(0o600)).unwrap();
    let data = vec![0x5au8; 1000];
    assert_eq!(file.write(0, &data).unwrap(), 1000);
    assert_eq!(mock.write_counts(), vec![489, 489, 22]);
    let mut out = vec![0u8; 1000];
    assert_eq!(file.read(0, &mut out).unwrap(), 1000);
    assert_eq!(out, data);
    assert_fids_clean(&mock);
    mock.set_fault(Some(Fault::HugeWrite));
    assert_eq!(file.write(0, b"x").unwrap_err(), KernelError::Corrupted);
    assert_fids_clean(&mock);
}

#[test]
fn mkdir_mknod_symlink_and_readlink() {
    let (mock, fs) = mount();
    let root = fs.root();
    let dir = root.mkdir("d", Mode::new(0o750)).unwrap();
    assert_eq!(dir.file_type(), FileType::Dir);
    assert_eq!(dir.mode(), Mode::new(0o040750));
    let fifo = dir.mknod("fifo", Mode::new(S_IFIFO | 0o644), 0).unwrap();
    assert_eq!(fifo.file_type(), FileType::Fifo);
    assert_eq!(fifo.mode(), Mode::new(S_IFIFO | 0o644));
    let reg = dir.mknod("reg", Mode::new(S_IFREG | 0o600), 0).unwrap();
    assert_eq!(reg.file_type(), FileType::File);
    assert_eq!(
        dir.mknod("chr", Mode::new(crate::vfs::S_IFCHR | 0o600), 0)
            .err()
            .unwrap(),
        KernelError::Abi(Errno::EOPNOTSUPP)
    );
    let link = root.symlink("link", "d/reg").unwrap();
    assert_eq!(link.file_type(), FileType::Symlink);
    assert_eq!(link.mode(), Mode::new(0o120777));
    assert_eq!(link.size(), 5);
    let mut buf = [0u8; 8];
    assert_eq!(link.read(0, &mut buf).unwrap(), 5);
    assert_eq!(&buf[..5], b"d/reg");
    assert_eq!(
        link.write(0, b"x").unwrap_err(),
        KernelError::Abi(Errno::EINVAL)
    );
    assert_eq!(
        link.truncate(0).unwrap_err(),
        KernelError::Abi(Errno::EINVAL)
    );
    assert_fids_clean(&mock);
}

#[test]
fn hard_link_rename_and_stale_wrapper() {
    let (mock, fs) = mount();
    let root = fs.root();
    let file = root.create("a", Mode::new(0o644)).unwrap();
    file.write(0, b"data").unwrap();
    root.hard_link("b", &file).unwrap();
    let b = root.lookup("b").unwrap();
    assert_eq!(b.ino(), file.ino());
    assert_eq!(b.size(), 4);
    assert_eq!(mock.node(file.ino().get()).unwrap().nlink, 2);
    let dir = root.mkdir("d", Mode::new(0o755)).unwrap();
    root.rename("a", &dir, "moved").unwrap();
    assert_eq!(
        mock.last_rename(),
        Some((String::from("a"), String::from("moved")))
    );
    assert_eq!(
        root.lookup("a").err().unwrap(),
        KernelError::Abi(Errno::ENOENT)
    );
    let moved = dir.lookup("moved").unwrap();
    assert_eq!(moved.ino(), file.ino());
    let mut buf = [0u8; 4];
    assert_eq!(moved.read(0, &mut buf).unwrap(), 4);
    assert_eq!(&buf, b"data");
    assert_eq!(
        file.read(0, &mut buf).unwrap_err(),
        KernelError::Abi(Errno::ENOENT)
    );
    let other = MockChannel::new();
    let other_fs = NinePFs::new(Arc::new(other), "host1").unwrap();
    assert_eq!(
        root.rename("b", &other_fs.root(), "x").unwrap_err(),
        KernelError::Abi(Errno::EXDEV)
    );
    assert_eq!(
        root.hard_link("x", &other_fs.root()).unwrap_err(),
        KernelError::Abi(Errno::EXDEV)
    );
    assert_fids_clean(&mock);
}

#[test]
fn unlink_rmdir_and_errno_mapping() {
    let (mock, fs) = mount();
    let root = fs.root();
    let dir = root.mkdir("d", Mode::new(0o755)).unwrap();
    dir.create("f", Mode::new(0o644)).unwrap();
    assert_eq!(
        root.rmdir("d").unwrap_err(),
        KernelError::Abi(Errno::ENOTEMPTY)
    );
    assert_eq!(
        root.unlink("d").unwrap_err(),
        KernelError::Abi(Errno::EISDIR)
    );
    dir.unlink("f").unwrap();
    root.rmdir("d").unwrap();
    assert_eq!(
        root.lookup("d").err().unwrap(),
        KernelError::Abi(Errno::ENOENT)
    );
    assert_eq!(
        root.unlink("missing").unwrap_err(),
        KernelError::Abi(Errno::ENOENT)
    );
    assert_fids_clean(&mock);
}

#[test]
fn setattr_updates_mode_owner_times_and_size() {
    let (mock, fs) = mount();
    let root = fs.root();
    let file = root.create("f", Mode::new(0o644)).unwrap();
    file.write(0, b"abcdef").unwrap();
    file.set_mode(Mode::new(0o600)).unwrap();
    assert_eq!(file.mode(), Mode::new(0o100600));
    file.set_owner(1000, 1001).unwrap();
    assert_eq!(file.uid(), 1000);
    assert_eq!(file.gid(), 1001);
    let atime = Timespec::new(11, 1);
    let mtime = Timespec::new(22, 2);
    file.set_times(Some(atime), Some(mtime)).unwrap();
    assert_eq!(file.atime(), atime);
    assert_eq!(file.mtime(), mtime);
    assert_eq!(file.ctime(), mtime);
    let call = mock.last_setattr().unwrap();
    assert_eq!(
        call.valid,
        SETATTR_ATIME | SETATTR_MTIME | SETATTR_ATIME_SET | SETATTR_MTIME_SET
    );
    assert_eq!(call.atime, atime);
    assert_eq!(call.mtime, mtime);
    file.truncate(3).unwrap();
    assert_eq!(file.size(), 3);
    let call = mock.last_setattr().unwrap();
    assert_eq!(call.valid, SETATTR_SIZE);
    assert_eq!(call.size, 3);
    assert_eq!(root.lookup("f").unwrap().mode(), Mode::new(0o100600));
    assert_eq!(root.lookup("f").unwrap().uid(), 1000);
    assert_eq!(root.lookup("f").unwrap().gid(), 1001);
    assert_eq!(root.lookup("f").unwrap().size(), 3);
    assert_fids_clean(&mock);
}

#[test]
fn mutation_errors_release_temporary_fids() {
    let (mock, fs) = mount();
    let root = fs.root();
    mock.set_fault(Some(Fault::CreateError));
    assert_eq!(
        root.create("a", Mode::new(0o644)).err().unwrap(),
        KernelError::Abi(Errno::EACCES)
    );
    assert_fids_clean(&mock);
    mock.set_fault(Some(Fault::MkdirError));
    assert_eq!(
        root.mkdir("d", Mode::new(0o755)).err().unwrap(),
        KernelError::Abi(Errno::EACCES)
    );
    assert_fids_clean(&mock);
    mock.set_fault(Some(Fault::SymlinkError));
    assert_eq!(
        root.symlink("s", "x").err().unwrap(),
        KernelError::Abi(Errno::EACCES)
    );
    assert_fids_clean(&mock);
    mock.set_fault(Some(Fault::MknodError));
    assert_eq!(
        root.mknod("f", Mode::new(S_IFIFO | 0o600), 0)
            .err()
            .unwrap(),
        KernelError::Abi(Errno::EACCES)
    );
    assert_fids_clean(&mock);
    mock.set_fault(None);
    let file = root.create("file", Mode::new(0o644)).unwrap();
    mock.set_fault(Some(Fault::LinkError));
    assert_eq!(
        root.hard_link("link", &file).unwrap_err(),
        KernelError::Abi(Errno::EACCES)
    );
    assert_fids_clean(&mock);
    mock.set_fault(Some(Fault::RenameError));
    assert_eq!(
        root.rename("file", &root, "renamed").unwrap_err(),
        KernelError::Abi(Errno::EACCES)
    );
    assert_fids_clean(&mock);
    mock.set_fault(Some(Fault::UnlinkError));
    assert_eq!(
        root.unlink("hello.txt").unwrap_err(),
        KernelError::Abi(Errno::EACCES)
    );
    assert_fids_clean(&mock);
    mock.set_fault(None);
    let link = root.symlink("s", "target").unwrap();
    mock.set_fault(Some(Fault::ReadlinkError));
    let mut buf = [0u8; 8];
    assert_eq!(
        link.read(0, &mut buf).unwrap_err(),
        KernelError::Abi(Errno::EIO)
    );
    assert_fids_clean(&mock);
    mock.set_fault(Some(Fault::SetattrError));
    assert_eq!(
        file.set_mode(Mode::new(0o600)).unwrap_err(),
        KernelError::Abi(Errno::EPERM)
    );
    assert_fids_clean(&mock);
}

#[test]
fn malformed_mutation_replies_are_corrupted() {
    let (mock, fs) = mount();
    let root = fs.root();
    mock.set_fault(Some(Fault::MalformedCreate));
    assert_eq!(
        root.create("a", Mode::new(0o644)).err().unwrap(),
        KernelError::Corrupted
    );
    assert_fids_clean(&mock);
    let file = root.lookup("hello.txt").unwrap();
    mock.set_fault(Some(Fault::MalformedWrite));
    assert_eq!(file.write(0, b"x").unwrap_err(), KernelError::Corrupted);
    assert_fids_clean(&mock);
    mock.set_fault(Some(Fault::MalformedMkdir));
    assert_eq!(
        root.mkdir("d", Mode::new(0o755)).err().unwrap(),
        KernelError::Corrupted
    );
    assert_fids_clean(&mock);
    mock.set_fault(Some(Fault::MalformedSetattr));
    assert_eq!(
        file.set_mode(Mode::new(0o600)).unwrap_err(),
        KernelError::Corrupted
    );
    assert_fids_clean(&mock);
    mock.set_fault(Some(Fault::MalformedUnlink));
    assert_eq!(
        root.unlink("hello.txt").unwrap_err(),
        KernelError::Corrupted
    );
    assert_fids_clean(&mock);
    mock.set_fault(None);
    root.create("renamed", Mode::new(0o644)).unwrap();
    mock.set_fault(Some(Fault::MalformedRename));
    assert_eq!(
        root.rename("renamed", &root, "final").unwrap_err(),
        KernelError::Corrupted
    );
    assert_fids_clean(&mock);
}

#[test]
fn getattr_error_releases_walk_fid() {
    let (mock, fs) = mount();
    mock.set_fault(Some(Fault::GetattrError));
    assert_eq!(
        fs.root().lookup("hello.txt").err().unwrap(),
        KernelError::Abi(Errno::EIO)
    );
    assert_fids_clean(&mock);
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
    assert_fids_clean(&mock);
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
    assert_fids_clean(&mock);
}

#[test]
fn malformed_walk_reply_is_corrupted_and_clunks() {
    let (mock, fs) = mount();
    mock.set_fault(Some(Fault::MalformedWalk));
    assert_eq!(
        fs.root().lookup("hello.txt").err().unwrap(),
        KernelError::Corrupted
    );
    assert_fids_clean(&mock);
}

#[test]
fn malformed_dirent_reply_is_corrupted() {
    let (mock, fs) = mount();
    mock.set_fault(Some(Fault::MalformedDirent));
    assert_eq!(fs.root().readdir().unwrap_err(), KernelError::Corrupted);
    assert_fids_clean(&mock);
}

#[test]
fn rread_count_beyond_payload_is_rejected() {
    let (mock, fs) = mount();
    let hello = fs.root().lookup("hello.txt").unwrap();
    mock.set_fault(Some(Fault::HugeRead));
    let mut buf = [0u8; 4];
    assert_eq!(hello.read(0, &mut buf).unwrap_err(), KernelError::Corrupted);
    assert_fids_clean(&mock);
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
    assert_fids_clean(&mock);
}
