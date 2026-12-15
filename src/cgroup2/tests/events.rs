//! Host tests for `cgroup.events` coherence and the event notification hook.

use alloc::string::String;
use alloc::vec::Vec;
use std::cell::RefCell;

use kernel_abi::Errno;
use kernel_abi::types::Mode;
use kernel_core::KernelError;

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Captured {
    path: String,
    ino: u64,
    kind: CgroupEventKind,
}

thread_local! {
    static CAPTURED: RefCell<Vec<Captured>> = const { RefCell::new(Vec::new()) };
    static OBSERVE_CHILD_EVENTS: RefCell<Option<InodeRef>> = RefCell::new(None);
    static OBSERVE_PARENT: RefCell<Option<InodeRef>> = RefCell::new(None);
    static OBSERVE_CHILD_SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static OBSERVE_PARENT_SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static OBSERVE_LOOKUP_MISSING: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
}

fn capture(event: &CgroupEvent<'_>) {
    CAPTURED.with(|events| {
        events.borrow_mut().push(Captured {
            path: String::from(event.path),
            ino: event.ino,
            kind: event.kind,
        });
    });
}

fn take_events() -> Vec<Captured> {
    CAPTURED.with(|events| core::mem::take(&mut *events.borrow_mut()))
}

fn observe(event: &CgroupEvent<'_>) {
    capture(event);
    let child = OBSERVE_CHILD_EVENTS.with(|slot| slot.borrow().clone());
    if let Some(node) = child {
        OBSERVE_CHILD_SEEN.with(|seen| seen.borrow_mut().push(read_text(&node)));
    }
    let parent = OBSERVE_PARENT.with(|slot| slot.borrow().clone());
    if let Some(node) = parent {
        let events = node.lookup("cgroup.events").expect("parent events");
        OBSERVE_PARENT_SEEN.with(|seen| seen.borrow_mut().push(read_text(&events)));
        OBSERVE_LOOKUP_MISSING.with(|seen| {
            seen.borrow_mut().push(node.lookup("app.scope").is_err());
        });
    }
}

fn attr(node: &InodeRef, name: &str) -> InodeRef {
    node.lookup(name).expect("attribute")
}

fn child(node: &InodeRef, name: &str) -> InodeRef {
    node.mkdir(name, Mode::new(0o755)).expect("mkdir")
}

fn reset_observe() {
    OBSERVE_CHILD_EVENTS.with(|slot| *slot.borrow_mut() = None);
    OBSERVE_PARENT.with(|slot| *slot.borrow_mut() = None);
    OBSERVE_CHILD_SEEN.with(|seen| seen.borrow_mut().clear());
    OBSERVE_PARENT_SEEN.with(|seen| seen.borrow_mut().clear());
    OBSERVE_LOOKUP_MISSING.with(|seen| seen.borrow_mut().clear());
}

#[test]
fn populated_and_frozen_transitions_notify_the_hook() {
    let _guard = hook_guard();
    clear_process_hooks();
    clear_event_hook();
    take_events();
    reset_observe();

    let root = mounted();
    let system = child(&root, "system.slice");
    let app = child(&system, "app.scope");
    let app_ino = app.ino().get();
    let system_ino = system.ino().get();

    set_event_hook(capture);

    // The root reports the historical populated value 2 and never changes.
    assert_eq!(
        read_text(&attr(&root, "cgroup.events")),
        "populated 2\nfrozen 0\n"
    );

    assert_eq!(write_text(&attr(&app, "cgroup.procs"), "42 42"), Ok(5));
    assert_eq!(
        take_events(),
        alloc::vec![
            Captured {
                path: String::from("/system.slice/app.scope"),
                ino: app_ino,
                kind: CgroupEventKind::Populated,
            },
            Captured {
                path: String::from("/system.slice"),
                ino: system_ino,
                kind: CgroupEventKind::Populated,
            },
        ]
    );
    assert_eq!(
        read_text(&attr(&app, "cgroup.events")),
        "populated 1\nfrozen 0\n"
    );
    assert_eq!(
        read_text(&attr(&system, "cgroup.events")),
        "populated 1\nfrozen 0\n"
    );
    assert_eq!(read_text(&attr(&app, "pids.current")), "1\n");

    // A duplicate write does not change populated and emits nothing.
    assert_eq!(write_text(&attr(&app, "cgroup.procs"), "42"), Ok(2));
    assert!(take_events().is_empty());

    // Invalid PID writes are atomic and emit nothing.
    set_process_hooks(|| 0, |pid| pid == 42);
    assert_eq!(
        write_text(&attr(&app, "cgroup.procs"), "42 99").err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(
        write_text(&attr(&app, "cgroup.threads"), "42 99").err(),
        Some(KernelError::InvalidArgument)
    );
    assert!(take_events().is_empty());
    assert_eq!(read_text(&attr(&app, "pids.current")), "1\n");
    clear_process_hooks();

    // A thread-only cgroup is populated but pids.current stays zero.
    let threaded = child(&system, "threaded.scope");
    let threaded_ino = threaded.ino().get();
    assert_eq!(write_text(&attr(&threaded, "cgroup.threads"), "11"), Ok(2));
    assert_eq!(
        take_events(),
        alloc::vec![Captured {
            path: String::from("/system.slice/threaded.scope"),
            ino: threaded_ino,
            kind: CgroupEventKind::Populated,
        }]
    );
    assert_eq!(
        read_text(&attr(&threaded, "cgroup.events")),
        "populated 1\nfrozen 0\n"
    );
    assert_eq!(read_text(&attr(&threaded, "pids.current")), "0\n");
    assert_eq!(read_text(&attr(&threaded, "pids.events")), "max 0\n");
    // Writing the same thread again is idempotent.
    assert_eq!(
        write_text(&attr(&threaded, "cgroup.threads"), "11 11"),
        Ok(5)
    );
    assert!(take_events().is_empty());

    // Frozen changes emit once per real transition.
    assert_eq!(write_text(&attr(&app, "cgroup.freeze"), "1"), Ok(1));
    assert_eq!(
        take_events(),
        alloc::vec![Captured {
            path: String::from("/system.slice/app.scope"),
            ino: app_ino,
            kind: CgroupEventKind::Frozen,
        }]
    );
    assert_eq!(
        read_text(&attr(&app, "cgroup.events")),
        "populated 1\nfrozen 1\n"
    );
    assert_eq!(write_text(&attr(&app, "cgroup.freeze"), "1"), Ok(1));
    assert!(take_events().is_empty());
    assert_eq!(
        write_text(&attr(&app, "cgroup.freeze"), "2").err(),
        Some(KernelError::InvalidArgument)
    );
    assert!(take_events().is_empty());
    assert_eq!(write_text(&attr(&app, "cgroup.freeze"), "0"), Ok(1));
    assert_eq!(
        take_events(),
        alloc::vec![Captured {
            path: String::from("/system.slice/app.scope"),
            ino: app_ino,
            kind: CgroupEventKind::Frozen,
        }]
    );

    // The root path is "/" and its directory inode is ROOT_INO.
    assert_eq!(write_text(&attr(&root, "cgroup.freeze"), "1"), Ok(1));
    assert_eq!(
        take_events(),
        alloc::vec![Captured {
            path: String::from("/"),
            ino: ROOT_INO,
            kind: CgroupEventKind::Frozen,
        }]
    );
    assert_eq!(write_text(&attr(&root, "cgroup.freeze"), "0"), Ok(1));
    take_events();

    clear_event_hook();
    assert_eq!(write_text(&attr(&app, "cgroup.freeze"), "1"), Ok(1));
    assert!(take_events().is_empty(), "no hook means no emission");
}

#[test]
fn rmdir_reports_removed_before_dropping_state_then_parent_populated() {
    let _guard = hook_guard();
    clear_process_hooks();
    clear_event_hook();
    take_events();
    reset_observe();

    let root = mounted();
    let system = child(&root, "system.slice");
    let app = child(&system, "app.scope");
    child(&app, "nested.scope");
    let app_ino = app.ino().get();
    let system_ino = system.ino().get();
    assert_eq!(write_text(&attr(&app, "cgroup.procs"), "42"), Ok(2));
    take_events();

    // A non-empty directory is rejected without emitting events.
    set_event_hook(capture);
    assert_eq!(
        system.rmdir("app.scope").err(),
        Some(KernelError::Abi(Errno::ENOTEMPTY))
    );
    assert!(take_events().is_empty());
    clear_event_hook();
    app.rmdir("nested.scope").unwrap();
    take_events();

    let child_events = attr(&app, "cgroup.events");
    reset_observe();
    OBSERVE_CHILD_EVENTS.with(|slot| *slot.borrow_mut() = Some(child_events.clone()));
    OBSERVE_PARENT.with(|slot| *slot.borrow_mut() = Some(system.clone()));
    set_event_hook(observe);

    system.rmdir("app.scope").unwrap();
    assert_eq!(
        take_events(),
        alloc::vec![
            Captured {
                path: String::from("/system.slice/app.scope"),
                ino: app_ino,
                kind: CgroupEventKind::Removed,
            },
            Captured {
                path: String::from("/system.slice"),
                ino: system_ino,
                kind: CgroupEventKind::Populated,
            },
        ]
    );
    // During the Removed callback the removed node state still exists, while
    // the parent is already detached and reports populated 0. The later
    // parent Populated callback observes the node state already dropped.
    OBSERVE_CHILD_SEEN.with(|seen| {
        assert_eq!(
            seen.borrow().as_slice(),
            [
                String::from("populated 1\nfrozen 0\n"),
                String::from("populated 0\nfrozen 0\n"),
            ]
        );
    });
    OBSERVE_PARENT_SEEN.with(|seen| {
        assert_eq!(
            seen.borrow().as_slice(),
            [
                String::from("populated 0\nfrozen 0\n"),
                String::from("populated 0\nfrozen 0\n"),
            ]
        );
    });
    OBSERVE_LOOKUP_MISSING.with(|seen| {
        assert_eq!(seen.borrow().as_slice(), [true, true]);
    });
    // After rmdir returns the node state is gone.
    assert_eq!(read_text(&child_events), "populated 0\nfrozen 0\n");
    assert_eq!(
        system.lookup("app.scope").err(),
        Some(KernelError::NotFound)
    );

    clear_event_hook();
    reset_observe();
}

#[test]
fn event_hook_can_reenter_the_hierarchy_without_deadlock() {
    let _guard = hook_guard();
    clear_event_hook();
    take_events();
    reset_observe();

    let root = mounted();
    let scope = child(&root, "scope");
    let events = attr(&scope, "cgroup.events");
    reset_observe();
    OBSERVE_PARENT.with(|slot| *slot.borrow_mut() = Some(scope.clone()));
    set_event_hook(observe);

    // The hook reads cgroup.events on the same node while the frozen event is
    // delivered; this would deadlock if the tree lock were still held.
    assert_eq!(write_text(&attr(&scope, "cgroup.freeze"), "1"), Ok(1));
    assert_eq!(read_text(&events), "populated 0\nfrozen 1\n");
    OBSERVE_PARENT_SEEN.with(|seen| {
        assert_eq!(
            seen.borrow().as_slice(),
            [String::from("populated 0\nfrozen 1\n")]
        );
    });
    // The observe hook also inspects app.scope on the scope directory.
    OBSERVE_LOOKUP_MISSING.with(|seen| {
        assert_eq!(seen.borrow().as_slice(), [true]);
    });
    clear_event_hook();
    reset_observe();
}
