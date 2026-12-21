//! Host tests for the synthetic sysfs device model.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::flags::OpenFlags;
use kernel_abi::types::{Ino, Mode};
use kernel_core::KernelError;

use super::attr::{ATTR_MODE, LINK_MODE, WRITE_ATTR_MODE};
use super::catalog::{BlockType, Class, RegisteredBlock, block_type, merge_block_devices};
use super::node::{
    BUS_VIRTIO_INO, CLASS_INO, DEV_BLOCK_INO, DEV_CHAR_INO, DEV_INO, DEVICES_INO,
    DEVICES_VIRTUAL_INO, DIR_MODE, FS_CGROUP_INO, FS_INO, ROOT_INO,
};
use super::uevent::TEST_LOCK;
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
    expect_names(
        &root,
        &[
            ".", "..", "block", "bus", "class", "dev", "devices", "firmware", "fs", "module",
        ],
    );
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
    expect_names(
        &chars,
        &[
            ".", "..", "4:0", "4:1", "4:64", "5:0", "5:1", "5:2", "10:224", "13:64", "13:65",
            "226:0", "226:128",
        ],
    );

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

    let tty0_link = chars.lookup("4:0").unwrap();
    assert_eq!(tty0_link.file_type(), FileType::Symlink);
    assert_eq!(read_all(&tty0_link), b"../../devices/virtual/tty/tty0");
    assert_eq!(
        tty0_link.ino(),
        lookup(&root, "dev/char/4:0").ino(),
        "tty0 link inode must be stable across lookups"
    );
    assert_eq!(chars.lookup("4:2").err(), Some(KernelError::NotFound));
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
        ("dev/char/4:0", "devices/virtual/tty/tty0"),
        ("dev/char/4:64", "devices/virtual/tty/ttyS0"),
        ("dev/char/10:224", "devices/virtual/tpm/tpm0"),
        ("dev/char/13:64", "devices/virtual/input/event0"),
        ("dev/char/13:65", "devices/virtual/input/event1"),
        ("dev/char/226:0", "devices/virtual/drm/card0"),
        ("dev/char/226:128", "devices/virtual/drm/renderD128"),
        ("dev/block/253:0", "devices/virtual/block/nvme0n1"),
        ("class/tty/tty0", "devices/virtual/tty/tty0"),
        ("class/tty/ttyS0", "devices/virtual/tty/ttyS0"),
        ("class/block/vda", "devices/virtual/block/vda"),
        ("class/net/eth0", "devices/virtual/net/eth0"),
        ("class/input/event0", "devices/virtual/input/event0"),
        ("class/input/event1", "devices/virtual/input/event1"),
        ("class/tpm/tpm0", "devices/virtual/tpm/tpm0"),
        ("class/drm/card0", "devices/virtual/drm/card0"),
        ("class/drm/renderD128", "devices/virtual/drm/renderD128"),
    ] {
        let link_node = lookup(&root, link);
        let target_node = lookup(&root, target);
        assert_ne!(
            link_node.ino(),
            target_node.ino(),
            "{link} must not reuse its target inode"
        );
        assert_eq!(link_node.file_type(), FileType::Symlink);
        assert_eq!(link_node.mode(), Mode::new(LINK_MODE));
        assert_eq!(target_node.file_type(), FileType::Dir);
    }
}

#[test]
fn class_lists_the_device_subsystems() {
    let root = mounted();
    let class = root.lookup("class").unwrap();
    assert_eq!(class.ino(), Ino::new(CLASS_INO));
    expect_names(
        &class,
        &[
            ".",
            "..",
            "tty",
            "block",
            "net",
            "input",
            "tpm",
            "drm",
            "sound",
            "backlight",
            "power_supply",
            "thermal",
            "hwmon",
            "leds",
            "rfkill",
        ],
    );
    assert_eq!(class.lookup("missing").err(), Some(KernelError::NotFound));

    let virtual_root = lookup(&root, "devices/virtual");
    assert_eq!(virtual_root.ino(), Ino::new(DEVICES_VIRTUAL_INO));
    expect_names(
        &virtual_root,
        &[
            ".",
            "..",
            "tty",
            "block",
            "net",
            "input",
            "tpm",
            "drm",
            "sound",
            "backlight",
            "power_supply",
            "thermal",
            "hwmon",
            "leds",
            "rfkill",
        ],
    );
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
    expect_names(
        &tty,
        &[".", "..", "console", "ptmx", "tty", "tty0", "tty1", "ttyS0"],
    );
    assert_eq!(
        read_all(&tty.lookup("tty0").unwrap()),
        b"../../devices/virtual/tty/tty0"
    );

    let serial = tty.lookup("ttyS0").unwrap();
    assert_eq!(serial.file_type(), FileType::Symlink);
    assert_eq!(serial.mode(), Mode::new(LINK_MODE));
    assert_eq!(
        serial.size(),
        b"../../devices/virtual/tty/ttyS0".len() as u64
    );
    assert_eq!(read_all(&serial), b"../../devices/virtual/tty/ttyS0");
}

#[test]
fn device_attributes_report_dev_uevent_and_subsystem() {
    let root = mounted();
    let serial = lookup(&root, "devices/virtual/tty/ttyS0");
    assert_eq!(serial.file_type(), FileType::Dir);

    let dev = serial.lookup("dev").unwrap();
    assert_eq!(dev.mode(), Mode::new(ATTR_MODE));
    assert_eq!(dev.size(), 5);
    assert_eq!(read_all(&dev), b"4:64\n");

    let uevent = serial.lookup("uevent").unwrap();
    assert_eq!(uevent.mode(), Mode::new(WRITE_ATTR_MODE));
    assert_eq!(read_all(&uevent), b"MAJOR=4\nMINOR=64\nDEVNAME=ttyS0\n");

    let subsystem = serial.lookup("subsystem").unwrap();
    assert_eq!(subsystem.file_type(), FileType::Symlink);
    assert_eq!(subsystem.mode(), Mode::new(LINK_MODE));
    assert_eq!(read_all(&subsystem), b"/sys/class/tty");

    // A virtual tty has no parent bus device, so Linux omits `device` and
    // `driver`; udev rules degrade SYSTEMD_READY only when DRIVERS matches.
    assert_eq!(serial.lookup("device").err(), Some(KernelError::NotFound));
    assert_eq!(serial.lookup("driver").err(), Some(KernelError::NotFound));

    expect_names(&serial, &[".", "..", "dev", "uevent", "subsystem"]);

    let console = lookup(&root, "devices/virtual/tty/console");
    assert_eq!(read_all(&console.lookup("dev").unwrap()), b"5:1\n");
    assert_eq!(console.lookup("missing").err(), Some(KernelError::NotFound));
}

#[test]
fn tty0_publishes_dev_active_and_char_reverse_link() {
    let root = mounted();
    let tty0 = lookup(&root, "devices/virtual/tty/tty0");
    assert_eq!(tty0.file_type(), FileType::Dir);
    assert_eq!(read_all(&tty0.lookup("dev").unwrap()), b"4:0\n");
    assert_eq!(
        read_all(&tty0.lookup("uevent").unwrap()),
        b"MAJOR=4\nMINOR=0\nDEVNAME=tty0\n"
    );
    assert_eq!(
        read_all(&tty0.lookup("subsystem").unwrap()),
        b"/sys/class/tty"
    );
    expect_names(&tty0, &[".", "..", "dev", "uevent", "subsystem", "active"]);

    // systemd-logind opens /sys/class/tty/tty0/active to decide CanTTY.
    let active = tty0.lookup("active").unwrap();
    assert_eq!(active.mode(), Mode::new(ATTR_MODE));
    assert_eq!(read_all(&active), b"tty1\n");
    assert_eq!(active.size(), 5);

    // Only tty0 exposes active; other ttys keep the base attribute set.
    let serial = lookup(&root, "devices/virtual/tty/ttyS0");
    assert_eq!(serial.lookup("active").err(), Some(KernelError::NotFound));

    // /sys/dev/char/4:0 and the class symlink both reach tty0.
    let char_link = lookup(&root, "dev/char/4:0");
    assert_eq!(char_link.file_type(), FileType::Symlink);
    assert_eq!(read_all(&char_link), b"../../devices/virtual/tty/tty0");
    assert_eq!(
        lookup(&root, "class/tty/tty0").file_type(),
        FileType::Symlink
    );

    let mut vfs = Vfs::new();
    vfs.mount_fs("/sys", &SysFs::new(), "sysfs", MountFlags::empty())
        .unwrap();
    let class_active = vfs.resolve("/sys/class/tty/tty0/active").unwrap();
    assert_eq!(read_all(&class_active), b"tty1\n");
    let by_devnum = vfs.resolve("/sys/dev/char/4:0/active").unwrap();
    assert_eq!(read_all(&by_devnum), b"tty1\n");
    assert_eq!(
        by_devnum.ino(),
        class_active.ino(),
        "/sys/dev/char/4:0 must resolve to the tty0 attribute"
    );
}

#[test]
fn devices_virtual_tree_mirrors_class_tty() {
    let root = mounted();
    let virtual_tty = lookup(&root, "devices/virtual/tty");
    assert_eq!(virtual_tty.file_type(), FileType::Dir);
    assert_eq!(virtual_tty.ino(), Ino::new(Class::Tty.devices_ino()));
    expect_names(
        &virtual_tty,
        &[".", "..", "console", "ptmx", "tty", "tty0", "tty1", "ttyS0"],
    );

    let serial = virtual_tty.lookup("ttyS0").unwrap();
    assert_eq!(read_all(&serial.lookup("dev").unwrap()), b"4:64\n");
    assert_eq!(
        read_all(&lookup(&root, "class/tty/ttyS0")),
        b"../../devices/virtual/tty/ttyS0"
    );
    assert_eq!(
        serial.lookup("dev").unwrap().ino(),
        lookup(&root, "devices/virtual/tty/ttyS0/dev").ino()
    );

    let mut vfs = Vfs::new();
    vfs.mount_fs("/sys", &SysFs::new(), "sysfs", MountFlags::empty())
        .unwrap();
    let through_class = vfs.resolve("/sys/class/tty/ttyS0").unwrap();
    assert_eq!(through_class.ino(), serial.ino());
    let class_dev = vfs.resolve("/sys/class/tty/ttyS0/dev").unwrap();
    assert_eq!(class_dev.ino(), serial.lookup("dev").unwrap().ino());
    assert_eq!(read_all(&class_dev), b"4:64\n");
}

#[test]
fn class_block_lists_the_lab_inventory() {
    let root = mounted();
    let block = lookup(&root, "class/block");
    assert_eq!(block.file_type(), FileType::Dir);
    assert_eq!(block.ino(), Ino::new(Class::Block.class_ino()));
    expect_names(&block, &[".", "..", "nvme0n1", "vda", "vda1"]);
    assert_eq!(block.lookup("sda").err(), Some(KernelError::NotFound));

    let link = block.lookup("vda").unwrap();
    assert_eq!(link.file_type(), FileType::Symlink);
    assert_eq!(read_all(&link), b"../../devices/virtual/block/vda");

    let whole = lookup(&root, "devices/virtual/block/vda");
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

    let partition = lookup(&root, "devices/virtual/block/vda1");
    assert_eq!(read_all(&partition.lookup("dev").unwrap()), b"253:2\n");
    assert_eq!(
        read_all(&partition.lookup("uevent").unwrap()),
        b"MAJOR=253\nMINOR=2\nDEVNAME=vda1\nDEVTYPE=partition\n"
    );

    let nvme = lookup(&root, "devices/virtual/block/nvme0n1");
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
    let class_link = lookup(&root, "class/block/vda");
    assert_eq!(class_link.file_type(), FileType::Symlink);
    assert_eq!(read_all(&class_link), b"../../devices/virtual/block/vda");
    assert_eq!(
        lookup(&root, "devices/virtual/block/vda").ino(),
        Ino::new(Class::Block.device_ino_base() + 8)
    );

    // Linux exposes block attributes through the class symlink too.
    let mut vfs = Vfs::new();
    vfs.mount_fs("/sys", &SysFs::new(), "sysfs", MountFlags::empty())
        .unwrap();
    assert_eq!(
        read_all(&vfs.resolve("/sys/class/block/vda/size").unwrap()),
        b"131072\n"
    );
}

#[test]
fn net_publishes_eth0_without_dev_numbers() {
    let root = mounted();
    let net = lookup(&root, "class/net");
    assert_eq!(net.ino(), Ino::new(Class::Net.class_ino()));
    expect_names(&net, &[".", "..", "eth0", "lo"]);

    assert_eq!(
        read_all(&lookup(&root, "class/net/eth0")),
        b"../../devices/virtual/net/eth0"
    );
    let eth0 = lookup(&root, "devices/virtual/net/eth0");
    assert_eq!(
        read_all(&eth0.lookup("uevent").unwrap()),
        b"INTERFACE=eth0\nIFINDEX=2\n"
    );
    assert_eq!(
        read_all(&eth0.lookup("subsystem").unwrap()),
        b"/sys/class/net"
    );
    assert_eq!(read_all(&eth0.lookup("ifindex").unwrap()), b"2\n");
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
    expect_names(&virtual_net, &[".", "..", "eth0", "lo"]);
    let mirror = virtual_net.lookup("eth0").unwrap();
    assert_eq!(mirror.ino(), eth0.ino());
    assert_eq!(
        read_all(&mirror.lookup("uevent").unwrap()),
        b"INTERFACE=eth0\nIFINDEX=2\n"
    );
    assert_eq!(
        mirror.lookup("subsystem").unwrap().ino(),
        eth0.lookup("subsystem").unwrap().ino()
    );
}

#[test]
fn input_publishes_event0_and_event1_with_dev_and_uevent() {
    let root = mounted();
    let input = lookup(&root, "class/input");
    assert_eq!(input.ino(), Ino::new(Class::Input.class_ino()));
    expect_names(&input, &[".", "..", "event0", "event1"]);

    assert_eq!(
        read_all(&lookup(&root, "class/input/event0")),
        b"../../devices/virtual/input/event0"
    );
    let event = lookup(&root, "devices/virtual/input/event0");
    assert_eq!(read_all(&event.lookup("dev").unwrap()), b"13:64\n");
    assert_eq!(
        read_all(&event.lookup("uevent").unwrap()),
        b"MAJOR=13\nMINOR=64\nDEVNAME=input/event0\nNAME=\"Kavrion input\"\n"
    );
    assert_eq!(
        read_all(&event.lookup("subsystem").unwrap()),
        b"/sys/class/input"
    );
    assert_eq!(read_all(&event.lookup("name").unwrap()), b"Kavrion input\n");
    assert_eq!(
        read_all(&event.lookup("phys").unwrap()),
        b"virtio-input/0\n"
    );
    assert_eq!(read_all(&event.lookup("properties").unwrap()), b"0\n");
    let capabilities = event.lookup("capabilities").unwrap();
    assert_eq!(capabilities.file_type(), FileType::Dir);
    assert_eq!(read_all(&capabilities.lookup("ev").unwrap()), b"20013\n");
    assert_eq!(read_all(&capabilities.lookup("rel").unwrap()), b"0\n");
    assert_eq!(read_all(&capabilities.lookup("abs").unwrap()), b"0\n");
    assert_eq!(
        read_all(&capabilities.lookup("key").unwrap()),
        b"0 0 0 0 0 0 0 0 0 0 ffffffffffffffff fffffffffffffffe\n"
    );
    let id = event.lookup("id").unwrap();
    assert_eq!(id.file_type(), FileType::Dir);
    assert_eq!(read_all(&id.lookup("bustype").unwrap()), b"0006\n");
    assert_eq!(read_all(&id.lookup("vendor").unwrap()), b"0627\n");
    assert_eq!(read_all(&id.lookup("product").unwrap()), b"0001\n");
    assert_eq!(read_all(&id.lookup("version").unwrap()), b"0001\n");

    let pointer = lookup(&root, "devices/virtual/input/event1");
    assert_eq!(read_all(&pointer.lookup("dev").unwrap()), b"13:65\n");
    assert_eq!(
        read_all(&pointer.lookup("uevent").unwrap()),
        b"MAJOR=13\nMINOR=65\nDEVNAME=input/event1\nNAME=\"Kavrion pointer\"\n"
    );
    let pointer_caps = pointer.lookup("capabilities").unwrap();
    assert_eq!(read_all(&pointer_caps.lookup("ev").unwrap()), b"7\n");
    assert_eq!(read_all(&pointer_caps.lookup("rel").unwrap()), b"103\n");
    assert_eq!(
        read_all(&pointer_caps.lookup("key").unwrap()),
        b"0 0 0 0 0 0 0 1f0000 0 0 0 0\n"
    );

    let virtual_input = lookup(&root, "devices/virtual/input");
    assert_eq!(virtual_input.ino(), Ino::new(Class::Input.devices_ino()));
    expect_names(
        &virtual_input,
        &[".", "..", "event0", "event1", "subsystem", "uevent"],
    );
    let mirror = virtual_input.lookup("event0").unwrap();
    assert_eq!(mirror.ino(), event.ino());
    assert_eq!(
        read_all(&mirror.lookup("dev").unwrap()),
        read_all(&event.lookup("dev").unwrap())
    );
    let pointer_mirror = virtual_input.lookup("event1").unwrap();
    assert_eq!(pointer_mirror.ino(), pointer.ino());
}

#[test]
fn drm_devices_expose_a_virtio_parent_device_for_libdrm() {
    let root = mounted();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/sys", &SysFs::new(), "sysfs", MountFlags::empty())
        .unwrap();

    for (numbers, name) in [("226:0", "card0"), ("226:128", "renderD128")] {
        let canonical = lookup(&root, &format!("devices/virtual/drm/{name}"));
        expect_names(
            &canonical,
            &[".", "..", "dev", "uevent", "subsystem", "device"],
        );

        let parent = canonical.lookup("device").unwrap();
        assert_eq!(parent.file_type(), FileType::Dir);
        expect_names(
            &parent,
            &[
                ".",
                "..",
                "subsystem",
                "uevent",
                "vendor",
                "device",
                "revision",
                "subsystem_vendor",
                "subsystem_device",
                "drm",
            ],
        );

        let drm_dir = parent.lookup("drm").unwrap();
        assert_eq!(drm_dir.file_type(), FileType::Dir);
        expect_names(&drm_dir, &[".", ".."]);

        let subsystem = parent.lookup("subsystem").unwrap();
        assert_eq!(subsystem.file_type(), FileType::Symlink);
        assert_eq!(subsystem.mode(), Mode::new(LINK_MODE));
        assert_eq!(read_all(&subsystem), b"../../../../../bus/virtio");

        let uevent = parent.lookup("uevent").unwrap();
        assert_eq!(uevent.mode(), Mode::new(ATTR_MODE));
        assert_eq!(read_all(&uevent), b"PCI_SLOT_NAME=0000:00:01.0\n");

        for (attr, value) in [
            ("vendor", b"0x1af4\n".as_slice()),
            ("device", b"0x1050\n".as_slice()),
            ("revision", b"0x01\n".as_slice()),
            ("subsystem_vendor", b"0x1af4\n".as_slice()),
            ("subsystem_device", b"0x0001\n".as_slice()),
        ] {
            let node = parent.lookup(attr).unwrap();
            assert_eq!(node.mode(), Mode::new(ATTR_MODE), "{name} device/{attr}");
            assert_eq!(read_all(&node), value, "{name} device/{attr}");
        }

        // The /sys/dev/char and /sys/class views resolve to the same parent.
        let dev_path = format!("/sys/dev/char/{numbers}/device");
        let char_link = vfs
            .resolve_nofollow(&format!("/sys/dev/char/{numbers}/device/subsystem"))
            .unwrap();
        assert_eq!(char_link.file_type(), FileType::Symlink);
        assert_eq!(read_all(&char_link), b"../../../../../bus/virtio");

        let subsystem_path = format!("{dev_path}/subsystem");
        let target = vfs.resolve(&subsystem_path).unwrap();
        assert_eq!(target.ino(), Ino::new(BUS_VIRTIO_INO));
        assert_eq!(target.file_type(), FileType::Dir);

        let drm_path = format!("{dev_path}/drm");
        let drm_dir = vfs.resolve(&drm_path).unwrap();
        assert_eq!(drm_dir.file_type(), FileType::Dir);

        let uevent_path = format!("{dev_path}/uevent");
        vfs.open(&uevent_path, OpenFlags::RDONLY)
            .expect("open DRM parent uevent");
        let uevent = vfs.resolve(&uevent_path).unwrap();
        let uevent_bytes = read_all(&uevent);
        assert!(
            uevent_bytes
                .windows(b"PCI_SLOT_NAME=0000:00:01.0".len())
                .any(|window| window == b"PCI_SLOT_NAME=0000:00:01.0")
        );

        assert_eq!(
            vfs.resolve(&dev_path).unwrap().ino(),
            parent.ino(),
            "/sys/dev/char/{numbers}/device must reach the canonical parent"
        );
        assert_eq!(
            vfs.resolve(&format!("/sys/class/drm/{name}/device"))
                .unwrap()
                .ino(),
            parent.ino(),
            "/sys/class/drm/{name}/device must reach the same parent"
        );
        assert_eq!(
            read_all(
                &vfs.resolve(&format!("/sys/class/drm/{name}/device/vendor"))
                    .unwrap()
            ),
            b"0x1af4\n"
        );
        assert_eq!(
            read_all(
                &vfs.resolve(&format!("/sys/dev/char/{numbers}/device/device"))
                    .unwrap()
            ),
            b"0x1050\n"
        );
    }

    // Other virtual devices keep the base attributes and no parent `device`.
    let serial = lookup(&root, "devices/virtual/tty/ttyS0");
    assert_eq!(serial.lookup("device").err(), Some(KernelError::NotFound));
    let net = lookup(&root, "devices/virtual/net/eth0");
    assert_eq!(net.lookup("device").err(), Some(KernelError::NotFound));
}

#[test]
fn unknown_paths_are_not_found() {
    let root = mounted();
    assert_eq!(
        lookup(&root, "devices/virtual/net/eth0/uevent")
            .lookup("x")
            .err(),
        Some(KernelError::Abi(Errno::ENOTDIR))
    );
    assert_eq!(
        lookup(&root, "class/net/eth0").lookup("uevent").err(),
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
    let dev = lookup(&root, "devices/virtual/block/vda/dev");
    assert_eq!(
        dev.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(dev.truncate(0).err(), Some(KernelError::Abi(Errno::EROFS)));
    let subsystem = lookup(&root, "devices/virtual/tty/ttyS0/subsystem");
    assert_eq!(
        subsystem.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        subsystem.truncate(0).err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    let net_uevent = lookup(&root, "devices/virtual/net/eth0/uevent");
    assert_eq!(
        net_uevent.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::EINVAL))
    );
    let class_link = lookup(&root, "class/tty/ttyS0");
    assert_eq!(
        class_link.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    assert_eq!(
        class_link.truncate(0).err(),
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
    let mut inos = BTreeMap::new();
    assert!(
        inos.insert(root.ino().get(), String::from("/sys"))
            .is_none(),
        "root inode duplicated"
    );
    walk(&root, "/sys", &mut inos);

    assert_eq!(
        inos.get(&DEV_CHAR_INO).map(String::as_str),
        Some("/sys/dev/char")
    );
    assert_eq!(
        inos.get(&DEV_BLOCK_INO).map(String::as_str),
        Some("/sys/dev/block")
    );
    assert_eq!(inos.get(&ROOT_INO).map(String::as_str), Some("/sys"));
    assert_eq!(
        inos.get(&Class::Tty.class_ino()).map(String::as_str),
        Some("/sys/class/tty")
    );
    assert_eq!(
        inos.get(&Class::Tty.devices_ino()).map(String::as_str),
        Some("/sys/devices/virtual/tty")
    );

    for (class, name) in [
        (Class::Tty, "tty0"),
        (Class::Tty, "ttyS0"),
        (Class::Block, "vda"),
        (Class::Net, "eth0"),
        (Class::Input, "event0"),
        (Class::Tpm, "tpm0"),
        (Class::Drm, "card0"),
        (Class::Drm, "renderD128"),
    ] {
        let class_device = lookup(&root, &format!("class/{}/{name}", class.name()));
        let virtual_device = lookup(&root, &format!("devices/virtual/{}/{name}", class.name()));
        assert_eq!(class_device.file_type(), FileType::Symlink);
        assert_eq!(virtual_device.file_type(), FileType::Dir);
        assert_eq!(
            virtual_device.ino(),
            lookup(&root, &format!("devices/virtual/{}/{name}", class.name())).ino(),
            "inos must be stable across lookups"
        );
        assert_eq!(
            read_all(&class_device),
            format!("../../devices/virtual/{}/{name}", class.name()).as_bytes()
        );
        for entry in virtual_device.readdir().unwrap() {
            if entry.name == "." || entry.name == ".." {
                continue;
            }
            let child = virtual_device.lookup(&entry.name).unwrap();
            assert_eq!(child.ino(), entry.ino);
            assert!(
                inos.contains_key(&entry.ino.get()),
                "missing walked inode for {}/{name}/{}",
                class.name(),
                entry.name
            );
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
    assert_eq!(read_all(&net), b"INTERFACE=eth0\nIFINDEX=2\n");
    let input = vfs
        .resolve("/sys/devices/virtual/input/event0/dev")
        .unwrap();
    assert_eq!(read_all(&input), b"13:64\n");
    let capabilities = vfs
        .resolve("/sys/devices/virtual/input/event0/capabilities/ev")
        .unwrap();
    assert_eq!(read_all(&capabilities), b"20013\n");
    let bustype = vfs
        .resolve("/sys/devices/virtual/input/event1/id/bustype")
        .unwrap();
    assert_eq!(read_all(&bustype), b"0006\n");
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

    let class_serial = vfs.resolve("/sys/class/tty/ttyS0").unwrap();
    assert_eq!(class_serial.ino(), canonical.ino());
    let class_link = vfs.resolve_nofollow("/sys/class/tty/ttyS0").unwrap();
    assert_eq!(class_link.file_type(), FileType::Symlink);
    assert_eq!(read_all(&class_link), b"../../devices/virtual/tty/ttyS0");
}

#[test]
fn vfs_writes_uevent_on_a_read_write_mount() {
    let _guard = TEST_LOCK.lock().expect("uevent test lock");
    let mut vfs = Vfs::new();
    vfs.mount_fs("/sys", &SysFs::new(), "sysfs", MountFlags::empty())
        .unwrap();
    let uevent = vfs
        .resolve("/sys/devices/virtual/tty/ttyS0/uevent")
        .unwrap();
    let _file = vfs
        .open("/sys/devices/virtual/tty/ttyS0/uevent", OpenFlags::WRONLY)
        .expect("open uevent for write");
    let written = uevent.write(0, b"change\n").expect("uevent write");
    assert_eq!(written, 7);
    assert_eq!(read_all(&uevent), b"MAJOR=4\nMINOR=64\nDEVNAME=ttyS0\n");
    assert!(uevent.truncate(0).is_ok());

    let mut vfs_ro = Vfs::new();
    vfs_ro
        .mount_fs("/sys", &SysFs::new(), "sysfs", MountFlags::RDONLY)
        .unwrap();
    assert_eq!(
        vfs_ro
            .open("/sys/devices/virtual/tty/ttyS0/uevent", OpenFlags::WRONLY)
            .err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
}
