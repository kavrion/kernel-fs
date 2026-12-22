//! Core tree, namespace and legacy attribute tests.

use alloc::string::String;

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::KernelError;

use crate::vfs::{FileType, Vfs};

use super::*;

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
    let _guard = hook_guard();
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
    assert!(
        read_all(&procs).is_empty(),
        "recorded pid 1 is no longer alive"
    );
    assert_eq!(procs.write(0, b"7").unwrap(), 1);
    assert_eq!(read_all(&procs), b"7\n");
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
        root.mkdir("memory.max", Mode::new(0o755)).err(),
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

#[test]
fn cgroup_ownership_and_modes_follow_delegation() {
    let root = mounted();
    let service = root.mkdir("user@1000.service", Mode::new(0o755)).unwrap();
    assert_eq!(service.mode(), Mode::new(DIR_MODE));
    assert_eq!(service.uid(), 0);
    assert_eq!(service.gid(), 0);

    // The executor chowns the delegated unit cgroup to the service user.
    service.set_owner(1000, 1000).unwrap();
    assert_eq!(service.uid(), 1000);
    assert_eq!(service.gid(), 1000);

    let procs = service.lookup("cgroup.procs").unwrap();
    assert_eq!(procs.uid(), 1000);
    assert_eq!(procs.gid(), 1000);
    assert_eq!(procs.mode(), Mode::new(FILE_MODE));

    let user = crate::vfs::Credentials::new(1000, 1000, 0);
    let dir_meta = crate::vfs::InodeMeta::from_inode(service.as_ref());
    assert!(dir_meta.check_create(&user).is_ok());
    let procs_meta = crate::vfs::InodeMeta::from_inode(procs.as_ref());
    assert!(procs_meta.check_write(&user).is_ok());

    // A subcgroup created by the delegated user starts writable by that user.
    let init = service.mkdir("init.scope", Mode::new(0o755)).unwrap();
    init.set_owner(1000, 1000).unwrap();
    assert_eq!(init.uid(), 1000);
    assert_eq!(init.gid(), 1000);
    let init_procs = init.lookup("cgroup.procs").unwrap();
    assert_eq!(init_procs.uid(), 1000);
    assert_eq!(init_procs.gid(), 1000);
    assert!(
        crate::vfs::InodeMeta::from_inode(init_procs.as_ref())
            .check_write(&user)
            .is_ok()
    );

    // Explicit attribute chmod/chown is stored independently of the directory.
    init_procs.set_mode(Mode::new(0o600)).unwrap();
    assert_eq!(init_procs.mode(), Mode::new(crate::vfs::S_IFREG | 0o600));
    init_procs.set_owner(0, 0).unwrap();
    service.set_owner(2000, 2000).unwrap();
    assert_eq!(init_procs.uid(), 0, "explicit chown must stick");
    assert_eq!(service.uid(), 2000);

    // Directory mode changes keep the S_IFDIR type bits.
    service.set_mode(Mode::new(0o700)).unwrap();
    assert_eq!(service.mode(), Mode::new(DIR_MODE & !0o055));
}
