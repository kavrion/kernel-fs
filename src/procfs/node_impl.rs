//! Inode behaviour for synthetic procfs nodes.

use super::*;

impl Node {
    pub(super) fn ino(self) -> u64 {
        match self {
            Self::Root => ROOT_INO,
            Self::Sys(node) => node.ino(),
            Self::StaticFile(file) => file.ino(),
            Self::Process(pid) => pid_ino(pid.fallback()),
            Self::ProcessFile { pid, file } => pid_ino(pid.fallback()).wrapping_add(file.offset()),
            Self::FdDir(pid) => pid_ino(pid.fallback()).wrapping_add(FD_DIR_OFFSET),
            Self::FdLink { pid, fd } => pid_ino(pid.fallback()).wrapping_add(FD_LINK_OFFSET + fd),
            Self::FdInfoDir(pid) => pid_ino(pid.fallback()).wrapping_add(FDINFO_DIR_OFFSET),
            Self::FdInfoFile { pid, fd } => {
                pid_ino(pid.fallback()).wrapping_add(FDINFO_FILE_OFFSET + fd)
            }
            Self::ExeLink(pid) => pid_ino(pid.fallback()).wrapping_add(EXE_LINK_OFFSET),
            Self::RootLink(pid) => pid_ino(pid.fallback()).wrapping_add(ROOT_LINK_OFFSET),
            Self::CwdLink(pid) => pid_ino(pid.fallback()).wrapping_add(CWD_LINK_OFFSET),
            Self::NsDir(pid) => pid_ino(pid.fallback()).wrapping_add(NS_DIR_OFFSET),
            Self::NsMnt(pid) => pid_ino(pid.fallback()).wrapping_add(NS_MNT_OFFSET),
            Self::NsUts(pid) => pid_ino(pid.fallback()).wrapping_add(NS_UTS_OFFSET),
            Self::TaskDir(pid) => pid_ino(pid.fallback()).wrapping_add(TASK_DIR_OFFSET),
            Self::Task(pid, tid) => task_ino(pid.fallback(), tid),
            Self::TaskFile { pid, tid, file } => {
                task_ino(pid.fallback(), tid).wrapping_add(file.offset())
            }
            Self::NetDir => NET_INO_BASE,
            Self::NetFile(file) => file.ino(),
        }
    }
    pub(super) fn mode(self) -> Mode {
        match self {
            Self::Root
            | Self::Process(_)
            | Self::FdDir(_)
            | Self::FdInfoDir(_)
            | Self::NsDir(_)
            | Self::TaskDir(_)
            | Self::Task(_, _)
            | Self::NetDir => Mode::new(ROOT_MODE),
            Self::Sys(node) => node.mode(),
            Self::StaticFile(StaticFile::Kmsg) => Mode::new(S_IFREG | 0o400),
            Self::StaticFile(_) | Self::FdInfoFile { .. } | Self::NetFile(_) => {
                Mode::new(FILE_MODE)
            }
            Self::ProcessFile {
                file: ProcessFile::OomScoreAdj | ProcessFile::LoginUid | ProcessFile::Comm,
                ..
            }
            | Self::TaskFile {
                file: ProcessFile::OomScoreAdj | ProcessFile::LoginUid | ProcessFile::Comm,
                ..
            } => Mode::new(S_IFREG | 0o644),
            Self::ProcessFile {
                file: ProcessFile::Mem,
                ..
            }
            | Self::TaskFile {
                file: ProcessFile::Mem,
                ..
            } => Mode::new(S_IFREG | 0o600),
            Self::ProcessFile { .. } | Self::TaskFile { .. } => Mode::new(FILE_MODE),
            Self::FdLink { .. }
            | Self::ExeLink(_)
            | Self::RootLink(_)
            | Self::CwdLink(_)
            | Self::NsMnt(_)
            | Self::NsUts(_) => Mode::new(LINK_MODE),
        }
    }
    pub(super) fn size(self) -> u64 {
        match self {
            Self::Root
            | Self::Process(_)
            | Self::FdDir(_)
            | Self::FdInfoDir(_)
            | Self::NsDir(_)
            | Self::TaskDir(_)
            | Self::Task(_, _)
            | Self::NetDir => 0,
            Self::Sys(node) => node
                .content()
                .map_or(0, |data| u64::try_from(data.len()).unwrap_or(u64::MAX)),
            Self::StaticFile(file) => file.content().len() as u64,
            Self::ProcessFile { pid, file } => process_content(pid, file)
                .map_or(0, |data| u64::try_from(data.len()).unwrap_or(u64::MAX)),
            Self::TaskFile { tid, file, .. } => process_content(ProcPid::Fixed(tid), file)
                .map_or(0, |data| u64::try_from(data.len()).unwrap_or(u64::MAX)),
            Self::FdLink { pid, fd } => {
                let name = format!("fd/{fd}");
                link_content(pid, &name).map_or(0, |data| u64::try_from(data.len()).unwrap_or(0))
            }
            Self::FdInfoFile { pid, fd } => fdinfo_content(pid, fd)
                .map_or(0, |data| u64::try_from(data.len()).unwrap_or(u64::MAX)),
            Self::ExeLink(pid) => {
                link_content(pid, "exe").map_or(0, |data| u64::try_from(data.len()).unwrap_or(0))
            }
            Self::RootLink(pid) => {
                link_content(pid, "root").map_or(0, |data| u64::try_from(data.len()).unwrap_or(0))
            }
            Self::CwdLink(pid) => {
                link_content(pid, "cwd").map_or(0, |data| u64::try_from(data.len()).unwrap_or(0))
            }
            Self::NsMnt(_) | Self::NsUts(_) => 0,
            Self::NetFile(file) => net_content(file).len() as u64,
        }
    }
    pub(super) fn lookup(self, name: &str) -> KernelResult<InodeRef> {
        match self {
            Self::Root => root_lookup(name),
            Self::Process(pid) => process_lookup(pid, name),
            Self::FdDir(pid) => fd_lookup(pid, name),
            Self::FdInfoDir(pid) => fdinfo_lookup(pid, name),
            Self::NsDir(pid) => ns_lookup(pid, name),
            Self::TaskDir(pid) => task_lookup(pid, name),
            Self::Task(pid, tid) => task_file_lookup(pid, tid, name),
            Self::NetDir => net_lookup(name),
            Self::Sys(node) => node
                .lookup(name)
                .map(|child| wrap(Node::Sys(child)))
                .ok_or(KernelError::NotFound),
            Self::StaticFile(_)
            | Self::ProcessFile { .. }
            | Self::FdLink { .. }
            | Self::FdInfoFile { .. }
            | Self::ExeLink(_)
            | Self::RootLink(_)
            | Self::CwdLink(_)
            | Self::NsMnt(_)
            | Self::NsUts(_)
            | Self::TaskFile { .. }
            | Self::NetFile(_) => Err(KernelError::Abi(Errno::ENOTDIR)),
        }
    }
    pub(super) fn readdir(self) -> KernelResult<Vec<DirEntry>> {
        match self {
            Self::Root => Ok(root_entries()),
            Self::Process(pid) => process_entries(pid),
            Self::FdDir(pid) => fd_entries(pid),
            Self::FdInfoDir(pid) => fdinfo_entries(pid),
            Self::NsDir(pid) => ns_entries(pid),
            Self::TaskDir(pid) => task_entries(pid),
            Self::Task(pid, tid) => task_file_entries(pid, tid),
            Self::NetDir => Ok(net_entries()),
            Self::Sys(node) => node.entries(),
            Self::StaticFile(_)
            | Self::ProcessFile { .. }
            | Self::FdLink { .. }
            | Self::FdInfoFile { .. }
            | Self::ExeLink(_)
            | Self::RootLink(_)
            | Self::CwdLink(_)
            | Self::NsMnt(_)
            | Self::NsUts(_)
            | Self::TaskFile { .. }
            | Self::NetFile(_) => Err(KernelError::Abi(Errno::ENOTDIR)),
        }
    }
    pub(super) fn read(self, offset: u64, buf: &mut [u8]) -> KernelResult<usize> {
        check_access(self, false)?;
        match self {
            Self::Sys(node) => return node.read(offset, buf),
            Self::ProcessFile {
                pid,
                file: ProcessFile::Mem,
            } => {
                let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
                let Some(backend) = backend() else {
                    return Err(KernelError::Abi(Errno::EIO));
                };
                return backend
                    .read_memory(resolved, offset, buf)
                    .unwrap_or(Err(KernelError::Abi(Errno::EIO)));
            }
            Self::TaskFile {
                tid,
                file: ProcessFile::Mem,
                ..
            } => {
                let Some(backend) = backend() else {
                    return Err(KernelError::Abi(Errno::EIO));
                };
                return backend
                    .read_memory(tid, offset, buf)
                    .unwrap_or(Err(KernelError::Abi(Errno::EIO)));
            }
            Self::NetFile(file) => {
                let data = net_content(file);
                return Ok(copy_out(&data, offset, buf));
            }
            _ => {}
        }
        let data = match self {
            Self::StaticFile(file) => file.content(),
            Self::ProcessFile { pid, file } => {
                process_content(pid, file).ok_or(KernelError::NotFound)?
            }
            Self::TaskFile { tid, file, .. } => {
                process_content(ProcPid::Fixed(tid), file).ok_or(KernelError::NotFound)?
            }
            Self::FdLink { pid, fd } => {
                let name = format!("fd/{fd}");
                link_content(pid, &name).ok_or(KernelError::NotFound)?
            }
            Self::FdInfoFile { pid, fd } => fdinfo_content(pid, fd).ok_or(KernelError::NotFound)?,
            Self::ExeLink(pid) => link_content(pid, "exe").ok_or(KernelError::NotFound)?,
            Self::RootLink(pid) => link_content(pid, "root").ok_or(KernelError::NotFound)?,
            Self::CwdLink(pid) => link_content(pid, "cwd").ok_or(KernelError::NotFound)?,
            Self::NsMnt(_) | Self::NsUts(_) => {
                return Err(KernelError::Abi(Errno::EINVAL));
            }
            Self::Root
            | Self::Sys(_)
            | Self::Process(_)
            | Self::FdDir(_)
            | Self::FdInfoDir(_)
            | Self::NsDir(_)
            | Self::TaskDir(_)
            | Self::Task(_, _)
            | Self::NetDir
            | Self::NetFile(_) => {
                return Err(KernelError::Abi(Errno::EISDIR));
            }
        };
        Ok(copy_out(&data, offset, buf))
    }

    pub(super) fn write(self, _offset: u64, data: &[u8]) -> KernelResult<usize> {
        check_access(self, true)?;
        match self {
            Self::Sys(node) => node.write(data),
            Self::ProcessFile {
                file: ProcessFile::OomScoreAdj,
                ..
            }
            | Self::TaskFile {
                file: ProcessFile::OomScoreAdj,
                ..
            } => {
                let text = core::str::from_utf8(data)
                    .map_err(|_| KernelError::InvalidArgument)?
                    .trim();
                let value = text
                    .parse::<i32>()
                    .map_err(|_| KernelError::InvalidArgument)?;
                if !(-1000..=1000).contains(&value) {
                    return Err(KernelError::InvalidArgument);
                }
                Ok(data.len())
            }
            Self::ProcessFile {
                pid,
                file: ProcessFile::LoginUid,
            } => {
                write_loginuid(pid.fallback(), data)?;
                Ok(data.len())
            }
            Self::TaskFile {
                tid,
                file: ProcessFile::LoginUid,
                ..
            } => {
                write_loginuid(tid, data)?;
                Ok(data.len())
            }
            Self::ProcessFile {
                pid,
                file: ProcessFile::Comm,
            } => {
                write_comm(pid.resolve().ok_or(KernelError::NotFound)?, data)?;
                Ok(data.len())
            }
            Self::TaskFile {
                tid,
                file: ProcessFile::Comm,
                ..
            } => {
                write_comm(tid, data)?;
                Ok(data.len())
            }
            _ => Err(KernelError::Abi(Errno::EROFS)),
        }
    }
}
