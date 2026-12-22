//! Host tests for the dynamic net class attributes and hook.

use alloc::string::String;
use alloc::vec::Vec;

use kernel_core::KernelError;

use super::net::*;
use super::*;
use crate::vfs::{FileType, InodeRef, Vfs};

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

fn live_devices() -> Vec<NetDeviceInfo> {
    let mut lo = NetDeviceInfo::new("lo", 1, 772, "00:00:00:00:00:00");
    lo.flags = 0x49;
    lo.mtu = 65536;
    lo.operstate = String::from("unknown");
    lo.carrier = 1;
    let mut eth0 = NetDeviceInfo::new("eth0", 2, 1, "52:54:00:12:34:56");
    eth0.flags = 0x1043;
    eth0.mtu = 1500;
    eth0.operstate = String::from("up");
    eth0.carrier = 1;
    eth0.speed = Some(10000);
    eth0.dev_id = 3;
    alloc::vec![lo, eth0]
}

fn no_devices() -> Vec<NetDeviceInfo> {
    Vec::new()
}

fn live() -> Vec<NetDeviceInfo> {
    live_devices()
}

#[test]
fn dynamic_net_publishes_standard_interface_attributes() {
    set_net_devices_hook(live);
    let root = mounted();
    assert_eq!(
        names(&lookup(&root, "class/net")),
        [".", "..", "eth0", "lo"]
    );
    let eth0 = lookup(&root, "devices/virtual/net/eth0");
    assert_eq!(eth0.file_type(), FileType::Dir);
    assert_eq!(read_all(&eth0.lookup("ifindex").unwrap()), b"2\n");
    assert_eq!(read_all(&eth0.lookup("iflink").unwrap()), b"2\n");
    assert_eq!(read_all(&eth0.lookup("type").unwrap()), b"1\n");
    assert_eq!(read_all(&eth0.lookup("addr_len").unwrap()), b"6\n");
    assert_eq!(read_all(&eth0.lookup("addr_assign_type").unwrap()), b"0\n");
    assert_eq!(read_all(&eth0.lookup("dev_id").unwrap()), b"3\n");
    assert_eq!(read_all(&eth0.lookup("flags").unwrap()), b"0x1043\n");
    assert_eq!(read_all(&eth0.lookup("mtu").unwrap()), b"1500\n");
    assert_eq!(
        read_all(&eth0.lookup("address").unwrap()),
        b"52:54:00:12:34:56\n"
    );
    assert_eq!(read_all(&eth0.lookup("operstate").unwrap()), b"up\n");
    assert_eq!(read_all(&eth0.lookup("carrier").unwrap()), b"1\n");
    assert_eq!(read_all(&eth0.lookup("speed").unwrap()), b"10000\n");
    assert_eq!(
        read_all(&eth0.lookup("uevent").unwrap()),
        b"INTERFACE=eth0\nIFINDEX=2\n"
    );
    assert_eq!(eth0.lookup("dev").err(), Some(KernelError::NotFound));

    let lo = lookup(&root, "devices/virtual/net/lo");
    assert_eq!(read_all(&lo.lookup("type").unwrap()), b"772\n");
    assert_eq!(read_all(&lo.lookup("flags").unwrap()), b"0x49\n");
    assert_eq!(read_all(&lo.lookup("mtu").unwrap()), b"65536\n");
    assert_eq!(read_all(&lo.lookup("operstate").unwrap()), b"unknown\n");
    assert_eq!(read_all(&lo.lookup("carrier").unwrap()), b"1\n");
    assert_eq!(lo.lookup("speed").err(), Some(KernelError::NotFound));

    let mut vfs = Vfs::new();
    vfs.mount_fs("/sys", &SysFs::new(), "sysfs", MountFlags::empty())
        .unwrap();
    assert_eq!(
        read_all(&vfs.resolve("/sys/class/net/eth0/mtu").unwrap()),
        b"1500\n"
    );
    assert_eq!(
        read_all(&vfs.resolve("/sys/class/net/lo/ifindex").unwrap()),
        b"1\n"
    );
    clear_net_devices_hook();
}

#[test]
fn empty_net_hook_removes_interfaces_and_clear_restores_lab_entries() {
    set_net_devices_hook(no_devices);
    let root = mounted();
    assert_eq!(names(&lookup(&root, "class/net")), [".", ".."]);
    assert_eq!(names(&lookup(&root, "devices/virtual/net")), [".", ".."]);
    assert_eq!(
        lookup(&root, "devices/virtual/net").lookup("eth0").err(),
        Some(KernelError::NotFound)
    );
    assert_eq!(
        lookup(&root, "class/net").lookup("eth0").err(),
        Some(KernelError::NotFound)
    );

    clear_net_devices_hook();
    assert_eq!(
        names(&lookup(&root, "class/net")),
        [".", "..", "eth0", "lo"]
    );
    let eth0 = lookup(&root, "devices/virtual/net/eth0");
    assert_eq!(read_all(&eth0.lookup("ifindex").unwrap()), b"2\n");
    assert_eq!(read_all(&eth0.lookup("iflink").unwrap()), b"2\n");
    assert_eq!(read_all(&eth0.lookup("flags").unwrap()), b"0x43\n");
    assert_eq!(read_all(&eth0.lookup("speed").unwrap()), b"10000\n");
    assert_eq!(read_all(&eth0.lookup("operstate").unwrap()), b"up\n");
    let lo = lookup(&root, "devices/virtual/net/lo");
    assert_eq!(lo.lookup("speed").err(), Some(KernelError::NotFound));
}

#[test]
fn net_device_slots_leave_room_for_all_attributes() {
    let root = mounted();
    let mut seen = alloc::collections::BTreeSet::new();
    for path in [
        "devices/virtual/net/eth0",
        "devices/virtual/net/eth0/uevent",
        "devices/virtual/net/eth0/speed",
        "devices/virtual/net/lo",
        "devices/virtual/net/lo/carrier",
        "devices/virtual/input/event0",
        "devices/virtual/input/event1/properties",
        "devices/virtual/drm/card0",
    ] {
        let ino = lookup(&root, path).ino().get();
        assert!(seen.insert(ino), "inode {ino} reused by {path}");
    }
    assert_eq!(
        lookup(&root, "devices/virtual/net/eth0")
            .lookup("dev")
            .err(),
        Some(KernelError::NotFound)
    );
}
