//! Host tests for the synthetic `/sys/class/tpm/tpm0` device.

use alloc::string::String;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::KernelError;

use super::attr::ATTR_MODE;
use super::catalog::Class;
use super::*;
use crate::mount::MountFlags;
use crate::vfs::{FileType, InodeRef, S_IFREG, Vfs};

fn mounted() -> InodeRef {
    SysFs::new()
        .mount("sysfs", MountFlags::empty())
        .expect("sysfs mount")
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
    while offset < node.size() {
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

#[test]
fn class_tpm_publishes_tpm0_with_linux_numbers_and_version() {
    let root = mounted();
    let class = lookup(&root, "class/tpm");
    assert_eq!(class.file_type(), FileType::Dir);
    assert_eq!(class.ino().get(), Class::Tpm.class_ino());
    let names: Vec<String> = class
        .readdir()
        .expect("readdir")
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(names, [".", "..", "tpm0"]);

    let link = class.lookup("tpm0").expect("tpm0 class link");
    assert_eq!(link.file_type(), FileType::Symlink);
    assert_eq!(read_all(&link), b"../../devices/virtual/tpm/tpm0");

    let device = lookup(&root, "devices/virtual/tpm/tpm0");
    assert_eq!(device.file_type(), FileType::Dir);
    assert_eq!(device.ino().get(), Class::Tpm.device_ino_base());
    let names: Vec<String> = device
        .readdir()
        .expect("readdir")
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(
        names,
        [".", "..", "dev", "uevent", "subsystem", "tpm_version_major"]
    );

    let dev = device.lookup("dev").expect("dev");
    assert_eq!(dev.mode().get(), ATTR_MODE);
    assert_eq!(read_all(&dev), b"10:224\n");

    let uevent = device.lookup("uevent").expect("uevent");
    assert_eq!(read_all(&uevent), b"MAJOR=10\nMINOR=224\nDEVNAME=tpm0\n");

    let subsystem = device.lookup("subsystem").expect("subsystem");
    assert_eq!(subsystem.file_type(), FileType::Symlink);
    assert_eq!(read_all(&subsystem), b"/sys/class/tpm");

    let version = device.lookup("tpm_version_major").expect("version");
    assert_eq!(version.mode().get(), S_IFREG | 0o444);
    assert_eq!(read_all(&version), b"2\n");
    assert_eq!(
        version.write(0, b"3").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
}

#[test]
fn dev_char_maps_10_224_and_vfs_follows_class_link() {
    let root = mounted();
    let link = lookup(&root, "dev/char/10:224");
    assert_eq!(link.file_type(), FileType::Symlink);
    assert_eq!(read_all(&link), b"../../devices/virtual/tpm/tpm0");
    assert_eq!(
        link.ino(),
        lookup(&root, "dev/char/10:224").ino(),
        "dev link inode must be stable"
    );
    let canonical = lookup(&root, "devices/virtual/tpm/tpm0");
    assert_ne!(link.ino(), canonical.ino());
    assert_eq!(canonical.file_type(), FileType::Dir);

    let mut vfs = Vfs::new();
    vfs.mount_fs("/sys", &SysFs::new(), "sysfs", MountFlags::RDONLY)
        .expect("sysfs mount");
    let dev = vfs
        .resolve("/sys/class/tpm/tpm0/dev")
        .expect("resolve tpm dev");
    assert_eq!(read_all(&dev), b"10:224\n");
    let version = vfs
        .resolve("/sys/dev/char/10:224/tpm_version_major")
        .expect("resolve tpm version");
    assert_eq!(read_all(&version), b"2\n");
    let canonical = vfs
        .resolve("/sys/devices/virtual/tpm/tpm0")
        .expect("canonical tpm0");
    assert_eq!(
        vfs.resolve("/sys/class/tpm/tpm0")
            .expect("class symlink")
            .ino(),
        canonical.ino()
    );
}
