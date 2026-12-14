//! Host tests for the minimal read-only sysfs device model.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::{Ino, Mode};
use kernel_core::KernelError;

use super::attr::{ATTR_MODE, LINK_MODE};
use super::catalog::{BlockType, Class, RegisteredBlock, block_type, merge_block_devices};
use super::node::{
    CLASS_INO, DEV_BLOCK_INO, DEV_CHAR_INO, DEV_INO, DEVICES_INO, DEVICES_VIRTUAL_INO, DIR_MODE,
    FS_CGROUP_INO, FS_INO, ROOT_INO,
};
use super::*;
use crate::vfs::{FileType, InodeRef, Vfs};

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
        .expect("readdir")
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}

fn expect_names(node: &InodeRef, expected: &[&str]) {
    let expected: Vec<String> = expected.iter().map(|name| String::from(*name)).collect();
    assert_eq!(names(node), expected);
}

fn lookup(root: &InodeRef, path: &str) -> InodeRef {
    let mut node = root.clone();
    for component in path.split('/').filter(|component| !component.is_empty()) {
        node = node.lookup(component).expect("lookup");
    }
    node
}

fn walk(node: &InodeRef, path: &str, inos: &mut BTreeMap<u64, String>) {
    for entry in node.readdir().expect("readdir") {
        if entry.name == "." || entry.name == ".." {
            continue;
        }
        let child = node.lookup(&entry.name).expect("lookup");
        let child_path = format!("{path}/{}", entry.name);
        let ino = entry.ino.get();
        assert_eq!(child.ino(), entry.ino, "inode mismatch for {child_path}");
        if let Some(previous) = inos.insert(ino, child_path.clone()) {
            panic!("inode {ino} reused by {previous} and {child_path}");
        }
        if child.file_type() == FileType::Dir {
            walk(&child, &child_path, inos);
        }
    }
}

#[test]
fn root_lists_class_devices_and_fs() {
    let root = mounted();
    assert_eq!(root.file_type(), FileType::Dir);
    assert_eq!(root.ino(), Ino::new(ROOT_INO));
    expect_names(&root, &[".", "..", "class", "dev", "devices", "fs"]);
    assert_eq!(root.lookup("missing").err(), Some(KernelError::NotFound));
}

#[test]
fn fs_exposes_the_cgroup_mount_target() {
    let root = mounted();
    let fs = root.lookup("fs").unwrap();
    assert_eq!(fs.file_type(), FileType::Dir);
    assert_eq!(fs.mode(), Mode::new(DIR_MODE));
    assert_eq!(fs.ino(), Ino::new(FS_INO));

    let cgroup = fs.lookup("cgroup").unwrap();
    assert_eq!(cgroup.file_type(), FileType::Dir);
    assert_eq!(cgroup.mode(), Mode::new(DIR_MODE));
    assert_eq!(cgroup.ino(), Ino::new(FS_CGROUP_INO));
    assert!(names(&cgroup).contains(&String::from("..")));
    assert_eq!(cgroup.lookup("missing").err(), Some(KernelError::NotFound));
}

#[test]
fn dev_char_and_block_map_numbers_to_the_device_directory() {
    let root = mounted();
    let dev = root.lookup("dev").unwrap();
    assert_eq!(dev.file_type(), FileType::Dir);
    assert_eq!(dev.ino(), Ino::new(DEV_INO));
    expect_names(&dev, &[".", "..", "char", "block"]);

    let chars = root.lookup("dev").unwrap().lookup("char").unwrap();
    assert_eq!(chars.ino(), Ino::new(DEV_CHAR_INO));
    expect_names(&chars, &[".", "..", "4:1", "4:64", "5:1", "13:64"]);

    let serial = chars.lookup("4:64").unwrap();
    assert_eq!(serial.file_type(), FileType::Symlink);
    assert_eq!(serial.mode(), Mode::new(LINK_MODE));
    let target = b"../../devices/virtual/tty/ttyS0";
    assert_eq!(serial.size(), target.len() as u64);
    assert_eq!(read_all(&serial), target);
    assert_eq!(
        serial.ino(),
        lookup(&root, "dev/char/4:64").ino(),
        "link inode must be stable across lookups"
    );

    let blocks = lookup(&root, "dev/block");
    assert_eq!(blocks.ino(), Ino::new(DEV_BLOCK_INO));
    expect_names(&blocks, &[".", "..", "253:0", "253:1", "253:2"]);
    assert_eq!(
        read_all(&blocks.lookup("253:1").unwrap()),
        b"../../devices/virtual/block/vda"
    );
    assert_eq!(
        blocks.lookup("253:1").unwrap().ino(),
        lookup(&root, "dev/block/253:1").ino()
    );

    assert_eq!(chars.lookup("4:0").err(), Some(KernelError::NotFound));
    assert_eq!(chars.lookup("4").err(), Some(KernelError::NotFound));
    assert_eq!(chars.lookup("4:").err(), Some(KernelError::NotFound));
    assert_eq!(chars.lookup("4:064").err(), Some(KernelError::NotFound));
    assert_eq!(chars.lookup("+4:64").err(), Some(KernelError::NotFound));
    assert_eq!(blocks.lookup("4:64").err(), Some(KernelError::NotFound));
    assert_eq!(dev.lookup("missing").err(), Some(KernelError::NotFound));
}

#[test]
fn dev_links_keep_a_distinct_inode_from_the_target() {
    let root = mounted();
    for (link, target) in [
        ("dev/char/4:64", "devices/virtual/tty/ttyS0"),
        ("dev/char/13:64", "devices/virtual/input/event0"),
        ("dev/block/253:0", "devices/virtual/block/nvme0n1"),
    ] {
        let link_node = lookup(&root, link);
        let target_node = lookup(&root, target);
        assert_ne!(
            link_node.ino(),
            target_node.ino(),
            "a /sys/dev link must not reuse its target inode"
        );
        assert_eq!(link_node.file_type(), FileType::Symlink);
        assert_eq!(target_node.file_type(), FileType::Dir);
    }
}

#[test]
fn class_lists_the_four_subsystems() {
    let root = mounted();
    let class = root.lookup("class").unwrap();
    assert_eq!(class.ino(), Ino::new(CLASS_INO));
    expect_names(&class, &[".", "..", "tty", "block", "net", "input"]);
    assert_eq!(class.lookup("missing").err(), Some(KernelError::NotFound));

    let virtual_root = lookup(&root, "devices/virtual");
    assert_eq!(virtual_root.ino(), Ino::new(DEVICES_VIRTUAL_INO));
    expect_names(&virtual_root, &[".", "..", "tty", "block", "net", "input"]);
    assert_eq!(
        lookup(&root, "devices").ino(),
        Ino::new(DEVICES_INO),
        "devices inode drifted"
    );
}

#[test]
fn class_tty_lists_the_console_and_serials() {
    let root = mounted();
    let tty = root.lookup("class").unwrap().lookup("tty").unwrap();
    assert_eq!(tty.file_type(), FileType::Dir);
    assert_eq!(tty.ino(), Ino::new(Class::Tty.class_ino()));
    expect_names(&tty, &[".", "..", "console", "tty1", "ttyS0"]);
    assert_eq!(tty.lookup("tty0").err(), Some(KernelError::NotFound));
}

#[test]
fn device_attributes_report_dev_uevent_and_subsystem() {
    let root = mounted();
    let serial = lookup(&root, "class/tty/ttyS0");
    assert_eq!(serial.file_type(), FileType::Dir);

    let dev = serial.lookup("dev").unwrap();
    assert_eq!(dev.mode(), Mode::new(ATTR_MODE));
    assert_eq!(dev.size(), 5);
    assert_eq!(read_all(&dev), b"4:64\n");

    let uevent = serial.lookup("uevent").unwrap();
    assert_eq!(read_all(&uevent), b"MAJOR=4\nMINOR=64\nDEVNAME=ttyS0\n");

    let subsystem = serial.lookup("subsystem").unwrap();
    assert_eq!(subsystem.file_type(), FileType::Symlink);
    assert_eq!(subsystem.mode(), Mode::new(LINK_MODE));
    assert_eq!(read_all(&subsystem), b"/sys/class/tty");

    let console = lookup(&root, "class/tty/console");
    assert_eq!(read_all(&console.lookup("dev").unwrap()), b"5:1\n");
    assert_eq!(console.lookup("missing").err(), Some(KernelError::NotFound));
}

#[test]
fn devices_virtual_tree_mirrors_class_tty() {
    let root = mounted();
    let virtual_tty = lookup(&root, "devices/virtual/tty");
    assert_eq!(virtual_tty.file_type(), FileType::Dir);
    assert_eq!(virtual_tty.ino(), Ino::new(Class::Tty.devices_ino()));
    expect_names(&virtual_tty, &[".", "..", "console", "tty1", "ttyS0"]);

    let serial = virtual_tty.lookup("ttyS0").unwrap();
    assert_eq!(read_all(&serial.lookup("dev").unwrap()), b"4:64\n");
    assert_eq!(serial.ino(), lookup(&root, "class/tty/ttyS0").ino());
    assert_eq!(
        serial.lookup("dev").unwrap().ino(),
        lookup(&root, "class/tty/ttyS0/dev").ino()
    );
}

#[test]
fn class_block_lists_the_lab_inventory() {
    let root = mounted();
    let block = lookup(&root, "class/block");
    assert_eq!(block.file_type(), FileType::Dir);
    assert_eq!(block.ino(), Ino::new(Class::Block.class_ino()));
    expect_names(&block, &[".", "..", "nvme0n1", "vda", "vda1"]);
    assert_eq!(block.lookup("sda").err(), Some(KernelError::NotFound));

    let whole = lookup(&root, "class/block/vda");
    assert_eq!(whole.file_type(), FileType::Dir);
    assert_eq!(read_all(&whole.lookup("dev").unwrap()), b"253:1\n");
    assert_eq!(
        read_all(&whole.lookup("uevent").unwrap()),
        b"MAJOR=253\nMINOR=1\nDEVNAME=vda\nDEVTYPE=disk\n"
    );
    assert_eq!(
        read_all(&whole.lookup("subsystem").unwrap()),
        b"/sys/class/block"
    );

    let partition = lookup(&root, "class/block/vda1");
    assert_eq!(read_all(&partition.lookup("dev").unwrap()), b"253:2\n");
    assert_eq!(
        read_all(&partition.lookup("uevent").unwrap()),
        b"MAJOR=253\nMINOR=2\nDEVNAME=vda1\nDEVTYPE=partition\n"
    );

    let nvme = lookup(&root, "class/block/nvme0n1");
    assert_eq!(read_all(&nvme.lookup("dev").unwrap()), b"253:0\n");
    assert!(read_all(&nvme.lookup("uevent").unwrap()).ends_with(b"DEVTYPE=disk\n"));
}

#[test]
fn block_type_recognizes_partitions_and_namespaces() {
    let names: Vec<String> = ["nvme0n1", "nvme0n1p1", "vda", "vda1", "vdb"]
        .iter()
        .map(|name| String::from(*name))
        .collect();
    assert_eq!(block_type("vda", &names), BlockType::Disk);
    assert_eq!(block_type("vda1", &names), BlockType::Partition);
    assert_eq!(block_type("nvme0n1", &names), BlockType::Disk);
    assert_eq!(block_type("nvme0n1p1", &names), BlockType::Partition);
    assert_eq!(block_type("vdb", &names), BlockType::Disk);
    assert_eq!(block_type("vdc1", &names), BlockType::Disk);
    assert_eq!(BlockType::Disk.name(), "disk");
    assert_eq!(BlockType::Partition.name(), "partition");
}

#[test]
fn live_registry_overrides_lab_numbers_and_sizes() {
    let live = vec![
        RegisteredBlock {
            name: String::from("vda"),
            major: 253,
            minor: 0,
            size_sectors: 4096,
            devtype: BlockType::Disk,
        },
        RegisteredBlock {
            name: String::from("vdb"),
            major: 253,
            minor: 1,
            size_sectors: 2048,
            devtype: BlockType::Disk,
        },
    ];
    let devices = merge_block_devices(live);
    let names: Vec<&str> = devices.iter().map(|device| device.name.as_str()).collect();
    assert_eq!(names, ["nvme0n1", "vda", "vda1", "vdb"]);

    let vda = devices.iter().find(|device| device.name == "vda").unwrap();
    assert_eq!(vda.kind.numbers(), Some((253, 0)));
    assert_eq!(vda.kind.size_sectors(), Some(4096));

    let vdb = devices.iter().find(|device| device.name == "vdb").unwrap();
    assert_eq!(vdb.kind.numbers(), Some((253, 1)));
    assert_eq!(vdb.kind.size_sectors(), Some(2048));

    let nvme = devices
        .iter()
        .find(|device| device.name == "nvme0n1")
        .unwrap();
    assert_eq!(nvme.kind.numbers(), Some((253, 2)));
    assert_eq!(nvme.kind.size_sectors(), Some(262_144));

    let partition = devices.iter().find(|device| device.name == "vda1").unwrap();
    assert_eq!(partition.kind.numbers(), Some((253, 3)));
    assert_eq!(partition.kind.size_sectors(), Some(65_536));
}

#[test]
fn devices_block_exposes_size_in_sectors() {
    let root = mounted();
    let block = lookup(&root, "devices/virtual/block");
    assert_eq!(block.ino(), Ino::new(Class::Block.devices_ino()));
    expect_names(&block, &[".", "..", "nvme0n1", "vda", "vda1"]);

    assert_eq!(
        read_all(&lookup(&root, "devices/virtual/block/vda/size")),
        b"131072\n"
    );
    assert_eq!(
        read_all(&lookup(&root, "devices/virtual/block/vda1/size")),
        b"65536\n"
    );
    assert_eq!(
        read_all(&lookup(&root, "devices/virtual/block/nvme0n1/size")),
        b"262144\n"
    );
    assert_eq!(
        lookup(&root, "class/block/vda").lookup("size").err(),
        Some(KernelError::NotFound)
    );
    assert_eq!(
        lookup(&root, "devices/virtual/block/vda").ino(),
        lookup(&root, "class/block/vda").ino()
    );
}

#[test]
fn net_publishes_eth0_without_dev_numbers() {
    let root = mounted();
    let net = lookup(&root, "class/net");
    assert_eq!(net.ino(), Ino::new(Class::Net.class_ino()));
    expect_names(&net, &[".", "..", "eth0"]);

    let eth0 = lookup(&root, "class/net/eth0");
    assert_eq!(
        read_all(&eth0.lookup("uevent").unwrap()),
        b"INTERFACE=eth0\n"
    );
    assert_eq!(
        read_all(&eth0.lookup("subsystem").unwrap()),
        b"/sys/class/net"
    );
    assert_eq!(read_all(&eth0.lookup("ifindex").unwrap()), b"1\n");
    assert_eq!(read_all(&eth0.lookup("type").unwrap()), b"1\n");
    assert_eq!(
        read_all(&eth0.lookup("address").unwrap()),
        b"00:00:00:00:00:00\n"
    );
    assert_eq!(eth0.lookup("dev").err(), Some(KernelError::NotFound));

    let virtual_net = lookup(&root, "devices/virtual/net");
    assert_eq!(
        virtual_net.ino(),
        Ino::new(Class::Net.devices_ino()),
        "virtual net inode drifted"
    );
    expect_names(&virtual_net, &[".", "..", "eth0"]);
    let mirror = lookup(&root, "devices/virtual/net/eth0");
    assert_eq!(mirror.ino(), eth0.ino());
    assert_eq!(
        read_all(&mirror.lookup("uevent").unwrap()),
        b"INTERFACE=eth0\n"
    );
    assert_eq!(
        mirror.lookup("subsystem").unwrap().ino(),
        eth0.lookup("subsystem").unwrap().ino()
    );
}

#[test]
fn input_publishes_event0_with_dev_and_uevent() {
    let root = mounted();
    let input = lookup(&root, "class/input");
    assert_eq!(input.ino(), Ino::new(Class::Input.class_ino()));
    expect_names(&input, &[".", "..", "event0"]);

    let event = lookup(&root, "class/input/event0");
    assert_eq!(read_all(&event.lookup("dev").unwrap()), b"13:64\n");
    assert_eq!(
        read_all(&event.lookup("uevent").unwrap()),
        b"MAJOR=13\nMINOR=64\nDEVNAME=input/event0\nNAME=\"Kavrion input\"\n"
    );
    assert_eq!(
        read_all(&event.lookup("subsystem").unwrap()),
        b"/sys/class/input"
    );

    let virtual_input = lookup(&root, "devices/virtual/input");
    assert_eq!(virtual_input.ino(), Ino::new(Class::Input.devices_ino()));
    expect_names(&virtual_input, &[".", "..", "event0"]);
    let mirror = lookup(&root, "devices/virtual/input/event0");
    assert_eq!(mirror.ino(), event.ino());
    assert_eq!(
        read_all(&mirror.lookup("dev").unwrap()),
        read_all(&event.lookup("dev").unwrap())
    );
}

#[test]
fn unknown_paths_are_not_found() {
    let root = mounted();
    assert_eq!(
        lookup(&root, "class/net/eth0/uevent").lookup("x").err(),
        Some(KernelError::Abi(Errno::ENOTDIR))
    );
    assert_eq!(
        lookup(&root, "class/block").lookup("sda").err(),
        Some(KernelError::NotFound)
    );
    assert_eq!(
        lookup(&root, "devices/virtual/input/event0")
            .lookup("missing")
            .err(),
        Some(KernelError::NotFound)
    );
    assert_eq!(
        lookup(&root, "dev/char/4:64").lookup("x").err(),
        Some(KernelError::Abi(Errno::ENOTDIR))
    );
    assert_eq!(
        lookup(&root, "dev/char").lookup("not-a-number").err(),
        Some(KernelError::NotFound)
    );
    let mut buffer = [0u8; 4];
    assert_eq!(
        lookup(&root, "class").read(0, &mut buffer).err(),
        Some(KernelError::Abi(Errno::EISDIR))
    );
    assert_eq!(
        lookup(&root, "dev").read(0, &mut buffer).err(),
        Some(KernelError::Abi(Errno::EISDIR))
    );
}

#[test]
fn mutations_fail_with_erofs() {
    let root = mounted();
    let class = root.lookup("class").unwrap();
    let block = lookup(&root, "class/block");
    assert_eq!(
        root.create("new", Mode::new(0o644)).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        class.mkdir("new", Mode::new(0o755)).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        block.unlink("vda").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        block.rmdir("vda").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    let dev = lookup(&root, "class/block/vda/dev");
    assert_eq!(
        dev.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(dev.truncate(0).err(), Some(KernelError::Abi(Errno::EROFS)));
    let net_uevent = lookup(&root, "class/net/eth0/uevent");
    assert_eq!(
        net_uevent.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    let dev_link = lookup(&root, "dev/char/4:64");
    assert_eq!(
        dev_link.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        dev_link.truncate(0).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
}

#[test]
fn inodes_are_unique_and_stable_across_both_views() {
    let root = mounted();
    let class = root.lookup("class").unwrap();
    let mut inos = BTreeMap::new();
    walk(&class, "/sys/class", &mut inos);

    let mut dev_inos = BTreeMap::new();
    walk(&lookup(&root, "dev"), "/sys/dev", &mut dev_inos);
    assert_eq!(
        dev_inos.get(&DEV_CHAR_INO).map(String::as_str),
        Some("/sys/dev/char")
    );
    assert_eq!(
        dev_inos.get(&DEV_BLOCK_INO).map(String::as_str),
        Some("/sys/dev/block")
    );

    let mut fixed = BTreeMap::new();
    for (name, ino) in [
        ("/sys", ROOT_INO),
        ("/sys/dev", DEV_INO),
        ("/sys/devices", DEVICES_INO),
        ("/sys/devices/virtual", DEVICES_VIRTUAL_INO),
        ("/sys/fs", FS_INO),
        ("/sys/fs/cgroup", FS_CGROUP_INO),
        ("/sys/devices/virtual/tty", Class::Tty.devices_ino()),
        ("/sys/devices/virtual/block", Class::Block.devices_ino()),
        ("/sys/devices/virtual/net", Class::Net.devices_ino()),
        ("/sys/devices/virtual/input", Class::Input.devices_ino()),
    ] {
        assert!(
            fixed.insert(ino, String::from(name)).is_none(),
            "fixed inode {ino} duplicated"
        );
        assert!(
            !inos.contains_key(&ino),
            "inode {ino} collides between class tree and {name}"
        );
    }

    for (ino, path) in &dev_inos {
        assert!(
            !inos.contains_key(ino),
            "inode {ino} collides between /sys/dev ({path}) and the class tree"
        );
        assert!(
            !fixed.contains_key(ino),
            "inode {ino} collides between /sys/dev ({path}) and a fixed directory"
        );
    }

    for (class, name) in [
        (Class::Tty, "ttyS0"),
        (Class::Block, "vda"),
        (Class::Net, "eth0"),
        (Class::Input, "event0"),
    ] {
        let class_device = lookup(&root, &format!("class/{}/{name}", class.name()));
        let virtual_device = lookup(&root, &format!("devices/virtual/{}/{name}", class.name()));
        assert_eq!(class_device.ino(), virtual_device.ino());
        assert_eq!(
            class_device.ino(),
            lookup(&root, &format!("class/{}/{name}", class.name())).ino(),
            "inos must be stable across lookups"
        );
        for entry in class_device.readdir().unwrap() {
            if entry.name == "." || entry.name == ".." {
                continue;
            }
            let mirror = virtual_device.lookup(&entry.name).unwrap();
            assert_eq!(mirror.ino(), entry.ino);
        }
    }
}

#[test]
fn mounts_through_the_vfs() {
    let mut vfs = Vfs::new();
    vfs.mount_fs("/sys", &SysFs::new(), "sysfs", MountFlags::RDONLY)
        .unwrap();
    let dev = vfs.resolve("/sys/class/tty/ttyS0/dev").unwrap();
    assert_eq!(read_all(&dev), b"4:64\n");
    let uevent = vfs.resolve("/sys/class/block/vda/uevent").unwrap();
    assert_eq!(
        read_all(&uevent),
        b"MAJOR=253\nMINOR=1\nDEVNAME=vda\nDEVTYPE=disk\n"
    );
    let net = vfs.resolve("/sys/class/net/eth0/uevent").unwrap();
    assert_eq!(read_all(&net), b"INTERFACE=eth0\n");
    let input = vfs
        .resolve("/sys/devices/virtual/input/event0/dev")
        .unwrap();
    assert_eq!(read_all(&input), b"13:64\n");
}

#[test]
fn vfs_follows_the_dev_number_symlinks() {
    let mut vfs = Vfs::new();
    vfs.mount_fs("/sys", &SysFs::new(), "sysfs", MountFlags::RDONLY)
        .unwrap();

    let link = vfs.resolve_nofollow("/sys/dev/char/4:64").unwrap();
    assert_eq!(link.file_type(), FileType::Symlink);
    assert_eq!(read_all(&link), b"../../devices/virtual/tty/ttyS0");

    let followed = vfs.resolve("/sys/dev/char/4:64").unwrap();
    let canonical = vfs.resolve("/sys/devices/virtual/tty/ttyS0").unwrap();
    assert_eq!(followed.ino(), canonical.ino());
    assert_eq!(read_all(&followed.lookup("dev").unwrap()), b"4:64\n");

    let block = vfs.resolve("/sys/dev/block/253:1").unwrap();
    assert_eq!(
        read_all(&block.lookup("uevent").unwrap()),
        b"MAJOR=253\nMINOR=1\nDEVNAME=vda\nDEVTYPE=disk\n"
    );
}
