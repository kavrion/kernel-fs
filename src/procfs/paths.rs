//! Path lookup, directory listings and `/proc/net` helpers for procfs.

use super::*;

pub(super) fn root_lookup(name: &str) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    if name == "self" {
        return Ok(wrap(Node::Process(ProcPid::SelfRef)));
    }
    if name == "sys" {
        return Ok(wrap(Node::Sys(sysctl::SysNode::Root)));
    }
    if name == "net" {
        return Ok(wrap(Node::NetDir));
    }
    if let Some(file) = StaticFile::from_name(name) {
        return Ok(wrap(Node::StaticFile(file)));
    }
    let Ok(pid) = name.parse::<u64>() else {
        return Err(KernelError::NotFound);
    };
    if process_exists(pid) {
        Ok(wrap(Node::Process(ProcPid::Fixed(pid))))
    } else {
        Err(KernelError::NotFound)
    }
}
pub(super) fn root_entries() -> Vec<DirEntry> {
    let mut entries = Vec::new();
    push_dots(&mut entries, ROOT_INO, ROOT_INO);
    for file in StaticFile::ALL {
        entries.push(DirEntry::new(
            String::from(file.name()),
            Ino::new(file.ino()),
            FileType::File,
        ));
    }
    let self_ino = match backend() {
        Some(backend) => pid_ino(backend.self_pid()),
        None => pid_ino(FALLBACK_PID),
    };
    entries.push(DirEntry::new(
        String::from("self"),
        Ino::new(self_ino),
        FileType::Dir,
    ));
    entries.push(DirEntry::new(
        String::from("sys"),
        Ino::new(sysctl::SysNode::Root.ino()),
        FileType::Dir,
    ));
    entries.push(DirEntry::new(
        String::from("net"),
        Ino::new(NET_INO_BASE),
        FileType::Dir,
    ));
    match backend() {
        Some(backend) => {
            let mut shown = Vec::new();
            for pid in backend.process_ids() {
                if shown.contains(&pid) {
                    continue;
                }
                shown.push(pid);
                entries.push(DirEntry::new(
                    format!("{pid}"),
                    Ino::new(pid_ino(pid)),
                    FileType::Dir,
                ));
            }
        }
        None => entries.push(DirEntry::new(
            format!("{FALLBACK_PID}"),
            Ino::new(pid_ino(FALLBACK_PID)),
            FileType::Dir,
        )),
    }
    entries
}
pub(super) fn process_lookup(pid: ProcPid, name: &str) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    match backend() {
        Some(_) => {
            let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
            if !process_exists(resolved) {
                return Err(KernelError::NotFound);
            }
            let node = match name {
                "stat" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Stat,
                },
                "status" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Status,
                },
                "cmdline" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Cmdline,
                },
                "maps" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Maps,
                },
                "mountinfo" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Mountinfo,
                },
                "cgroup" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Cgroup,
                },
                "oom_score" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::OomScore,
                },
                "oom_score_adj" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::OomScoreAdj,
                },
                "loginuid" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::LoginUid,
                },
                "uid_map" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::UidMap,
                },
                "limits" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Limits,
                },
                "comm" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Comm,
                },
                "statm" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Statm,
                },
                "environ" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Environ,
                },
                "auxv" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Auxv,
                },
                "smaps" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Smaps,
                },
                "io" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Io,
                },
                "sched" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Sched,
                },
                "mem" => Node::ProcessFile {
                    pid,
                    file: ProcessFile::Mem,
                },
                "task" => Node::TaskDir(pid),
                "exe" => Node::ExeLink(pid),
                "root" => Node::RootLink(pid),
                "cwd" => Node::CwdLink(pid),
                "fd" => Node::FdDir(pid),
                "fdinfo" => Node::FdInfoDir(pid),
                "ns" => Node::NsDir(pid),
                _ => return Err(KernelError::NotFound),
            };
            Ok(wrap(node))
        }
        None => {
            if pid.fallback() != FALLBACK_PID {
                return Err(KernelError::NotFound);
            }
            let file = match name {
                "status" => ProcessFile::Status,
                "cmdline" => ProcessFile::Cmdline,
                "mountinfo" => ProcessFile::Mountinfo,
                "cgroup" => ProcessFile::Cgroup,
                "oom_score" => ProcessFile::OomScore,
                "oom_score_adj" => ProcessFile::OomScoreAdj,
                "loginuid" => ProcessFile::LoginUid,
                "uid_map" => ProcessFile::UidMap,
                "limits" => ProcessFile::Limits,
                "comm" => ProcessFile::Comm,
                "statm" => ProcessFile::Statm,
                "environ" => ProcessFile::Environ,
                "auxv" => ProcessFile::Auxv,
                "smaps" => ProcessFile::Smaps,
                "io" => ProcessFile::Io,
                "sched" => ProcessFile::Sched,
                "mem" => ProcessFile::Mem,
                _ => return Err(KernelError::NotFound),
            };
            Ok(wrap(Node::ProcessFile { pid, file }))
        }
    }
}
pub(super) fn process_entries(pid: ProcPid) -> KernelResult<Vec<DirEntry>> {
    let has_backend = backend().is_some();
    let resolved = pid.resolve().unwrap_or(FALLBACK_PID);
    if has_backend && !process_exists(resolved) {
        return Err(KernelError::NotFound);
    }
    if !has_backend && resolved != FALLBACK_PID {
        return Err(KernelError::NotFound);
    }

    let dir_ino = pid_ino(resolved);
    let mut entries = Vec::new();
    push_dots(&mut entries, dir_ino, ROOT_INO);
    let files: &[ProcessFile] = if has_backend {
        &[
            ProcessFile::Stat,
            ProcessFile::Status,
            ProcessFile::Cmdline,
            ProcessFile::Maps,
            ProcessFile::Mountinfo,
            ProcessFile::Cgroup,
            ProcessFile::OomScore,
            ProcessFile::OomScoreAdj,
            ProcessFile::LoginUid,
            ProcessFile::UidMap,
            ProcessFile::Limits,
            ProcessFile::Comm,
            ProcessFile::Statm,
            ProcessFile::Environ,
            ProcessFile::Auxv,
            ProcessFile::Smaps,
            ProcessFile::Io,
            ProcessFile::Sched,
            ProcessFile::Mem,
        ]
    } else {
        &[
            ProcessFile::Status,
            ProcessFile::Cmdline,
            ProcessFile::Mountinfo,
            ProcessFile::Cgroup,
            ProcessFile::OomScore,
            ProcessFile::OomScoreAdj,
            ProcessFile::LoginUid,
            ProcessFile::UidMap,
            ProcessFile::Limits,
            ProcessFile::Comm,
            ProcessFile::Statm,
            ProcessFile::Environ,
            ProcessFile::Auxv,
            ProcessFile::Smaps,
            ProcessFile::Io,
            ProcessFile::Sched,
            ProcessFile::Mem,
        ]
    };
    for file in files {
        entries.push(DirEntry::new(
            String::from(file.name()),
            Ino::new(dir_ino.wrapping_add(file.offset())),
            FileType::File,
        ));
    }
    if has_backend {
        entries.push(DirEntry::new(
            String::from("exe"),
            Ino::new(dir_ino.wrapping_add(EXE_LINK_OFFSET)),
            FileType::Symlink,
        ));
        entries.push(DirEntry::new(
            String::from("root"),
            Ino::new(dir_ino.wrapping_add(ROOT_LINK_OFFSET)),
            FileType::Symlink,
        ));
        entries.push(DirEntry::new(
            String::from("cwd"),
            Ino::new(dir_ino.wrapping_add(CWD_LINK_OFFSET)),
            FileType::Symlink,
        ));
        entries.push(DirEntry::new(
            String::from("fd"),
            Ino::new(dir_ino.wrapping_add(FD_DIR_OFFSET)),
            FileType::Dir,
        ));
        entries.push(DirEntry::new(
            String::from("fdinfo"),
            Ino::new(dir_ino.wrapping_add(FDINFO_DIR_OFFSET)),
            FileType::Dir,
        ));
        entries.push(DirEntry::new(
            String::from("ns"),
            Ino::new(dir_ino.wrapping_add(NS_DIR_OFFSET)),
            FileType::Dir,
        ));
        entries.push(DirEntry::new(
            String::from("task"),
            Ino::new(dir_ino.wrapping_add(TASK_DIR_OFFSET)),
            FileType::Dir,
        ));
    }
    Ok(entries)
}

/// Inode of `/proc/<pid>/task/<tid>` and its children.
pub(super) fn task_ino(tgid: u64, tid: u64) -> u64 {
    TASK_INO_BASE
        .wrapping_add(tgid.wrapping_mul(1_000_000))
        .wrapping_add(tid.wrapping_mul(256))
}

pub(super) fn task_exists(backend: &dyn ProcBackend, resolved: u64, tid: u64) -> bool {
    tid == resolved
        || backend.thread_ids(resolved).contains(&tid)
        || backend.process_ids().contains(&tid)
}

pub(super) fn task_lookup(pid: ProcPid, name: &str) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    let backend = backend().ok_or(KernelError::NotFound)?;
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let tid = name.parse::<u64>().map_err(|_| KernelError::NotFound)?;
    if !task_exists(backend, resolved, tid) {
        return Err(KernelError::NotFound);
    }
    Ok(wrap(Node::Task(pid, tid)))
}

pub(super) fn task_entries(pid: ProcPid) -> KernelResult<Vec<DirEntry>> {
    let backend = backend().ok_or(KernelError::NotFound)?;
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let dir_ino = pid_ino(resolved);
    let mut entries = Vec::new();
    push_dots(&mut entries, dir_ino.wrapping_add(TASK_DIR_OFFSET), dir_ino);
    let mut tids = backend.thread_ids(resolved);
    if !tids.contains(&resolved) {
        tids.insert(0, resolved);
    }
    for tid in tids {
        if entries.iter().any(|entry| entry.name == format!("{tid}")) {
            continue;
        }
        entries.push(DirEntry::new(
            format!("{tid}"),
            Ino::new(task_ino(resolved, tid)),
            FileType::Dir,
        ));
    }
    Ok(entries)
}

pub(super) fn task_file_lookup(pid: ProcPid, tid: u64, name: &str) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    let backend = backend().ok_or(KernelError::NotFound)?;
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) || !task_exists(backend, resolved, tid) {
        return Err(KernelError::NotFound);
    }
    let file = match name {
        "comm" => ProcessFile::Comm,
        "stat" => ProcessFile::Stat,
        "status" => ProcessFile::Status,
        "cmdline" => ProcessFile::Cmdline,
        "statm" => ProcessFile::Statm,
        "maps" => ProcessFile::Maps,
        "smaps" => ProcessFile::Smaps,
        "environ" => ProcessFile::Environ,
        "auxv" => ProcessFile::Auxv,
        "io" => ProcessFile::Io,
        "sched" => ProcessFile::Sched,
        "cgroup" => ProcessFile::Cgroup,
        "mountinfo" => ProcessFile::Mountinfo,
        "oom_score" => ProcessFile::OomScore,
        "oom_score_adj" => ProcessFile::OomScoreAdj,
        "loginuid" => ProcessFile::LoginUid,
        "mem" => ProcessFile::Mem,
        _ => return Err(KernelError::NotFound),
    };
    Ok(wrap(Node::TaskFile { pid, tid, file }))
}

pub(super) fn task_file_entries(pid: ProcPid, tid: u64) -> KernelResult<Vec<DirEntry>> {
    let backend = backend().ok_or(KernelError::NotFound)?;
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) || !task_exists(backend, resolved, tid) {
        return Err(KernelError::NotFound);
    }
    let dir_ino = task_ino(resolved, tid);
    let mut entries = Vec::new();
    push_dots(
        &mut entries,
        dir_ino,
        pid_ino(resolved).wrapping_add(TASK_DIR_OFFSET),
    );
    let files: &[ProcessFile] = &[
        ProcessFile::Comm,
        ProcessFile::Stat,
        ProcessFile::Status,
        ProcessFile::Cmdline,
        ProcessFile::Statm,
        ProcessFile::Maps,
        ProcessFile::Smaps,
        ProcessFile::Environ,
        ProcessFile::Auxv,
        ProcessFile::Io,
        ProcessFile::Sched,
        ProcessFile::Cgroup,
        ProcessFile::Mountinfo,
        ProcessFile::OomScore,
        ProcessFile::OomScoreAdj,
        ProcessFile::LoginUid,
        ProcessFile::Mem,
    ];
    for file in files {
        entries.push(DirEntry::new(
            String::from(file.name()),
            Ino::new(dir_ino.wrapping_add(file.offset())),
            FileType::File,
        ));
    }
    Ok(entries)
}

pub(super) fn net_lookup(name: &str) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    NetFile::from_name(name)
        .map(|file| wrap(Node::NetFile(file)))
        .ok_or(KernelError::NotFound)
}

pub(super) fn net_entries() -> Vec<DirEntry> {
    let mut entries = Vec::new();
    push_dots(&mut entries, NET_INO_BASE, ROOT_INO);
    for file in NetFile::ALL {
        entries.push(DirEntry::new(
            String::from(file.name()),
            Ino::new(file.ino()),
            FileType::File,
        ));
    }
    entries
}

pub(super) fn net_content(file: NetFile) -> Vec<u8> {
    if let Some(backend) = backend()
        && let Some(data) = backend.proc_net(file.name())
    {
        return data;
    }
    default_net_file(file.name()).unwrap_or_default()
}

/// Default contents of `/proc/net/*` when the backend does not supply one.
pub(crate) fn default_net_file(name: &str) -> Option<Vec<u8>> {
    let data: &[u8] = match name {
        "dev" => b"Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo:       0       0    0    0    0     0          0         0        0       0    0    0    0       0          0\n",
        "route" => b"Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n",
        "arp" => b"IP address       HW type     Flags       HW address            Mask     Device\n",
        "tcp" | "tcp6" => b"  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n",
        "udp" | "udp6" => b"  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n",
        "unix" => b"Num       RefCount Protocol Flags    Type St Inode Path\n",
        "protocols" => b"protocol  size sockets  memory press maxhdr  slab module     cl co di ac io in de sh ss gs se re sp bi br ha uh gp em\n",
        _ => return None,
    };
    Some(data.to_vec())
}

/// Default auxiliary vector: `AT_PAGESZ`, `AT_CLKTCK`, `AT_NULL`.
pub(crate) fn default_auxv() -> Vec<u8> {
    let mut out = Vec::with_capacity(48);
    for (key, value) in [(6u64, 4096u64), (17, 100), (0, 0)] {
        out.extend_from_slice(&key.to_le_bytes());
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}
pub(super) fn ns_lookup(pid: ProcPid, name: &str) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    let backend = backend().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let node = match name {
        "mnt" => Node::NsMnt(pid),
        "uts" => Node::NsUts(pid),
        _ => return Err(KernelError::NotFound),
    };
    Ok(wrap(node))
}

pub(super) fn ns_entries(pid: ProcPid) -> KernelResult<Vec<DirEntry>> {
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    let backend = backend().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let dir_ino = pid_ino(resolved);
    let mut entries = Vec::new();
    push_dots(&mut entries, dir_ino.wrapping_add(NS_DIR_OFFSET), dir_ino);
    entries.push(DirEntry::new(
        String::from("mnt"),
        Ino::new(dir_ino.wrapping_add(NS_MNT_OFFSET)),
        FileType::Symlink,
    ));
    entries.push(DirEntry::new(
        String::from("uts"),
        Ino::new(dir_ino.wrapping_add(NS_UTS_OFFSET)),
        FileType::Symlink,
    ));
    Ok(entries)
}

pub(super) fn fd_lookup(pid: ProcPid, name: &str) -> KernelResult<InodeRef> {
    let backend = backend().ok_or(KernelError::NotFound)?;
    fd_lookup_with(backend, pid, name)
}
pub(super) fn fd_lookup_with(
    backend: &dyn ProcBackend,
    pid: ProcPid,
    name: &str,
) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let fd = name.parse::<u64>().map_err(|_| KernelError::NotFound)?;
    if !backend.process_fds(resolved).contains(&fd) {
        return Err(KernelError::NotFound);
    }
    Ok(wrap(Node::FdLink { pid, fd }))
}
pub(super) fn fd_entries(pid: ProcPid) -> KernelResult<Vec<DirEntry>> {
    let backend = backend().ok_or(KernelError::NotFound)?;
    fd_entries_with(backend, pid)
}
pub(super) fn fd_entries_with(
    backend: &dyn ProcBackend,
    pid: ProcPid,
) -> KernelResult<Vec<DirEntry>> {
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let dir_ino = pid_ino(resolved);
    let mut entries = Vec::new();
    push_dots(&mut entries, dir_ino.wrapping_add(FD_DIR_OFFSET), dir_ino);
    let mut fds = Vec::new();
    for fd in backend.process_fds(resolved) {
        if fds.contains(&fd) {
            continue;
        }
        fds.push(fd);
        entries.push(DirEntry::new(
            format!("{fd}"),
            Ino::new(dir_ino.wrapping_add(FD_LINK_OFFSET + fd)),
            FileType::Symlink,
        ));
    }
    Ok(entries)
}
pub(super) fn fdinfo_lookup(pid: ProcPid, name: &str) -> KernelResult<InodeRef> {
    let backend = backend().ok_or(KernelError::NotFound)?;
    fdinfo_lookup_with(backend, pid, name)
}
pub(super) fn fdinfo_lookup_with(
    backend: &dyn ProcBackend,
    pid: ProcPid,
    name: &str,
) -> KernelResult<InodeRef> {
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let fd = name.parse::<u64>().map_err(|_| KernelError::NotFound)?;
    if !backend.process_fds(resolved).contains(&fd) {
        return Err(KernelError::NotFound);
    }
    if backend.fdinfo(resolved, fd).is_none() {
        return Err(KernelError::NotFound);
    }
    Ok(wrap(Node::FdInfoFile { pid, fd }))
}
pub(super) fn fdinfo_entries(pid: ProcPid) -> KernelResult<Vec<DirEntry>> {
    let backend = backend().ok_or(KernelError::NotFound)?;
    fdinfo_entries_with(backend, pid)
}
pub(super) fn fdinfo_entries_with(
    backend: &dyn ProcBackend,
    pid: ProcPid,
) -> KernelResult<Vec<DirEntry>> {
    let resolved = pid.resolve().ok_or(KernelError::NotFound)?;
    if !backend.process_ids().contains(&resolved) {
        return Err(KernelError::NotFound);
    }
    let dir_ino = pid_ino(resolved);
    let mut entries = Vec::new();
    push_dots(
        &mut entries,
        dir_ino.wrapping_add(FDINFO_DIR_OFFSET),
        dir_ino,
    );
    let mut fds = Vec::new();
    for fd in backend.process_fds(resolved) {
        if fds.contains(&fd) || backend.fdinfo(resolved, fd).is_none() {
            continue;
        }
        fds.push(fd);
        entries.push(DirEntry::new(
            format!("{fd}"),
            Ino::new(dir_ino.wrapping_add(FDINFO_FILE_OFFSET + fd)),
            FileType::File,
        ));
    }
    Ok(entries)
}
pub(super) fn fdinfo_content(pid: ProcPid, fd: u64) -> Option<Vec<u8>> {
    let backend = backend()?;
    fdinfo_content_with(backend, pid, fd)
}
pub(super) fn fdinfo_content_with(
    backend: &dyn ProcBackend,
    pid: ProcPid,
    fd: u64,
) -> Option<Vec<u8>> {
    let resolved = pid.resolve()?;
    let info = backend.fdinfo(resolved, fd)?;
    Some(fdinfo_text(&info))
}
pub(super) fn fdinfo_text(info: &ProcFdInfo) -> Vec<u8> {
    let mut text = format!(
        "pos:\t{}\nflags:\t0{:o}\nmnt_id:\t{}\nino:\t{}\n",
        info.pos, info.flags, info.mnt_id, info.ino
    );
    if let Some(pid) = info.pid {
        text.push_str(&format!("Pid:\t{pid}\n"));
    }
    text.into_bytes()
}
