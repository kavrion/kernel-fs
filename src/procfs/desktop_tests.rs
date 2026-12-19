//! Host tests for desktop procfs surfaces: task/comm, statm/smaps/environ/
//! auxv/io/sched, /proc/net, /proc/stat and /proc/cpuinfo, access checks and
//! expanded /proc/sys knobs.

use alloc::vec;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::{KernelError, KernelResult};

use super::*;
use crate::mount::MountFlags;

struct DesktopMock;

static BACKEND: DesktopMock = DesktopMock;
static COMMS: SpinLock<Vec<(u64, Vec<u8>)>> = SpinLock::new(Vec::new());

struct Reset;

impl Drop for Reset {
    fn drop(&mut self) {
        clear_backend();
        COMMS.lock().clear();
    }
}

fn mount() -> InodeRef {
    ProcFs::new()
        .mount("proc", MountFlags::RDONLY)
        .expect("proc mount")
}

fn lookup(root: &InodeRef, path: &str) -> InodeRef {
    let mut node = root.clone();
    for component in path.split('/').filter(|component| !component.is_empty()) {
        node = node.lookup(component).expect("lookup");
    }
    node
}

fn read_all(node: &InodeRef) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut offset = 0;
    loop {
        let mut chunk = [0u8; 64];
        let read = node.read(offset, &mut chunk).expect("read");
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
        offset += read as u64;
    }
    bytes
}

fn process(pid: u64, ppid: u64, state: u8, uid: u32) -> ProcProcess {
    ProcProcess {
        pid,
        ppid,
        pgid: 7,
        sid: 7,
        state,
        cmdline: b"worker\0--flag\0".to_vec(),
        maps: b"00400000-00401000 r-xp 00000000 00:00 1 /bin/worker\n".to_vec(),
        exe: b"/bin/worker".to_vec(),
        vm_size: 8192,
        rss_pages: Some(2),
        start_ticks: 5,
        utime_ticks: 1,
        stime_ticks: 1,
        cap_inheritable: 0,
        cap_permitted: 0,
        cap_effective: 0,
        cap_bounding: 0,
        cap_ambient: 0,
        uid,
        euid: uid,
        suid: uid,
        fsuid: uid,
        gid: uid,
        egid: uid,
        sgid: uid,
        fsgid: uid,
        signal_blocked: 0,
        signal_pending: 0,
        signal_ignored: 0,
        signal_caught: 0,
    }
}

impl ProcBackend for DesktopMock {
    fn uptime_ticks(&self) -> u64 {
        100
    }

    fn meminfo(&self) -> Vec<u8> {
        b"MemTotal: 1024 kB\n".to_vec()
    }

    fn mounts(&self) -> Vec<u8> {
        b"proc /proc proc ro 0 0\n".to_vec()
    }

    fn proc_stat(&self) -> Vec<u8> {
        b"cpu  1 0 2 3 0 0 0 0 0 0\nbtime 1\n".to_vec()
    }

    fn cpuinfo(&self) -> Vec<u8> {
        b"processor\t: 0\nmodel name\t: Test CPU\n\n".to_vec()
    }

    fn proc_net(&self, name: &str) -> Option<Vec<u8>> {
        match name {
            "dev" => Some(b"lo: 0 0\n".to_vec()),
            "route" => Some(b"eth0\t00000000\t0100007F\t0003\n".to_vec()),
            _ => None,
        }
    }

    fn environ(&self, _pid: u64) -> Vec<u8> {
        b"A=1\0B=2\0".to_vec()
    }

    fn auxv(&self, _pid: u64) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&6u64.to_le_bytes());
        out.extend_from_slice(&4096u64.to_le_bytes());
        out
    }

    fn io(&self, _pid: u64) -> Vec<u8> {
        b"rchar: 7\nwchar: 8\n".to_vec()
    }

    fn sched(&self, pid: u64) -> Vec<u8> {
        alloc::format!("sched-{pid}\n").into_bytes()
    }

    fn thread_ids(&self, pid: u64) -> Vec<u64> {
        match pid {
            7 | 42 => vec![7, 42],
            other => vec![other],
        }
    }

    fn comm(&self, pid: u64) -> Option<Vec<u8>> {
        COMMS
            .lock()
            .iter()
            .find(|(tid, _)| *tid == pid)
            .map(|(_, name)| name.clone())
    }

    fn set_comm(&self, pid: u64, name: &[u8]) -> Option<KernelResult<()>> {
        let mut comms = COMMS.lock();
        if let Some(entry) = comms.iter_mut().find(|(tid, _)| *tid == pid) {
            entry.1 = name.to_vec();
        } else {
            comms.push((pid, name.to_vec()));
        }
        Some(Ok(()))
    }

    fn check_process_access(&self, pid: u64, _writable: bool) -> KernelResult<()> {
        if pid == 100 {
            Err(KernelError::Abi(Errno::EACCES))
        } else {
            Ok(())
        }
    }

    fn process_ids(&self) -> Vec<u64> {
        vec![7, 42, 100]
    }

    fn process(&self, pid: u64) -> Option<ProcProcess> {
        match pid {
            7 | 42 => Some(process(pid, 1, b'S', 1000)),
            100 => Some(process(100, 1, b'R', 0)),
            _ => None,
        }
    }

    fn self_pid(&self) -> u64 {
        7
    }

    fn readlink(&self, _pid: u64, _name: &str) -> Option<Vec<u8>> {
        None
    }
}

fn install() -> Reset {
    set_backend(&BACKEND);
    Reset
}

#[test]
fn proc_stat_cpuinfo_and_net_are_served() {
    let _guard = TEST_LOCK.lock();
    let _reset = install();
    let root = mount();
    assert_eq!(read_all(&lookup(&root, "stat")), BACKEND.proc_stat());
    assert!(read_all(&lookup(&root, "cpuinfo")).starts_with(b"processor"));
    assert_eq!(read_all(&lookup(&root, "net/dev")), b"lo: 0 0\n");
    assert_eq!(
        read_all(&lookup(&root, "net/route")),
        b"eth0\t00000000\t0100007F\t0003\n"
    );
    // Backend did not override arp: the built-in header is returned.
    assert!(read_all(&lookup(&root, "net/arp")).starts_with(b"IP address"));
    assert_eq!(
        root.lookup("net").unwrap().lookup("missing").err(),
        Some(KernelError::NotFound)
    );
}

#[test]
fn task_directory_and_comm_read_write_roundtrip() {
    let _guard = TEST_LOCK.lock();
    let _reset = install();
    let root = mount();
    let comm = lookup(&root, "7/comm");
    assert!(read_all(&comm).ends_with(b"\n"));
    assert_eq!(comm.mode(), Mode::new(S_IFREG | 0o644));
    assert_eq!(comm.truncate(0), Ok(()));
    assert_eq!(comm.write(0, b"worker-1\n"), Ok(9));
    assert_eq!(read_all(&comm), b"worker-1\n");

    let task = lookup(&root, "7/task");
    let entries = task.readdir().unwrap();
    for tid in ["7", "42"] {
        assert!(entries.iter().any(|entry| entry.name == tid));
    }
    let task_comm = lookup(&root, "7/task/42/comm");
    assert_eq!(task_comm.write(0, b"thread-42"), Ok(9));
    assert_eq!(read_all(&comm), b"worker-1\n");
    assert_eq!(read_all(&task_comm), b"thread-42\n");
    assert!(read_all(&lookup(&root, "7/status")).starts_with(b"Name:\tworker-1\n"));
    assert_eq!(task_comm.truncate(0), Ok(()));
    assert!(
        root.lookup("7")
            .unwrap()
            .lookup("task")
            .unwrap()
            .lookup("999")
            .is_err()
    );
}

#[test]
fn desktop_process_files_expose_expected_formats() {
    let _guard = TEST_LOCK.lock();
    let _reset = install();
    let root = mount();
    let statm = read_all(&lookup(&root, "7/statm"));
    assert_eq!(statm, b"2 2 0 0 0 0\n");
    let stat = read_all(&lookup(&root, "7/stat"));
    let fields: Vec<&[u8]> = stat.split(|byte| *byte == b' ').collect();
    assert_eq!(fields.len(), 52);
    assert_eq!(fields[19], b"2"); // num_threads
    let status = read_all(&lookup(&root, "7/status"));
    assert!(
        status
            .windows(b"Threads:\t2\n".len())
            .any(|window| window == b"Threads:\t2\n")
    );
    let smaps = read_all(&lookup(&root, "7/smaps"));
    assert!(
        smaps
            .windows(b"Size:".len())
            .any(|window| window == b"Size:")
    );
    assert!(smaps.windows(b"Rss:".len()).any(|window| window == b"Rss:"));
    assert_eq!(read_all(&lookup(&root, "7/environ")), b"A=1\0B=2\0");
    assert_eq!(read_all(&lookup(&root, "7/auxv")).len(), 16);
    assert_eq!(read_all(&lookup(&root, "7/io")), b"rchar: 7\nwchar: 8\n");
    assert_eq!(read_all(&lookup(&root, "7/sched")), b"sched-7\n");
    // /proc/<pid>/mem has no backend for non-self memory reads here.
    let mut buf = [0u8; 8];
    assert_eq!(
        lookup(&root, "7/mem").read(0, &mut buf),
        Err(KernelError::Abi(Errno::EIO))
    );
}

#[test]
fn process_access_control_denies_foreign_pid() {
    let _guard = TEST_LOCK.lock();
    let _reset = install();
    let root = mount();
    let foreign = lookup(&root, "100/status");
    let mut buf = [0u8; 64];
    assert_eq!(
        foreign.read(0, &mut buf),
        Err(KernelError::Abi(Errno::EACCES))
    );
    assert_eq!(
        lookup(&root, "100/comm").write(0, b"x"),
        Err(KernelError::Abi(Errno::EACCES))
    );
    // Own process stays readable.
    assert!(lookup(&root, "7/status").read(0, &mut buf).is_ok());
}

#[test]
fn expanded_sysctl_knobs_and_core_pattern_are_writable() {
    let _lock = TEST_LOCK.lock();
    let _reset = Reset;
    let root = mount();
    let sys = lookup(&root, "sys");
    let swappiness = lookup(&sys, "vm/swappiness");
    assert_eq!(read_all(&swappiness), b"60\n");
    assert_eq!(swappiness.truncate(0), Ok(()));
    assert_eq!(swappiness.write(0, b"10\n"), Ok(3));
    assert_eq!(read_all(&swappiness), b"10\n");
    assert_eq!(
        swappiness.write(0, b"bad\n"),
        Err(KernelError::InvalidArgument)
    );
    assert_eq!(
        lookup(&sys, "kernel/cap_last_cap").write(0, b"1"),
        Err(KernelError::Abi(Errno::EROFS))
    );
    let core = lookup(&sys, "kernel/core_pattern");
    assert_eq!(read_all(&core), b"core\n");
    let pattern = b"|/usr/lib/systemd/systemd-coredump %P\n";
    assert_eq!(core.write(0, pattern), Ok(pattern.len()));
    assert!(read_all(&core).starts_with(b"|/usr/lib/systemd/systemd-coredump"));
    let rmem = lookup(&sys, "net/core/rmem_max");
    assert_eq!(read_all(&rmem), b"212992\n");
    assert_eq!(rmem.write(0, b"1048576"), Ok(7));
    assert_eq!(read_all(&rmem), b"1048576\n");
    let watches = lookup(&sys, "fs/inotify/max_user_watches");
    assert_eq!(read_all(&watches), b"1048576\n");
    assert_eq!(read_all(&lookup(&sys, "net/ipv4/ip_forward")), b"0\n");
    assert_eq!(lookup(&sys, "fs/inotify").file_type(), FileType::Dir);
    assert_eq!(lookup(&sys, "vm").file_type(), FileType::Dir);
    assert_eq!(lookup(&sys, "net/core").file_type(), FileType::Dir);
    assert_eq!(
        lookup(&sys, "kernel/random/uuid").file_type(),
        FileType::File
    );
    assert!(sys.lookup("kernel").unwrap().lookup("missing").is_err());
}
