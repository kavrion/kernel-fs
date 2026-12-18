//! Host tests tying the uevent replay inventory to the sysfs tree.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use std::sync::Mutex;

use kernel_abi::Errno;
use kernel_core::KernelError;

use super::uevent::{TEST_LOCK, Uevent, UeventAction};
use super::*;
use crate::vfs::{FileType, Vfs};

/// TTY nodes replayed by `kernel/src/net/uevent.rs`, with their devfs numbers.
const REPLAY_TTYS: [(&str, u32, u32); 6] = [
    ("console", 5, 1),
    ("ptmx", 5, 2),
    ("tty", 5, 0),
    ("tty0", 4, 0),
    ("tty1", 4, 1),
    ("ttyS0", 4, 64),
];

fn mounted_vfs(flags: MountFlags) -> Vfs {
    let mut vfs = Vfs::new();
    vfs.mount_fs("/sys", &SysFs::new(), "sysfs", flags)
        .expect("sysfs mount");
    vfs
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

#[derive(Debug, PartialEq, Eq)]
struct Captured {
    action: UeventAction,
    devpath: String,
    subsystem: String,
    devname: String,
    major: Option<u32>,
    minor: Option<u32>,
    uuid: Option<String>,
}

static EVENTS: Mutex<Vec<Captured>> = Mutex::new(Vec::new());

fn capture(event: &Uevent<'_>) {
    EVENTS.lock().expect("events lock").push(Captured {
        action: event.action,
        devpath: event.devpath.to_string(),
        subsystem: event.subsystem.to_string(),
        devname: event.devname.to_string(),
        major: event.major,
        minor: event.minor,
        uuid: event.uuid.map(String::from),
    });
}

#[test]
fn replay_tty_devpaths_match_canonical_sysfs_nodes() {
    let vfs = mounted_vfs(MountFlags::empty());
    for (name, major, minor) in REPLAY_TTYS {
        let devpath = format!("/devices/virtual/tty/{name}");
        let canonical = format!("/sys{devpath}");
        let device = vfs.resolve(&canonical).expect("canonical device");

        assert_eq!(
            read_all(&device.lookup("dev").expect("dev")),
            format!("{major}:{minor}\n").into_bytes()
        );
        assert_eq!(
            read_all(&device.lookup("uevent").expect("uevent")),
            format!("MAJOR={major}\nMINOR={minor}\nDEVNAME={name}\n").into_bytes()
        );
        let subsystem = device.lookup("subsystem").expect("subsystem");
        assert_eq!(subsystem.file_type(), FileType::Symlink);
        assert_eq!(read_all(&subsystem), b"/sys/class/tty");

        if name == "tty0" {
            assert_eq!(
                read_all(&device.lookup("active").expect("tty0 active")),
                b"tty1\n"
            );
        } else {
            assert_eq!(
                device.lookup("active").err(),
                Some(KernelError::NotFound),
                "{name} must not expose active"
            );
        }

        let class_path = format!("/sys/class/tty/{name}");
        let class_link = vfs.resolve_nofollow(&class_path).expect("class link");
        assert_eq!(class_link.file_type(), FileType::Symlink);
        assert_eq!(
            read_all(&class_link),
            format!("../../devices/virtual/tty/{name}").into_bytes()
        );
        assert_eq!(
            vfs.resolve(&class_path).expect("class target").ino(),
            device.ino()
        );

        let dev_link = vfs
            .resolve(&format!("/sys/dev/char/{major}:{minor}"))
            .expect("char link");
        assert_eq!(dev_link.ino(), device.ino());
    }
}

#[test]
fn tty_s0_class_uevent_write_emits_canonical_replay_event() {
    let _guard = TEST_LOCK.lock().expect("uevent test lock");
    clear_uevent_hook();
    EVENTS.lock().expect("events lock").clear();

    let vfs = mounted_vfs(MountFlags::empty());
    let uevent = vfs
        .resolve("/sys/class/tty/ttyS0/uevent")
        .expect("class uevent resolves");
    let uuid = "01234567-89ab-cdef-0123-456789abcdef";
    let text = format!("add {uuid}\n");
    set_uevent_hook(capture);
    assert_eq!(
        uevent.write(0, text.as_bytes()).expect("uevent write"),
        text.len()
    );
    clear_uevent_hook();

    let events = EVENTS.lock().expect("events lock");
    assert_eq!(
        events.as_slice(),
        [Captured {
            action: UeventAction::Add,
            devpath: String::from("/devices/virtual/tty/ttyS0"),
            subsystem: String::from("tty"),
            devname: String::from("ttyS0"),
            major: Some(4),
            minor: Some(64),
            uuid: Some(String::from(uuid)),
        }]
    );
    drop(events);

    let serial = vfs
        .resolve("/sys/devices/virtual/tty/ttyS0")
        .expect("ttyS0");
    assert_eq!(serial.lookup("device").err(), Some(KernelError::NotFound));
    assert_eq!(serial.lookup("driver").err(), Some(KernelError::NotFound));
    assert!(
        vfs.open(
            "/sys/class/tty/ttyS0/uevent",
            kernel_abi::flags::OpenFlags::WRONLY
        )
        .is_ok()
    );
    let dev = vfs.resolve("/sys/class/tty/ttyS0/dev").expect("dev");
    assert_eq!(
        dev.write(0, b"x").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
}
