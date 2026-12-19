//! Writable `uevent` attributes and the synthetic event hook.
//!
//! Writing to `/sys/.../uevent` validates the action the same way Linux
//! `kobject_synth_uevent()` does: one of `add`, `remove`, `change`, `move`,
//! `online`, `offline`, `bind` or `unbind`, optionally followed by a UUID and
//! space-separated `KEY=VALUE` arguments. A single trailing newline or NUL is
//! ignored; embedded NULs and control characters are rejected.
//!
//! The driver cannot depend on `kernel-net`, so it exposes
//! [`set_uevent_hook`]. The kernel registers a function that formats and
//! broadcasts the event through `NETLINK_KOBJECT_UEVENT` (normally from
//! `kernel/src/net/uevent.rs`). Without a hook the write still succeeds and
//! emits nothing; coldplug keeps working through the existing inventory replay
//! when a socket binds the kernel group.

use core::str;

use kernel_abi::Errno;
use kernel_core::sync::SpinLock;
use kernel_core::{KernelError, KernelResult};

/// Action encoded in a synthetic uevent write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UeventAction {
    Add,
    Remove,
    Change,
    Move,
    Online,
    Offline,
    Bind,
    Unbind,
}

impl UeventAction {
    /// Every action accepted by the `uevent` store path.
    pub const ALL: [Self; 8] = [
        Self::Add,
        Self::Remove,
        Self::Change,
        Self::Move,
        Self::Online,
        Self::Offline,
        Self::Bind,
        Self::Unbind,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
            Self::Change => "change",
            Self::Move => "move",
            Self::Online => "online",
            Self::Offline => "offline",
            Self::Bind => "bind",
            Self::Unbind => "unbind",
        }
    }

    /// Parse an exact lowercase action name.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.as_str() == text)
    }
}

/// One validated uevent re-emission request handed to the kernel hook.
///
/// `devpath` is relative to `/sys`, matching Linux `DEVPATH`, for example
/// `/devices/virtual/tty/ttyS0`. `devname` is the value used for `DEVNAME`
/// (`ttyS0`, `input/event0`, ...). Network interfaces have no `major`/`minor`
/// but carry their `IFINDEX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uevent<'a> {
    pub action: UeventAction,
    pub devpath: &'a str,
    pub subsystem: &'a str,
    pub devname: &'a str,
    pub major: Option<u32>,
    pub minor: Option<u32>,
    pub ifindex: Option<u32>,
    pub uuid: Option<&'a str>,
}

/// Callback invoked synchronously after a valid write to a `uevent` attribute.
///
/// The hook is a plain function pointer so the kernel registers it once at
/// boot (for example `kernel_fs::sysfs::set_uevent_hook(on_uevent)`). It must
/// not block or write back to sysfs; a netlink producer should format the
/// payload and enqueue it with `broadcast_uevent` without waiting.
pub type UeventHook = fn(&Uevent<'_>);

static UEVENT_HOOK: SpinLock<Option<UeventHook>> = SpinLock::new(None);

/// Install the kernel hook that re-emits synthetic uevents.
///
/// The kernel registers this from its netlink/uevent setup. Until then writes
/// to `uevent` remain successful and only validate the input.
pub fn set_uevent_hook(hook: UeventHook) {
    *UEVENT_HOOK.lock() = Some(hook);
}

/// Remove the kernel hook (used by host tests).
pub fn clear_uevent_hook() {
    *UEVENT_HOOK.lock() = None;
}

pub(super) fn emit(event: &Uevent<'_>) {
    let hook = *UEVENT_HOOK.lock();
    if let Some(hook) = hook {
        hook(event);
    }
}

/// Parsed contents of one `uevent` write.
pub(super) struct ParsedWrite<'a> {
    pub(super) action: UeventAction,
    pub(super) uuid: Option<&'a str>,
}

fn invalid() -> KernelError {
    KernelError::Abi(Errno::EINVAL)
}

/// Validate the bytes written to a `uevent` attribute.
pub(super) fn parse(data: &[u8]) -> KernelResult<ParsedWrite<'_>> {
    let end = if matches!(data.last(), Some(b'\n' | b'\0')) {
        data.len().saturating_sub(1)
    } else {
        data.len()
    };
    let bytes = &data[..end];
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(invalid());
    }
    let text = str::from_utf8(bytes).map_err(|_| invalid())?;
    if text.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return Err(invalid());
    }
    let (action_text, args) = match text.split_once(' ') {
        Some((action, args)) => (action, Some(args)),
        None => (text, None),
    };
    let action = UeventAction::parse(action_text).ok_or_else(invalid)?;
    let uuid = match args {
        Some(args) => Some(parse_args(args)?),
        None => None,
    };
    Ok(ParsedWrite { action, uuid })
}

/// Parse `<uuid>` followed by optional `KEY=VALUE` synthetic arguments.
fn parse_args(args: &str) -> KernelResult<&str> {
    let mut tokens = args.split(' ');
    let uuid = tokens
        .next()
        .filter(|token| is_uuid(token))
        .ok_or_else(invalid)?;
    for token in tokens {
        let Some((key, value)) = token.split_once('=') else {
            return Err(invalid());
        };
        if key.is_empty()
            || value.is_empty()
            || !key.bytes().all(is_argument_byte)
            || !value.bytes().all(is_argument_byte)
        {
            return Err(invalid());
        }
    }
    Ok(uuid)
}

fn is_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(index, byte)| {
        if matches!(index, 8 | 13 | 18 | 23) {
            *byte == b'-'
        } else {
            byte.is_ascii_hexdigit()
        }
    })
}

fn is_argument_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':')
}

#[cfg(test)]
pub(super) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;
    use std::sync::Mutex;

    use kernel_abi::Errno;
    use kernel_core::KernelError;

    use super::*;
    use crate::mount::MountFlags;
    use crate::sysfs::SysFs;
    use crate::vfs::{FileSystem, InodeRef};

    const TTYS0_UUID: &str = "01234567-89ab-cdef-0123-456789abcdef";

    #[derive(Debug, PartialEq, Eq)]
    struct Captured {
        action: UeventAction,
        devpath: String,
        subsystem: String,
        devname: String,
        major: Option<u32>,
        minor: Option<u32>,
        ifindex: Option<u32>,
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
            ifindex: event.ifindex,
            uuid: event.uuid.map(String::from),
        });
    }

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

    #[test]
    fn parser_accepts_actions_uuids_and_arguments() {
        let parsed = parse(b"add\n").expect("add");
        assert_eq!(parsed.action, UeventAction::Add);
        assert_eq!(parsed.uuid, None);

        let parsed = parse(b"change").expect("change");
        assert_eq!(parsed.action, UeventAction::Change);

        let text = format!("add {TTYS0_UUID}\n");
        let parsed = parse(text.as_bytes()).expect("add with uuid");
        assert_eq!(parsed.action, UeventAction::Add);
        assert_eq!(parsed.uuid, Some(TTYS0_UUID));

        let text = format!("change {TTYS0_UUID} SYNTH_ARG_X=1");
        let parsed = parse(text.as_bytes()).expect("change with args");
        assert_eq!(parsed.action, UeventAction::Change);
        assert_eq!(parsed.uuid, Some(TTYS0_UUID));

        for action in UeventAction::ALL {
            assert_eq!(UeventAction::parse(action.as_str()), Some(action));
            let parsed = parse(action.as_str().as_bytes()).expect("action");
            assert_eq!(parsed.action, action);
        }
    }

    #[test]
    fn parser_rejects_malformed_writes() {
        for input in [
            b"".as_slice(),
            b"\n",
            b"bogus",
            b"ADD",
            b"add two newlines\n\n",
            b"add\0extra",
            b"add\nkey=value",
            b"add ",
            b"add 01234567-89ab-cdef-0123-456789abcdef extra",
            b"add 01234567-89ab-cdef-0123-456789abcde",
            b"add 01234567-89ab-cdef-0123-456789abcdeZ",
            b"add 01234567-89ab-cdef-0123-456789abcdef bad",
            b"add 01234567-89ab-cdef-0123-456789abcdef KEY=",
            b"change\t1",
        ] {
            assert_eq!(parse(input).err(), Some(invalid()), "input {input:?}");
        }
    }

    #[test]
    fn uevent_write_validates_and_emits_through_the_hook() {
        let _guard = TEST_LOCK.lock().expect("uevent test lock");
        clear_uevent_hook();
        EVENTS.lock().expect("events lock").clear();

        let root = mounted();
        let uevent = lookup(&root, "devices/virtual/tty/ttyS0/uevent");
        assert_eq!(uevent.mode().get() & 0o777, 0o644);
        let before = read_all(&uevent);

        set_uevent_hook(capture);
        let text = format!("change {TTYS0_UUID}\n");
        assert_eq!(
            uevent.write(0, text.as_bytes()).expect("uevent write"),
            text.len()
        );
        assert_eq!(read_all(&uevent), before, "uevent payload is read-only");

        let events = EVENTS.lock().expect("events lock");
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            Captured {
                action: UeventAction::Change,
                devpath: String::from("/devices/virtual/tty/ttyS0"),
                subsystem: String::from("tty"),
                devname: String::from("ttyS0"),
                major: Some(4),
                minor: Some(64),
                ifindex: None,
                uuid: Some(String::from(TTYS0_UUID)),
            }
        );
        drop(events);

        let events_before = EVENTS.lock().expect("events lock").len();
        assert_eq!(uevent.write(0, b"remove").expect("remove write"), 6);
        let events = EVENTS.lock().expect("events lock");
        assert_eq!(events.len(), events_before + 1);
        assert_eq!(events.last().expect("event").action, UeventAction::Remove);
        assert_eq!(events.last().expect("event").uuid, None);
        drop(events);

        let count = EVENTS.lock().expect("events lock").len();
        assert_eq!(
            uevent.write(0, b"bogus").err(),
            Some(KernelError::Abi(Errno::EINVAL))
        );
        assert_eq!(
            uevent.write(0, b"").err(),
            Some(KernelError::Abi(Errno::EINVAL))
        );
        assert_eq!(
            EVENTS.lock().expect("events lock").len(),
            count,
            "invalid writes must not emit"
        );

        assert!(uevent.truncate(0).is_ok());
        clear_uevent_hook();
        assert!(uevent.write(0, b"add\n").is_ok());
        assert_eq!(
            EVENTS.lock().expect("events lock").len(),
            count,
            "no hook means no emission"
        );
    }

    #[test]
    fn other_uevent_nodes_are_writable_too() {
        let _guard = TEST_LOCK.lock().expect("uevent test lock");
        let root = mounted();
        for (path, action, devpath, subsystem, devname, major, minor, ifindex) in [
            (
                "devices/virtual/net/eth0/uevent",
                "change",
                "/devices/virtual/net/eth0",
                "net",
                "eth0",
                None,
                None,
                Some(2),
            ),
            (
                "devices/virtual/block/vda/uevent",
                "add",
                "/devices/virtual/block/vda",
                "block",
                "vda",
                Some(253),
                Some(1),
                None,
            ),
            (
                "devices/virtual/input/event0/uevent",
                "add",
                "/devices/virtual/input/event0",
                "input",
                "input/event0",
                Some(13),
                Some(64),
                None,
            ),
            (
                "devices/virtual/input/event1/uevent",
                "add",
                "/devices/virtual/input/event1",
                "input",
                "input/event1",
                Some(13),
                Some(65),
                None,
            ),
        ] {
            let node = lookup(&root, path);
            set_uevent_hook(capture);
            EVENTS.lock().expect("events lock").clear();
            assert_eq!(
                node.write(0, action.as_bytes()).expect("write"),
                action.len()
            );
            let events = EVENTS.lock().expect("events lock");
            assert_eq!(events.len(), 1);
            let event = &events[0];
            assert_eq!(event.action, UeventAction::parse(action).expect("action"));
            assert_eq!(event.devpath, devpath);
            assert_eq!(event.subsystem, subsystem);
            assert_eq!(event.devname, devname);
            assert_eq!(event.major, major);
            assert_eq!(event.minor, minor);
            assert_eq!(event.ifindex, ifindex);
            drop(events);
            clear_uevent_hook();
        }
    }
}
