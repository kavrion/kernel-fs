//! Process snapshot formatting, access checks and comm state helpers.

use super::*;

pub(super) fn process_exists(pid: u64) -> bool {
    match backend() {
        Some(backend) => backend.process_ids().contains(&pid),
        None => pid == FALLBACK_PID,
    }
}

/// PID reference carried by a per-process procfs node, if any.
pub(super) fn node_pid(node: Node) -> Option<ProcPid> {
    match node {
        Node::Process(pid)
        | Node::ProcessFile { pid, .. }
        | Node::FdDir(pid)
        | Node::FdLink { pid, .. }
        | Node::FdInfoDir(pid)
        | Node::FdInfoFile { pid, .. }
        | Node::ExeLink(pid)
        | Node::RootLink(pid)
        | Node::CwdLink(pid)
        | Node::NsDir(pid)
        | Node::NsMnt(pid)
        | Node::NsUts(pid)
        | Node::TaskDir(pid)
        | Node::Task(pid, _)
        | Node::TaskFile { pid, .. } => Some(pid),
        Node::Root | Node::Sys(_) | Node::StaticFile(_) | Node::NetDir | Node::NetFile(_) => None,
    }
}

/// Authorize access to a per-process node using the backend policy.
pub(super) fn check_access(node: Node, writable: bool) -> KernelResult<()> {
    let Some(pid) = node_pid(node).and_then(ProcPid::resolve) else {
        return Ok(());
    };
    if let Some(backend) = backend() {
        backend.check_process_access(pid, writable)?;
    }
    Ok(())
}

pub(super) fn stored_comm(pid: u64) -> Option<Vec<u8>> {
    COMM_NAMES
        .lock()
        .iter()
        .find(|(tracked, _, _)| *tracked == pid)
        .map(|(_, name, len)| name[..*len].to_vec())
}

pub(super) fn comm_for(pid: u64) -> Option<Vec<u8>> {
    if let Some(backend) = backend()
        && let Some(name) = backend.comm(pid)
    {
        return Some(name);
    }
    stored_comm(pid)
}

pub(super) fn write_comm(pid: u64, data: &[u8]) -> KernelResult<()> {
    let mut end = data.len();
    while end > 0 && matches!(data[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    let text = &data[..end];
    if text.contains(&0) {
        return Err(KernelError::InvalidArgument);
    }
    let len = text.len().min(COMM_MAX);
    let mut name = [0u8; COMM_MAX];
    name[..len].copy_from_slice(&text[..len]);
    if let Some(backend) = backend()
        && let Some(result) = backend.set_comm(pid, &name[..len])
    {
        return result;
    }
    let mut table = COMM_NAMES.lock();
    if let Some(entry) = table.iter_mut().find(|(tracked, _, _)| *tracked == pid) {
        entry.1 = name;
        entry.2 = len;
    } else {
        if table.len() >= 256 {
            table.remove(0);
        }
        table.push((pid, name, len));
    }
    Ok(())
}

/// Owner `(euid, egid)` of the process behind `node`, as Linux reports it on
/// `/proc/<pid>` entries (`ps` and pam rely on it for `/proc/self/loginuid`).
pub(super) fn process_owner(node: Node) -> Option<(u32, u32)> {
    let pid = node_pid(node)?.resolve()?;
    backend()?.process_owner(pid)
}
pub(super) fn process_content(pid: ProcPid, file: ProcessFile) -> Option<Vec<u8>> {
    // Login/session metadata is synthetic and does not depend on a live
    // `ProcProcess` snapshot, so it works with or without a backend.
    match file {
        ProcessFile::LoginUid => return Some(loginuid_bytes(pid.fallback())),
        ProcessFile::UidMap => return Some(UID_MAP.to_vec()),
        ProcessFile::Limits => return Some(limits_text()),
        _ => {}
    }
    let Some(backend) = backend() else {
        return match file {
            ProcessFile::Status => Some(STATUS.to_vec()),
            ProcessFile::Cmdline => Some(CMDLINE.to_vec()),
            ProcessFile::Mountinfo => Some(MOUNTINFO.to_vec()),
            ProcessFile::Cgroup => Some(CGROUP.to_vec()),
            ProcessFile::OomScore | ProcessFile::OomScoreAdj => Some(b"0\n".to_vec()),
            ProcessFile::LoginUid => Some(loginuid_bytes(pid.fallback())),
            ProcessFile::UidMap => Some(UID_MAP.to_vec()),
            ProcessFile::Limits => Some(limits_text()),
            ProcessFile::Comm => Some(b"init\n".to_vec()),
            ProcessFile::Statm => Some(b"1 1 0 0 0 0\n".to_vec()),
            ProcessFile::Environ => Some(Vec::new()),
            ProcessFile::Auxv => Some(default_auxv()),
            ProcessFile::Smaps => Some(Vec::new()),
            ProcessFile::Io => Some(
                b"rchar: 0\nwchar: 0\nsyscr: 0\nsyscw: 0\nread_bytes: 0\nwrite_bytes: 0\ncancelled_write_bytes: 0\n"
                    .to_vec(),
            ),
            ProcessFile::Sched => Some(b"init (1, #threads: 1)\n".to_vec()),
            ProcessFile::Stat | ProcessFile::Maps | ProcessFile::Mem => None,
        };
    };
    let resolved = pid.resolve()?;
    if matches!(file, ProcessFile::Mem) {
        return None;
    }
    let process = backend.process(resolved)?;
    Some(match file {
        ProcessFile::Stat => {
            let name = display_comm(resolved, &process);
            let threads = backend.thread_count(resolved);
            stat_text(&process, &name, threads)
        }
        ProcessFile::Status => {
            let name = display_comm(resolved, &process);
            let threads = backend.thread_count(resolved);
            status_text(&process, &name, threads)
        }
        ProcessFile::Cmdline => process.cmdline,
        ProcessFile::Maps => process.maps,
        ProcessFile::Mountinfo => backend.mountinfo(),
        ProcessFile::Cgroup => backend.cgroup_for(resolved),
        ProcessFile::OomScore | ProcessFile::OomScoreAdj => b"0\n".to_vec(),
        ProcessFile::LoginUid => loginuid_bytes(resolved),
        ProcessFile::UidMap => UID_MAP.to_vec(),
        ProcessFile::Limits => limits_text(),
        ProcessFile::Comm => {
            let name = comm_for(resolved).unwrap_or_else(|| comm(&process).into_bytes());
            let mut out = name;
            out.push(b'\n');
            out
        }
        ProcessFile::Statm => {
            let size = process.vm_size.div_ceil(4096);
            let resident = process.rss_pages.unwrap_or(0);
            format!("{size} {resident} 0 0 0 0\n").into_bytes()
        }
        ProcessFile::Environ => backend.environ(resolved),
        ProcessFile::Auxv => backend.auxv(resolved),
        ProcessFile::Smaps => {
            let smaps = backend.smaps(resolved);
            if smaps.is_empty() {
                smaps_from_maps(&process.maps)
            } else {
                smaps
            }
        }
        ProcessFile::Io => backend.io(resolved),
        ProcessFile::Sched => {
            let sched = backend.sched(resolved);
            if sched.is_empty() {
                let name = display_comm(resolved, &process);
                let threads = backend.thread_count(resolved);
                format!("{name} ({}, #threads: {threads})\n", process.pid).into_bytes()
            } else {
                sched
            }
        }
        ProcessFile::Mem => Vec::new(),
    })
}

/// Command name shown by `status`/`stat`, preferring a stored comm value.
pub(super) fn display_comm(pid: u64, process: &ProcProcess) -> String {
    match comm_for(pid) {
        Some(name) => String::from_utf8_lossy(&name).into_owned(),
        None => comm(process),
    }
}

/// Derive a minimal smaps view from the `/proc/<pid>/maps` text when the
/// backend has no VMA-level accounting yet.
pub(super) fn smaps_from_maps(maps: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in maps.split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        out.extend_from_slice(line);
        out.push(b'\n');
        let mut parts = line.split(|byte| *byte == b' ');
        let range = parts.next().unwrap_or_default();
        let Some(dash) = range.iter().position(|byte| *byte == b'-') else {
            continue;
        };
        let (start, end) = (&range[..dash], &range[dash + 1..]);
        let parse_hex = |bytes: &[u8]| -> u64 {
            core::str::from_utf8(bytes)
                .ok()
                .and_then(|text| u64::from_str_radix(text, 16).ok())
                .unwrap_or(0)
        };
        let size = parse_hex(end).saturating_sub(parse_hex(start)) / 1024;
        out.extend_from_slice(format!("Size:           {size:8} kB\n").as_bytes());
        out.extend_from_slice(b"Rss:                   0 kB\n");
        out.extend_from_slice(b"Pss:                   0 kB\n");
        out.extend_from_slice(b"Shared_Clean:          0 kB\n");
        out.extend_from_slice(b"Shared_Dirty:          0 kB\n");
        out.extend_from_slice(b"Private_Clean:         0 kB\n");
        out.extend_from_slice(b"Private_Dirty:         0 kB\n");
        out.extend_from_slice(b"Anonymous:             0 kB\n");
    }
    out
}
pub(super) fn link_content(pid: ProcPid, name: &str) -> Option<Vec<u8>> {
    let backend = backend()?;
    let pid = pid.resolve()?;
    backend.readlink(pid, name)
}
pub(super) fn pid_ino(pid: u64) -> u64 {
    PID_INO_BASE.wrapping_add(pid.wrapping_mul(PID_INO_STRIDE))
}
pub(super) fn push_dots(entries: &mut Vec<DirEntry>, ino: u64, parent: u64) {
    entries.push(DirEntry::new(
        String::from("."),
        Ino::new(ino),
        FileType::Dir,
    ));
    entries.push(DirEntry::new(
        String::from(".."),
        Ino::new(parent),
        FileType::Dir,
    ));
}
pub(super) fn wrap(node: Node) -> InodeRef {
    Arc::new(ProcNode { node })
}
pub(super) fn copy_out(data: &[u8], offset: u64, buf: &mut [u8]) -> usize {
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    if start >= data.len() || buf.is_empty() {
        return 0;
    }
    let count = buf.len().min(data.len() - start);
    buf[..count].copy_from_slice(&data[start..start + count]);
    count
}
pub(super) fn uptime_text(ticks: u64, ticks_per_second: u64) -> Vec<u8> {
    let hz = ticks_per_second.max(1);
    let seconds = ticks / hz;
    let centiseconds = (ticks % hz).saturating_mul(100) / hz;
    // Idle time is not accounted yet; the second field stays zero.
    format!("{seconds}.{centiseconds:02} 0.00\n").into_bytes()
}
pub(super) fn stat_text(process: &ProcProcess, name: &str, threads: u64) -> Vec<u8> {
    let mut fields = Vec::with_capacity(52);
    fields.push(format!("{}", process.pid));
    fields.push(format!("({name})"));
    fields.push(char::from(state_letter(process.state)).to_string());
    fields.push(process.ppid.to_string());
    fields.push(process.pgid.to_string());
    fields.push(process.sid.to_string());
    for _ in 7..=9 {
        fields.push(String::from("0"));
    }
    for field_number in 10..=17 {
        let value = match field_number {
            14 => process.utime_ticks.to_string(),
            15 => process.stime_ticks.to_string(),
            _ => String::from("0"),
        };
        fields.push(value);
    }
    fields.push(String::from("0"));
    fields.push(String::from("0"));
    fields.push(threads.max(1).to_string());
    fields.push(String::from("0"));
    fields.push(process.start_ticks.to_string());
    fields.push(process.vm_size.to_string());
    fields.push(process.rss_pages.unwrap_or(0).to_string());
    for _ in 25..=52 {
        fields.push(String::from("0"));
    }

    let mut text = String::new();
    for (index, field) in fields.iter().enumerate() {
        if index != 0 {
            text.push(' ');
        }
        text.push_str(field);
    }
    text.push('\n');
    text.into_bytes()
}
pub(super) fn status_text(process: &ProcProcess, name: &str, threads: u64) -> Vec<u8> {
    let letter = state_letter(process.state);
    let vm_kb = process.vm_size / 1024;
    let mut text = format!(
        "Name:\t{name}\n\
State:\t{} ({})\n\
Tgid:\t{}\n\
Pid:\t{}\n\
PPid:\t{}\n\
Pgrp:\t{}\n\
Session:\t{}\n\
Uid:\t{}\t{}\t{}\t{}\n\
Gid:\t{}\t{}\t{}\t{}\n\
VmSize:\t{} kB\n",
        char::from(letter),
        state_word(letter),
        process.pid,
        process.pid,
        process.ppid,
        process.pgid,
        process.sid,
        process.uid,
        process.euid,
        process.suid,
        process.fsuid,
        process.gid,
        process.egid,
        process.sgid,
        process.fsgid,
        vm_kb,
    );
    if let Some(rss_pages) = process.rss_pages {
        text.push_str(&format!("VmRSS:\t{} kB\n", rss_pages.saturating_mul(4)));
    }
    text.push_str(&format!("Threads:\t{}\n", threads.max(1)));
    text.push_str(&format!(
        "CapInh:\t{:016x}\n\
CapPrm:\t{:016x}\n\
CapEff:\t{:016x}\n\
CapBnd:\t{:016x}\n\
CapAmb:\t{:016x}\n",
        process.cap_inheritable,
        process.cap_permitted,
        process.cap_effective,
        process.cap_bounding,
        process.cap_ambient,
    ));
    text.push_str(&format!(
        "SigQ:\t0/0\nSigPnd:\t{:016x}\nShdPnd:\t{:016x}\nSigBlk:\t{:016x}\nSigIgn:\t{:016x}\nSigCgt:\t{:016x}\n",
        process.signal_pending,
        process.signal_pending,
        process.signal_blocked,
        process.signal_ignored,
        process.signal_caught,
    ));
    text.push_str("Cpus_allowed:\t00000001\nCpus_allowed_list:\t0\nMems_allowed:\t00000001\nMems_allowed_list:\t0\nvoluntary_ctxt_switches:\t0\nnonvoluntary_ctxt_switches:\t0\n");
    text.into_bytes()
}
pub(super) fn state_letter(state: u8) -> u8 {
    match state {
        b'R' | b'S' | b'D' | b'Z' | b'X' | b'T' => state,
        _ => b'?',
    }
}
/// Current audit loginuid of `pid`, or the Linux unset value.
pub(super) fn loginuid_value(pid: u64) -> u32 {
    match *LOGINUID.lock() {
        Some((stored_pid, uid)) if stored_pid == pid => uid,
        _ => LOGINUID_UNSET,
    }
}

/// Format `/proc/<pid>/loginuid` without a trailing newline, as Linux does.
pub(super) fn loginuid_bytes(pid: u64) -> Vec<u8> {
    format!("{}", loginuid_value(pid)).into_bytes()
}

/// Validate and store a `/proc/<pid>/loginuid` write.
///
/// `pam_loginuid` writes the account UID in decimal (`%lu`) after truncating
/// the file; `-1` or `4294967295` reset the value to unset. Whitespace is
/// accepted so shell `echo <uid> > loginuid` behaves the same.
pub(super) fn write_loginuid(pid: u64, data: &[u8]) -> KernelResult<()> {
    let text = core::str::from_utf8(data)
        .map_err(|_| KernelError::InvalidArgument)?
        .trim();
    let value = if text == "-1" || text == "4294967295" {
        LOGINUID_UNSET
    } else {
        text.parse::<u32>()
            .map_err(|_| KernelError::InvalidArgument)?
    };
    let mut state = LOGINUID.lock();
    if value == LOGINUID_UNSET {
        if let Some((stored_pid, _)) = *state
            && stored_pid == pid
        {
            *state = None;
        }
    } else {
        *state = Some((pid, value));
    }
    Ok(())
}

/// Forget `pid`'s loginuid when `ftruncate(..., 0)` resets the proc file.
pub(super) fn clear_loginuid(pid: u64) {
    let mut state = LOGINUID.lock();
    if let Some((stored_pid, _)) = *state
        && stored_pid == pid
    {
        *state = None;
    }
}

/// Rows of `/proc/<pid>/limits`, matching the kernel's `rlimit_for` table.
const LIMIT_ROWS: [(&str, &str, &str, &str); 16] = [
    ("Max cpu time", "0", "0", "seconds"),
    ("Max file size", "0", "0", "bytes"),
    ("Max data size", "unlimited", "unlimited", "bytes"),
    ("Max stack size", "8388608", "8388608", "bytes"),
    ("Max core file size", "0", "0", "bytes"),
    ("Max resident set", "0", "0", "bytes"),
    ("Max processes", "unlimited", "unlimited", "processes"),
    ("Max open files", "512", "512", "files"),
    ("Max locked memory", "0", "0", "bytes"),
    ("Max address space", "unlimited", "unlimited", "bytes"),
    ("Max file locks", "0", "0", "locks"),
    ("Max pending signals", "0", "0", "signals"),
    ("Max msgqueue size", "0", "0", "bytes"),
    ("Max nice priority", "0", "0", ""),
    ("Max realtime priority", "0", "0", ""),
    ("Max realtime timeout", "0", "0", "us"),
];

/// Text for `/proc/<pid>/limits`.
pub(super) fn limits_text() -> Vec<u8> {
    let mut text = String::from(
        "Limit                     Soft Limit           Hard Limit           Units     \n",
    );
    for (name, soft, hard, units) in LIMIT_ROWS {
        text.push_str(&format!("{name:<26}{soft:<21}{hard:<21}{units:<10}\n"));
    }
    text.into_bytes()
}

pub(super) fn state_word(letter: u8) -> &'static str {
    match letter {
        b'R' => "running",
        b'S' => "sleeping",
        b'D' => "disk sleep",
        b'Z' => "zombie",
        b'X' => "dead",
        b'T' => "stopped",
        _ => "unknown",
    }
}
/// Extract a printable command name from `argv[0]`, then from `exe`.
pub(super) fn comm(process: &ProcProcess) -> String {
    let arg = process
        .cmdline
        .split(|byte| *byte == 0)
        .find(|arg| !arg.is_empty());
    let source = match arg {
        Some(arg) => arg,
        None => process
            .exe
            .rsplit(|byte| *byte == b'/')
            .next()
            .unwrap_or(process.exe.as_slice()),
    };
    let mut name = String::new();
    for byte in source.iter().take(64) {
        if byte.is_ascii_graphic() && *byte != b'(' && *byte != b')' {
            name.push(char::from(*byte));
        }
    }
    if name.is_empty() {
        name.push_str("kernel");
    }
    name
}
