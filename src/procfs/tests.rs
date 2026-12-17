use super::*;
use crate::vfs::{File, FileType, Vfs};
use kernel_abi::flags::OpenFlags;

static TEST_LOCK: SpinLock<()> = SpinLock::new(());

struct BackendReset;

impl Drop for BackendReset {
    fn drop(&mut self) {
        clear_backend();
    }
}

struct MockBackend;

static MOCK: MockBackend = MockBackend;

impl ProcBackend for MockBackend {
    fn uptime_ticks(&self) -> u64 {
        12_345
    }

    fn ticks_per_second(&self) -> u64 {
        100
    }

    fn meminfo(&self) -> Vec<u8> {
        b"MemTotal: 4096 kB\nMemFree: 2048 kB\n".to_vec()
    }

    fn mounts(&self) -> Vec<u8> {
        b"tmpfs / tmpfs rw 0 0\nmock /proc mock ro 0 0\n".to_vec()
    }

    fn mountinfo(&self) -> Vec<u8> {
        b"1 1 0:1 / / rw - tmpfs tmpfs rw\n2 1 0:2 / /proc ro - mock mock ro\n".to_vec()
    }

    fn cgroup(&self) -> Vec<u8> {
        b"0::/mock.slice\n".to_vec()
    }

    fn devices(&self) -> Vec<u8> {
        b"Character devices:\n  4 ttyS\n\nBlock devices:\n  253 vda\n".to_vec()
    }

    fn partitions(&self) -> Vec<u8> {
        b"major minor  #blocks  name\n\n 253        0       4096 vda\n".to_vec()
    }

    fn process_ids(&self) -> Vec<u64> {
        alloc::vec![7, 42]
    }

    fn process(&self, pid: u64) -> Option<ProcProcess> {
        match pid {
            7 => Some(ProcProcess {
                pid: 7,
                ppid: 1,
                pgid: 7,
                sid: 7,
                state: b'S',
                cmdline: b"seven\0--flag\0".to_vec(),
                maps: b"00001000-00002000 r-xp 00000000 00:00 0 [anon]\n".to_vec(),
                exe: b"/bin/seven".to_vec(),
                vm_size: 4096,
                rss_pages: Some(1),
                start_ticks: 11,
            }),
            42 => Some(ProcProcess {
                pid: 42,
                ppid: 7,
                pgid: 7,
                sid: 7,
                state: b'R',
                cmdline: b"mock\0self\0".to_vec(),
                maps: b"00002000-00003000 rw-p 00000000 00:00 0 [anon]\n".to_vec(),
                exe: b"/bin/mock".to_vec(),
                vm_size: 8192,
                rss_pages: Some(2),
                start_ticks: 22,
            }),
            _ => None,
        }
    }

    fn process_fds(&self, pid: u64) -> Vec<u64> {
        if pid == 42 {
            alloc::vec![0, 3]
        } else {
            Vec::new()
        }
    }

    fn self_pid(&self) -> u64 {
        42
    }

    fn readlink(&self, pid: u64, name: &str) -> Option<Vec<u8>> {
        match (pid, name) {
            (42, "exe") => Some(b"/bin/mock".to_vec()),
            (42, "fd/0") => Some(b"/dev/console".to_vec()),
            (42, "fd/3") => Some(b"pipe:[3]".to_vec()),
            _ => None,
        }
    }
}

fn install_mock() -> BackendReset {
    set_backend(&MOCK);
    BackendReset
}

fn mount_ro() -> InodeRef {
    ProcFs::new()
        .mount("proc", MountFlags::RDONLY)
        .expect("proc mount")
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

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[test]
fn root_directory_is_read_only_and_lists_static_entries() {
    let _lock = TEST_LOCK.lock();
    let _reset = BackendReset;
    let root = mount_ro();
    assert_eq!(root.file_type(), FileType::Dir);
    assert_eq!(root.mode(), Mode::new(S_IFDIR | 0o555));

    let entries = root.readdir().unwrap();
    for name in [
        "self",
        "1",
        "uptime",
        "version",
        "meminfo",
        "cmdline",
        "filesystems",
        "mounts",
        "devices",
        "partitions",
    ] {
        assert!(
            entries.iter().any(|entry| entry.name == name),
            "missing {name}"
        );
    }
    let version = root.lookup("version").unwrap();
    assert_eq!(version.file_type(), FileType::File);
    assert_eq!(version.mode(), Mode::new(0o100000 | 0o444));
}

#[test]
fn fallback_files_have_the_expected_contents() {
    let _lock = TEST_LOCK.lock();
    let _reset = BackendReset;
    let root = mount_ro();
    assert_eq!(read_all(&root.lookup("version").unwrap()), VERSION);
    assert_eq!(read_all(&root.lookup("uptime").unwrap()), UPTIME);
    assert_eq!(read_all(&root.lookup("cmdline").unwrap()), CMDLINE);
    assert_eq!(read_all(&root.lookup("filesystems").unwrap()), FILESYSTEMS);
    assert_eq!(read_all(&root.lookup("mounts").unwrap()), MOUNTS);
    let meminfo = read_all(&root.lookup("meminfo").unwrap());
    for key in [
        b"MemTotal:".as_slice(),
        b"MemFree:",
        b"MemAvailable:",
        b"Buffers:",
        b"Cached:",
    ] {
        assert!(contains(&meminfo, key), "missing meminfo key");
    }
    let filesystems = read_all(&root.lookup("filesystems").unwrap());
    for name in [b"proc".as_slice(), b"devpts", b"tmpfs", b"ext4"] {
        assert!(contains(&filesystems, name), "missing filesystem");
    }
}

#[test]
fn fallback_process_directories_keep_the_static_status() {
    let _lock = TEST_LOCK.lock();
    let _reset = BackendReset;
    let root = mount_ro();
    for name in ["self", "1"] {
        let dir = root.lookup(name).unwrap();
        assert_eq!(dir.file_type(), FileType::Dir);
        assert_eq!(dir.mode(), Mode::new(S_IFDIR | 0o555));
        assert_eq!(read_all(&dir.lookup("status").unwrap()), STATUS);
        assert_eq!(read_all(&dir.lookup("cmdline").unwrap()), CMDLINE);
    }
    assert!(root.lookup("1").unwrap().lookup("maps").is_err());
    assert!(root.lookup("2").is_err());
}

#[test]
fn backend_drives_root_files_and_process_listing() {
    let _lock = TEST_LOCK.lock();
    let _reset = install_mock();
    let root = mount_ro();

    let uptime = read_all(&root.lookup("uptime").unwrap());
    assert_eq!(uptime, b"123.45 0.00\n");
    assert_eq!(read_all(&root.lookup("meminfo").unwrap()), MOCK.meminfo());
    assert_eq!(read_all(&root.lookup("mounts").unwrap()), MOCK.mounts());

    let entries = root.readdir().unwrap();
    for name in ["self", "7", "42"] {
        assert!(
            entries.iter().any(|entry| entry.name == name),
            "missing {name}"
        );
    }
}

#[test]
fn self_serves_mountinfo_and_cgroup_from_the_backend() {
    let _lock = TEST_LOCK.lock();
    let _reset = install_mock();
    let root = mount_ro();
    let self_dir = root.lookup("self").unwrap();
    assert_eq!(
        read_all(&self_dir.lookup("mountinfo").unwrap()),
        MOCK.mountinfo()
    );
    assert_eq!(read_all(&self_dir.lookup("cgroup").unwrap()), MOCK.cgroup());
    assert_eq!(read_all(&root.lookup("devices").unwrap()), MOCK.devices());
    assert_eq!(
        read_all(&root.lookup("partitions").unwrap()),
        MOCK.partitions()
    );
}

#[test]
fn fallback_serves_basic_mountinfo_cgroup_devices_and_partitions() {
    let _lock = TEST_LOCK.lock();
    let _reset = BackendReset;
    let root = mount_ro();
    let self_dir = root.lookup("self").unwrap();
    assert_eq!(read_all(&self_dir.lookup("mountinfo").unwrap()), MOUNTINFO);
    assert_eq!(read_all(&self_dir.lookup("cgroup").unwrap()), CGROUP);
    assert_eq!(read_all(&root.lookup("devices").unwrap()), DEVICES);
    assert_eq!(read_all(&root.lookup("partitions").unwrap()), PARTITIONS);
}

#[test]
fn self_resolves_to_the_backend_pid_and_reads_live_files() {
    let _lock = TEST_LOCK.lock();
    let _reset = install_mock();
    let root = mount_ro();

    let self_dir = root.lookup("self").unwrap();
    assert_eq!(self_dir.file_type(), FileType::Dir);
    let status = read_all(&self_dir.lookup("status").unwrap());
    assert!(contains(&status, b"Pid:\t42\n"));
    assert!(contains(&status, b"PPid:\t7\n"));
    assert!(contains(&status, b"State:\tR (running)\n"));
    assert!(contains(&status, b"VmSize:\t8 kB\n"));
    assert!(contains(&status, b"VmRSS:\t8 kB\n"));

    let stat = read_all(&self_dir.lookup("stat").unwrap());
    assert!(stat.starts_with(b"42 (mock) R 7 7 7 "));
    let fields = stat.split(|byte| *byte == b' ').count();
    assert_eq!(fields, 52);

    assert_eq!(
        read_all(&self_dir.lookup("cmdline").unwrap()),
        b"mock\0self\0"
    );
    assert!(contains(
        &read_all(&self_dir.lookup("maps").unwrap()),
        b"00002000-00003000 rw-p"
    ));

    let exe = self_dir.lookup("exe").unwrap();
    assert_eq!(exe.file_type(), FileType::Symlink);
    assert_eq!(exe.mode(), Mode::new(S_IFLNK | 0o777));
    assert_eq!(read_all(&exe), b"/bin/mock");

    let fd = self_dir.lookup("fd").unwrap();
    let entries = fd.readdir().unwrap();
    assert!(entries.iter().any(|entry| entry.name == "0"));
    assert!(entries.iter().any(|entry| entry.name == "3"));
    assert_eq!(fd.lookup("3").unwrap().file_type(), FileType::Symlink);
    assert_eq!(read_all(&fd.lookup("3").unwrap()), b"pipe:[3]");
    assert!(fd.lookup("9").is_err());
    assert!(self_dir.lookup("9").is_err());
}

#[test]
fn reads_honor_offsets_and_short_buffers() {
    let _lock = TEST_LOCK.lock();
    let _reset = install_mock();
    let root = mount_ro();
    let cmdline = root.lookup("7").unwrap().lookup("cmdline").unwrap();
    let mut buffer = [0u8; 8];
    assert_eq!(cmdline.read(0, &mut buffer).unwrap(), 8);
    assert_eq!(&buffer, b"seven\0--");
    assert_eq!(cmdline.read(6, &mut buffer).unwrap(), 7);
    assert_eq!(&buffer[..7], b"--flag\0");
    assert_eq!(cmdline.read(13, &mut buffer).unwrap(), 0);
}

#[test]
fn mutations_fail_with_erofs() {
    let _lock = TEST_LOCK.lock();
    let _reset = BackendReset;
    let root = mount_ro();
    let version = root.lookup("version").unwrap();
    assert_eq!(
        version.write(0, b"x").unwrap_err(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        version.truncate(0).unwrap_err(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        root.create("new", Mode::new(0o644)).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        root.mkdir("new", Mode::new(0o755)).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        root.unlink("version").unwrap_err(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        root.rmdir("self").unwrap_err(),
        KernelError::Abi(Errno::EROFS)
    );
}

#[test]
fn vfs_mount_is_read_only_for_writers() {
    let _lock = TEST_LOCK.lock();
    let _reset = BackendReset;
    let fs = ProcFs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/proc", &fs, "proc", MountFlags::RDONLY)
        .unwrap();

    assert_eq!(read_all(&vfs.resolve("/proc/version").unwrap()), VERSION);
    assert_eq!(
        vfs.open("/proc/version", OpenFlags::RDWR).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    let mut reader = vfs.open("/proc/version", OpenFlags::RDONLY).unwrap();
    assert_eq!(
        reader.write(b"x").unwrap_err(),
        KernelError::Abi(Errno::EBADF)
    );
}

#[test]
fn vfs_readlink_follows_self_exe() {
    let _lock = TEST_LOCK.lock();
    let _reset = install_mock();
    let fs = ProcFs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/proc", &fs, "proc", MountFlags::RDONLY)
        .unwrap();
    let exe = vfs.resolve_nofollow("/proc/self/exe").unwrap();
    assert_eq!(exe.file_type(), FileType::Symlink);
    assert_eq!(read_all(&exe), b"/bin/mock");
}

#[test]
fn oom_score_files_are_readable_and_adj_accepts_writes() {
    let _lock = TEST_LOCK.lock();
    let _reset = install_mock();
    let proc = mount_ro();
    let pid = proc.lookup("42").expect("pid");
    let score = pid.lookup("oom_score").expect("oom_score");
    assert_eq!(read_all(&score), b"0\n");
    let adj = pid.lookup("oom_score_adj").expect("oom_score_adj");
    assert_eq!(read_all(&adj), b"0\n");
    assert_eq!(adj.write(0, b"-500\n"), Ok(5));
    assert_eq!(adj.write(0, b"1001\n"), Err(KernelError::InvalidArgument));
    assert_eq!(adj.write(0, b"abc\n"), Err(KernelError::InvalidArgument));
}

#[test]
fn proc_sys_exposes_kernel_identity_and_writable_hostname() {
    let _lock = TEST_LOCK.lock();
    let root = mount_ro();
    let sys = root.lookup("sys").expect("sys");
    assert_eq!(sys.file_type(), FileType::Dir);
    let kernel = sys.lookup("kernel").expect("kernel");
    let hostname = kernel.lookup("hostname").expect("hostname");
    assert!(read_all(&hostname).ends_with(b"\n"));
    assert_eq!(hostname.write(0, b"labhost\n"), Ok(8));
    assert_eq!(read_all(&hostname), b"labhost\n");
    assert_eq!(hostname.write(0, b"\n"), Err(KernelError::InvalidArgument));
    assert_eq!(hostname.write(0, b"kavrion\n"), Ok(8));
    let cap = kernel.lookup("cap_last_cap").expect("cap_last_cap");
    assert_eq!(read_all(&cap), b"40\n");
    let random = kernel.lookup("random").expect("random");
    let boot_id = random.lookup("boot_id").expect("boot_id");
    assert_eq!(read_all(&boot_id).len(), 37);
    let osrelease = kernel.lookup("osrelease").expect("osrelease");
    assert_eq!(
        read_all(&osrelease),
        alloc::format!("{}\n", kernel_abi::identity::OS_RELEASE).as_bytes()
    );
    assert!(kernel.lookup("missing").is_err());
    let fs = sys.lookup("fs").expect("fs");
    let file_max = fs.lookup("file-max").expect("file-max");
    assert_eq!(file_max.write(0, b"1048576\n"), Ok(8));
    assert_eq!(
        file_max.write(0, b"zero\n"),
        Err(KernelError::InvalidArgument)
    );
}

struct HostState {
    host: [u8; 64],
    host_len: usize,
    domain: [u8; 64],
    domain_len: usize,
}

static MOCK_HOST: SpinLock<HostState> = SpinLock::new(HostState {
    host: [0; 64],
    host_len: 0,
    domain: [0; 64],
    domain_len: 0,
});

struct HostBackend;

static HOST_BACKEND: HostBackend = HostBackend;

impl ProcBackend for HostBackend {
    fn uptime_ticks(&self) -> u64 {
        0
    }

    fn meminfo(&self) -> Vec<u8> {
        Vec::new()
    }

    fn mounts(&self) -> Vec<u8> {
        Vec::new()
    }

    fn process_ids(&self) -> Vec<u64> {
        Vec::new()
    }

    fn process(&self, _pid: u64) -> Option<ProcProcess> {
        None
    }

    fn self_pid(&self) -> u64 {
        1
    }

    fn readlink(&self, _pid: u64, _name: &str) -> Option<Vec<u8>> {
        None
    }

    fn hostname(&self) -> Option<Vec<u8>> {
        let state = MOCK_HOST.lock();
        Some(state.host[..state.host_len].to_vec())
    }

    fn domainname(&self) -> Option<Vec<u8>> {
        let state = MOCK_HOST.lock();
        Some(state.domain[..state.domain_len].to_vec())
    }

    fn set_hostname(&self, name: &str) -> Option<KernelResult<()>> {
        let bytes = name.as_bytes();
        if bytes.len() > 64 {
            return Some(Err(KernelError::InvalidArgument));
        }
        let mut state = MOCK_HOST.lock();
        state.host = [0; 64];
        state.host[..bytes.len()].copy_from_slice(bytes);
        state.host_len = bytes.len();
        Some(Ok(()))
    }

    fn set_domainname(&self, name: &str) -> Option<KernelResult<()>> {
        let bytes = name.as_bytes();
        if bytes.len() > 64 {
            return Some(Err(KernelError::InvalidArgument));
        }
        let mut state = MOCK_HOST.lock();
        state.domain = [0; 64];
        state.domain[..bytes.len()].copy_from_slice(bytes);
        state.domain_len = bytes.len();
        Some(Ok(()))
    }
}

#[test]
fn proc_sys_hostname_routes_through_registered_uts_backend() {
    let _lock = TEST_LOCK.lock();
    {
        let mut state = MOCK_HOST.lock();
        state.host[..4].copy_from_slice(b"mock");
        state.host_len = 4;
        state.domain[..4].copy_from_slice(b"test");
        state.domain_len = 4;
    }
    set_backend(&HOST_BACKEND);
    let _reset = BackendReset;
    let root = mount_ro();
    let sys = root.lookup("sys").expect("sys");
    let kernel = sys.lookup("kernel").expect("kernel");
    let hostname = kernel.lookup("hostname").expect("hostname");
    assert_eq!(read_all(&hostname), b"mock\n");
    assert_eq!(hostname.write(0, b"node-b\n"), Ok(7));
    assert_eq!(read_all(&hostname), b"node-b\n");
    let domainname = kernel.lookup("domainname").expect("domainname");
    assert_eq!(read_all(&domainname), b"test\n");
    assert_eq!(domainname.write(0, b"lab.test\n"), Ok(9));
    assert_eq!(read_all(&domainname), b"lab.test\n");
    assert_eq!(hostname.write(0, b"\n"), Err(KernelError::InvalidArgument));
}
