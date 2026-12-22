//! Host tests for desktop-oriented sysfs surfaces: DRM connectors/EDID,
//! active VT, CPU tree and the extra device classes.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use kernel_core::KernelError;

use super::*;
use crate::vfs::{FileType, InodeRef};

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

fn names(node: &InodeRef) -> Vec<String> {
    node.readdir()
        .expect("readdir")
        .into_iter()
        .map(|entry| entry.name)
        .collect()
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

fn connectors() -> Vec<DrmConnectorInfo> {
    vec![DrmConnectorInfo {
        name: String::from("card0-Virtual-1"),
        status: String::from("connected"),
        modes: vec![String::from("1024x768"), String::from("640x480")],
        edid: vec![0xab; 128],
        enabled: true,
        dpms: String::from("On"),
    }]
}

fn active_vt() -> String {
    String::from("tty2")
}

#[test]
fn drm_connector_sysfs_publishes_status_modes_and_edid() {
    set_drm_connectors_hook(connectors);
    let root = mounted();
    let class = lookup(&root, "class/drm");
    let entries = names(&class);
    assert!(entries.contains(&String::from("card0")));
    assert!(entries.contains(&String::from("renderD128")));
    assert!(entries.contains(&String::from("card0-Virtual-1")));

    let connector = lookup(&root, "devices/virtual/drm/card0-Virtual-1");
    assert_eq!(connector.file_type(), FileType::Dir);
    let attrs = names(&connector);
    for attr in [
        "status",
        "modes",
        "edid",
        "enabled",
        "dpms",
        "uevent",
        "subsystem",
    ] {
        assert!(attrs.contains(&String::from(attr)), "missing {attr}");
    }
    assert_eq!(
        read_all(&connector.lookup("status").unwrap()),
        b"connected\n"
    );
    assert_eq!(
        read_all(&connector.lookup("modes").unwrap()),
        b"1024x768\n640x480\n"
    );
    assert_eq!(
        read_all(&connector.lookup("edid").unwrap()),
        vec![0xab; 128]
    );
    assert_eq!(
        read_all(&connector.lookup("enabled").unwrap()),
        b"enabled\n"
    );
    assert_eq!(read_all(&connector.lookup("dpms").unwrap()), b"On\n");
    assert_eq!(
        read_all(&connector.lookup("uevent").unwrap()),
        b"HOTPLUG=1\n"
    );
    assert_eq!(
        read_all(&connector.lookup("subsystem").unwrap()),
        b"/sys/class/drm"
    );
    assert_eq!(
        connector.lookup("device").err(),
        Some(KernelError::NotFound)
    );
    let link = lookup(&root, "class/drm/card0-Virtual-1");
    assert_eq!(link.file_type(), FileType::Symlink);
    assert_eq!(
        read_all(&link),
        b"../../devices/virtual/drm/card0-Virtual-1"
    );
    // The plain card node still exposes its virtio-pci parent.
    let card = lookup(&root, "devices/virtual/drm/card0");
    assert_eq!(card.lookup("device").unwrap().file_type(), FileType::Dir);
    assert_eq!(
        lookup(&root, "dev/char/226:0").file_type(),
        FileType::Symlink
    );
    clear_drm_connectors_hook();
}

#[test]
fn tty0_active_follows_the_registered_vt_hook() {
    set_vt_active_hook(active_vt);
    let root = mounted();
    assert_eq!(
        read_all(&lookup(&root, "devices/virtual/tty/tty0/active")),
        b"tty2\n"
    );
    clear_vt_active_hook();
    assert_eq!(
        read_all(&lookup(&root, "devices/virtual/tty/tty0/active")),
        b"tty1\n"
    );
}

#[test]
fn cpu_firmware_module_and_extra_classes_exist() {
    let root = mounted();
    assert_eq!(lookup(&root, "firmware").file_type(), FileType::Dir);
    assert_eq!(lookup(&root, "firmware/efi").file_type(), FileType::Dir);
    assert_eq!(lookup(&root, "module").file_type(), FileType::Dir);
    assert_eq!(lookup(&root, "bus/pci/devices").file_type(), FileType::Dir);
    assert_eq!(lookup(&root, "bus/pci/drivers").file_type(), FileType::Dir);
    assert_eq!(lookup(&root, "bus/usb/devices").file_type(), FileType::Dir);
    assert_eq!(
        read_all(&lookup(&root, "devices/system/cpu/possible")),
        b"0\n"
    );
    assert_eq!(
        read_all(&lookup(&root, "devices/system/cpu/present")),
        b"0\n"
    );
    assert_eq!(
        read_all(&lookup(&root, "devices/system/cpu/online")),
        b"0\n"
    );
    assert_eq!(
        read_all(&lookup(&root, "devices/system/cpu/cpu0/online")),
        b"1\n"
    );
    for class in [
        "sound",
        "backlight",
        "power_supply",
        "thermal",
        "hwmon",
        "leds",
        "rfkill",
    ] {
        let dir = lookup(&root, &format!("class/{class}"));
        assert_eq!(dir.file_type(), FileType::Dir, "class/{class}");
        assert_eq!(
            lookup(&root, &format!("devices/virtual/{class}")).file_type(),
            FileType::Dir
        );
    }
}
