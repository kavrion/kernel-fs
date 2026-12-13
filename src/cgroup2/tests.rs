//! Host tests for the minimal cgroup v2 driver.

use super::*;
use crate::vfs::Vfs;

fn mounted() -> InodeRef {
    Cgroup2Fs::new()
        .mount("cgroup2", MountFlags::empty())
        .expect("cgroup2 mount")
}

fn read_all(node: &InodeRef) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut offset = 0;
    loop {
        let mut chunk = [0u8; 128];
        let read = node.read(offset, &mut chunk).expect("read");
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
        offset += read as u64;
    }
    bytes
}

fn names(node: &InodeRef) -> Vec<String> {
    node.readdir()
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}

#[test]
fn root_lists_the_standard_attributes() {
    let root = mounted();
    assert_eq!(root.file_type(), FileType::Dir);
    assert_eq!(root.mode(), Mode::new(DIR_MODE));
    assert_eq!(root.ino(), Ino::new(ROOT_INO));

    let entries = names(&root);
    for name in [".", ".."] {
        assert!(entries.contains(&String::from(name)), "missing {name}");
    }
    for attr in Attr::ALL {
        assert!(
            entries.contains(&String::from(attr.name())),
            "missing {}",
            attr.name()
        );
    }
    assert_eq!(root.lookup("missing").err(), Some(KernelError::NotFound));
    assert_eq!(root.lookup("").err(), Some(KernelError::InvalidArgument));
}

#[test]
fn controllers_and_subtree_control_follow_systemd_syntax() {
    let root = mounted();
    let controllers = root.lookup("cgroup.controllers").unwrap();
    assert_eq!(controllers.mode(), Mode::new(FILE_MODE));
    assert_eq!(read_all(&controllers), b"cpuset cpu io memory pids\n");
    assert_eq!(controllers.write(0, b"+cpu +memory\n").unwrap(), 13);

    let subtree = root.lookup("cgroup.subtree_control").unwrap();
    assert_eq!(read_all(&subtree), b"\n");

    let written = b"+cpu +memory +pids";
    assert_eq!(subtree.write(0, written).unwrap(), written.len());
    assert_eq!(read_all(&subtree), b"cpu memory pids\n");

    assert_eq!(subtree.write(0, b"-memory").unwrap(), 7);
    assert_eq!(read_all(&subtree), b"cpu pids\n");

    let invalid = subtree.write(0, b"+disk").err();
    assert_eq!(invalid, Some(KernelError::InvalidArgument));
    let unsigned = subtree.write(0, b"cpu").err();
    assert_eq!(unsigned, Some(KernelError::InvalidArgument));
    let empty = subtree.write(0, b"+").err();
    assert_eq!(empty, Some(KernelError::InvalidArgument));
}

#[test]
fn procs_and_threads_validate_pids_and_report_the_current_one() {
    clear_process_hooks();
    let root = mounted();
    let procs = root.lookup("cgroup.procs").unwrap();
    let threads = root.lookup("cgroup.threads").unwrap();
    assert!(read_all(&procs).is_empty());
    assert!(read_all(&threads).is_empty());

    assert_eq!(procs.write(0, b"1\n").unwrap(), 2);
    assert_eq!(threads.write(0, b"42 7").unwrap(), 4);
    assert_eq!(
        procs.write(0, b"not-a-pid").err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(
        procs.write(0, b"0").err(),
        Some(KernelError::InvalidArgument)
    );

    set_process_hooks(|| 7, |pid| pid == 7);
    assert_eq!(read_all(&procs), b"7\n");
    assert_eq!(procs.write(0, b"7").unwrap(), 1);
    assert_eq!(
        procs.write(0, b"8").err(),
        Some(KernelError::InvalidArgument)
    );
    clear_process_hooks();
}

#[test]
fn events_type_limits_kill_freeze_and_pressure_have_coherent_stubs() {
    let root = mounted();
    let events = root.lookup("cgroup.events").unwrap();
    assert_eq!(read_all(&events), b"populated 2\nfrozen 0\n");
    assert_eq!(read_all(&root.lookup("cgroup.type").unwrap()), b"domain\n");
    assert_eq!(
        read_all(&root.lookup("cgroup.max.depth").unwrap()),
        b"max\n"
    );
    assert_eq!(
        read_all(&root.lookup("cgroup.max.descendants").unwrap()),
        b"max\n"
    );
    assert!(
        String::from_utf8(read_all(&root.lookup("cgroup.stat").unwrap()))
            .unwrap()
            .starts_with("nr_descendants 0\n")
    );

    let freeze = root.lookup("cgroup.freeze").unwrap();
    assert_eq!(read_all(&freeze), b"0\n");
    assert_eq!(freeze.write(0, b"1\n").unwrap(), 2);
    assert_eq!(read_all(&freeze), b"1\n");
    assert_eq!(read_all(&events), b"populated 2\nfrozen 1\n");
    assert_eq!(
        freeze.write(0, b"2").err(),
        Some(KernelError::InvalidArgument)
    );

    let kill = root.lookup("cgroup.kill").unwrap();
    assert_eq!(kill.write(0, b"1").unwrap(), 1);
    assert_eq!(
        kill.write(0, b"0").err(),
        Some(KernelError::InvalidArgument)
    );

    let pressure = String::from_utf8(read_all(&root.lookup("cgroup.pressure").unwrap())).unwrap();
    assert!(pressure.starts_with("some avg10="));
    assert!(pressure.contains("\nfull avg10="));

    let max_depth = root.lookup("cgroup.max.depth").unwrap();
    assert_eq!(max_depth.write(0, b"max").unwrap(), 3);
    assert_eq!(max_depth.write(0, b"12").unwrap(), 2);
    assert_eq!(
        max_depth.write(0, b"deep").err(),
        Some(KernelError::InvalidArgument)
    );
}

#[test]
fn attribute_writes_and_unsupported_mutations_fail_with_erofs() {
    let root = mounted();
    assert_eq!(
        root.lookup("cgroup.events").unwrap().write(0, b"1").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        root.lookup("cgroup.pressure").unwrap().write(0, b"1").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        root.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::EISDIR))
    );
    assert_eq!(
        root.create("file", Mode::new(0o644)).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    // Control files accept the truncate that fopen("we") performs.
    assert!(root.lookup("cgroup.procs").unwrap().truncate(0).is_ok());
    assert!(
        root.lookup("cgroup.procs")
            .unwrap()
            .set_owner(1000, 1000)
            .is_ok()
    );
}

#[test]
fn mkdir_rmdir_build_the_slice_tree() {
    let root = mounted();
    let system = root.mkdir("system.slice", Mode::new(0o755)).unwrap();
    assert_eq!(system.file_type(), FileType::Dir);
    assert_eq!(system.mode(), Mode::new(DIR_MODE));
    assert_eq!(root.lookup("system.slice").unwrap().ino(), system.ino());
    assert!(names(&root).contains(&String::from("system.slice")));

    let app = system.mkdir("app.slice", Mode::new(0o755)).unwrap();
    assert_eq!(system.lookup("app.slice").unwrap().ino(), app.ino());
    assert!(names(&system).contains(&String::from("app.slice")));
    assert!(
        String::from_utf8(read_all(&root.lookup("cgroup.stat").unwrap()))
            .unwrap()
            .starts_with("nr_descendants 2\n")
    );

    assert_eq!(
        root.mkdir("system.slice", Mode::new(0o755)).err(),
        Some(KernelError::AlreadyExists)
    );
    assert_eq!(
        root.mkdir("cgroup.procs", Mode::new(0o755)).err(),
        Some(KernelError::AlreadyExists)
    );
    assert_eq!(
        root.mkdir("", Mode::new(0o755)).err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(
        root.mkdir("a/b", Mode::new(0o755)).err(),
        Some(KernelError::InvalidArgument)
    );

    assert_eq!(
        root.rmdir("system.slice").err(),
        Some(KernelError::Abi(Errno::ENOTEMPTY))
    );
    system.rmdir("app.slice").unwrap();
    assert_eq!(
        system.lookup("app.slice").err(),
        Some(KernelError::NotFound)
    );
    root.rmdir("system.slice").unwrap();
    assert_eq!(
        root.lookup("system.slice").err(),
        Some(KernelError::NotFound)
    );
    assert_eq!(
        root.rmdir("system.slice").err(),
        Some(KernelError::NotFound)
    );
    assert_eq!(
        root.rmdir("cgroup.procs").err(),
        Some(KernelError::Abi(Errno::ENOTDIR))
    );
}

#[test]
fn mounts_and_traverses_through_the_vfs() {
    let fs = Cgroup2Fs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/sys/fs/cgroup", &fs, "cgroup2", MountFlags::empty())
        .unwrap();

    let controllers = vfs.resolve("/sys/fs/cgroup/cgroup.controllers").unwrap();
    assert_eq!(controllers.mode(), Mode::new(FILE_MODE));
    assert_eq!(read_all(&controllers), b"cpuset cpu io memory pids\n");

    vfs.mkdir("/sys/fs/cgroup/init.scope", Mode::new(0o755))
        .unwrap();
    let scope = vfs.resolve("/sys/fs/cgroup/init.scope").unwrap();
    assert_eq!(scope.file_type(), FileType::Dir);
    assert!(names(&scope).contains(&String::from("cgroup.procs")));
    assert!(
        vfs.resolve("/sys/fs/cgroup")
            .unwrap()
            .readdir()
            .unwrap()
            .iter()
            .any(|entry| entry.name == "init.scope")
    );
}
