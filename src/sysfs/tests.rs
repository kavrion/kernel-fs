//! Host tests for the minimal read-only sysfs device model.

use super::*;
use crate::vfs::Vfs;

fn mounted() -> InodeRef {
    SysFs::new()
        .mount("sysfs", MountFlags::empty())
        .expect("sysfs mount")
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

fn names(node: &InodeRef) -> Vec<String> {
    node.readdir()
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}

#[test]
fn root_lists_class_devices_and_fs() {
    let root = mounted();
    assert_eq!(root.file_type(), FileType::Dir);
    assert_eq!(root.ino(), Ino::new(ROOT_INO));
    let entries = names(&root);
    for name in [".", "..", "class", "devices", "fs"] {
        assert!(entries.contains(&String::from(name)), "missing {name}");
    }
    assert_eq!(root.lookup("missing").err(), Some(KernelError::NotFound));
}

#[test]
fn fs_exposes_the_cgroup_mount_target() {
    let root = mounted();
    let fs = root.lookup("fs").unwrap();
    assert_eq!(fs.file_type(), FileType::Dir);
    assert_eq!(fs.mode(), Mode::new(DIR_MODE));

    let cgroup = fs.lookup("cgroup").unwrap();
    assert_eq!(cgroup.file_type(), FileType::Dir);
    assert_eq!(cgroup.mode(), Mode::new(DIR_MODE));
    assert!(names(&cgroup).contains(&String::from("..")));
    assert_eq!(cgroup.lookup("missing").err(), Some(KernelError::NotFound));
}

#[test]
fn class_tty_lists_the_console_and_serials() {
    let root = mounted();
    let tty = root.lookup("class").unwrap().lookup("tty").unwrap();
    assert_eq!(tty.file_type(), FileType::Dir);
    let entries = names(&tty);
    for name in ["console", "tty1", "ttyS0"] {
        assert!(entries.contains(&String::from(name)), "missing {name}");
    }
    let tty0 = tty.lookup("tty0").err();
    assert_eq!(tty0, Some(KernelError::NotFound));
}

#[test]
fn device_attributes_report_dev_uevent_and_subsystem() {
    let root = mounted();
    let serial = root
        .lookup("class")
        .unwrap()
        .lookup("tty")
        .unwrap()
        .lookup("ttyS0")
        .unwrap();
    assert_eq!(serial.file_type(), FileType::Dir);

    let dev = serial.lookup("dev").unwrap();
    assert_eq!(dev.mode(), Mode::new(ATTR_MODE));
    assert_eq!(read_all(&dev), b"4:64\n");

    let uevent = serial.lookup("uevent").unwrap();
    assert_eq!(read_all(&uevent), b"MAJOR=4\nMINOR=64\nDEVNAME=ttyS0\n");

    let subsystem = serial.lookup("subsystem").unwrap();
    assert_eq!(subsystem.file_type(), FileType::Symlink);
    assert_eq!(subsystem.mode(), Mode::new(LINK_MODE));
    assert_eq!(read_all(&subsystem), b"/sys/class/tty");

    let console = root
        .lookup("class")
        .unwrap()
        .lookup("tty")
        .unwrap()
        .lookup("console")
        .unwrap();
    assert_eq!(read_all(&console.lookup("dev").unwrap()), b"5:1\n");
    assert!(console.lookup("missing").is_err());
}

#[test]
fn devices_virtual_tree_mirrors_class_tty() {
    let root = mounted();
    let virtual_tty = root
        .lookup("devices")
        .unwrap()
        .lookup("virtual")
        .unwrap()
        .lookup("tty")
        .unwrap();
    assert_eq!(virtual_tty.file_type(), FileType::Dir);
    let serial = virtual_tty.lookup("ttyS0").unwrap();
    assert_eq!(read_all(&serial.lookup("dev").unwrap()), b"4:64\n");
    assert_eq!(
        serial.lookup("dev").unwrap().ino(),
        root.lookup("class")
            .unwrap()
            .lookup("tty")
            .unwrap()
            .lookup("ttyS0")
            .unwrap()
            .lookup("dev")
            .unwrap()
            .ino()
    );
}

#[test]
fn mutations_fail_with_erofs() {
    let root = mounted();
    let tty = root.lookup("class").unwrap().lookup("tty").unwrap();
    assert_eq!(
        root.create("new", Mode::new(0o644)).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        tty.mkdir("new", Mode::new(0o755)).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        tty.unlink("ttyS0").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        tty.rmdir("ttyS0").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    let dev = root
        .lookup("class")
        .unwrap()
        .lookup("tty")
        .unwrap()
        .lookup("ttyS0")
        .unwrap()
        .lookup("dev")
        .unwrap();
    assert_eq!(
        dev.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(dev.truncate(0).err(), Some(KernelError::Abi(Errno::EROFS)));
}

#[test]
fn mounts_through_the_vfs() {
    let mut vfs = Vfs::new();
    vfs.mount_fs("/sys", &SysFs::new(), "sysfs", MountFlags::RDONLY)
        .unwrap();
    let dev = vfs.resolve("/sys/class/tty/ttyS0/dev").unwrap();
    assert_eq!(read_all(&dev), b"4:64\n");
}
