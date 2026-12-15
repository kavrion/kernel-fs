//! Host tests for the `cpu.*` attributes, CPU accounting hooks and handles.

use alloc::string::String;
use alloc::vec::Vec;
use std::cell::RefCell;

use kernel_abi::Errno;
use kernel_abi::types::Mode;
use kernel_core::KernelError;

use crate::mount::MountFlags;
use crate::vfs::FileSystem;

use super::*;

thread_local! {
    static HOOK_CALLS: RefCell<Vec<(String, u64)>> = const { RefCell::new(Vec::new()) };
    static HOOK_PROBE: RefCell<Option<InodeRef>> = RefCell::new(None);
    static HOOK_PROBE_READS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn provider_hook(path: &str, ino: u64) -> Option<CpuTimes> {
    HOOK_CALLS.with(|calls| calls.borrow_mut().push((String::from(path), ino)));
    // Reenter the tree from the hook: this must run without the tree lock.
    let probe = HOOK_PROBE.with(|slot| slot.borrow().clone());
    if let Some(node) = probe {
        HOOK_PROBE_READS.with(|reads| reads.borrow_mut().push(read_text(&node)));
    }
    match path {
        "/scope" => Some(CpuTimes {
            usage_ns: 2_500_000,
            user_ns: 1_500_000,
            system_ns: 1_000_000,
        }),
        _ => None,
    }
}

fn attr(node: &InodeRef, name: &str) -> InodeRef {
    node.lookup(name).expect("attribute")
}

fn child(node: &InodeRef, name: &str) -> InodeRef {
    node.mkdir(name, Mode::new(0o755)).expect("mkdir")
}

fn reset_hook_state() {
    HOOK_CALLS.with(|calls| calls.borrow_mut().clear());
    HOOK_PROBE.with(|slot| *slot.borrow_mut() = None);
    HOOK_PROBE_READS.with(|reads| reads.borrow_mut().clear());
}

#[test]
fn cpu_files_have_defaults_validation_and_node_isolation() {
    let _guard = hook_guard();
    clear_cpu_stat_hook();

    let root = mounted();
    let scope = child(&root, "scope");
    let other = child(&root, "other");

    for node in [&root, &scope, &other] {
        assert_eq!(
            read_text(&attr(node, "cpu.stat")),
            "usage_usec 0\nuser_usec 0\nsystem_usec 0\n"
        );
        assert_eq!(read_text(&attr(node, "cpu.max")), "max 100000\n");
        assert_eq!(read_text(&attr(node, "cpu.weight")), "100\n");
    }

    // The cpu controller is advertised and accepted by subtree_control.
    assert_eq!(
        read_text(&attr(&root, "cgroup.controllers")),
        "cpuset cpu io memory pids\n"
    );
    let subtree = attr(&root, "cgroup.subtree_control");
    assert_eq!(write_text(&subtree, "+cpu"), Ok(4));
    assert_eq!(read_text(&subtree), "cpu\n");
    assert_eq!(write_text(&subtree, "+memory +cpu"), Ok(12));
    assert_eq!(read_text(&subtree), "cpu memory\n");
    assert_eq!(write_text(&subtree, "-cpu"), Ok(4));
    assert_eq!(read_text(&subtree), "memory\n");

    let max = attr(&scope, "cpu.max");
    assert_eq!(write_text(&max, "50000 100000"), Ok(12));
    assert_eq!(read_text(&max), "50000 100000\n");
    assert_eq!(read_text(&attr(&root, "cpu.max")), "max 100000\n");
    assert_eq!(read_text(&attr(&other, "cpu.max")), "max 100000\n");

    assert_eq!(write_text(&max, "max 50000"), Ok(9));
    assert_eq!(read_text(&max), "max 50000\n");
    // A single `max` keeps the stored period.
    assert_eq!(write_text(&max, "max"), Ok(3));
    assert_eq!(read_text(&max), "max 50000\n");
    assert_eq!(write_text(&max, "2500 1000"), Ok(9));
    assert_eq!(read_text(&max), "2500 1000\n");
    assert_eq!(write_text(&max, "max 1000000"), Ok(11));
    assert_eq!(read_text(&max), "max 1000000\n");

    assert_eq!(write_text(&max, " 5000 100000 \n"), Ok(14));
    assert_eq!(read_text(&max), "5000 100000\n");
    for invalid in [
        "",
        "max 0",
        "max 999",
        "max 1000001",
        "0 100000",
        "-1 100000",
        "100000",
        "1 2 3",
        "abc 100000",
        "100000 abc",
        "MAX 100000",
        "18446744073709551616 100000",
    ] {
        assert_eq!(
            write_text(&max, invalid).err(),
            Some(KernelError::InvalidArgument),
            "cpu.max accepted {invalid:?}"
        );
    }
    assert_eq!(read_text(&max), "5000 100000\n");

    let weight = attr(&scope, "cpu.weight");
    assert_eq!(write_text(&weight, "1"), Ok(1));
    assert_eq!(read_text(&weight), "1\n");
    assert_eq!(write_text(&weight, "10000"), Ok(5));
    assert_eq!(read_text(&weight), "10000\n");
    assert_eq!(write_text(&weight, " 250 \n"), Ok(6));
    assert_eq!(read_text(&weight), "250\n");
    assert_eq!(read_text(&attr(&root, "cpu.weight")), "100\n");
    for invalid in [
        "0",
        "10001",
        "-1",
        "1k",
        "",
        "  ",
        "MAX",
        "+5",
        "18446744073709551616",
    ] {
        assert_eq!(
            write_text(&weight, invalid).err(),
            Some(KernelError::InvalidArgument),
            "cpu.weight accepted {invalid:?}"
        );
    }
    assert_eq!(read_text(&weight), "250\n");
    assert_eq!(read_text(&attr(&other, "cpu.weight")), "100\n");

    assert_eq!(
        write_text(&attr(&scope, "cpu.stat"), "1").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
}

#[test]
fn cpu_usage_accumulates_through_handles_and_saturates() {
    let mount = Cgroup2Mount::new();
    let root = mount
        .mount("cgroup2", MountFlags::empty())
        .expect("cgroup2 mount");
    let root_handle = mount.root();
    assert_eq!(root_handle.path().unwrap(), "/");
    assert_eq!(root_handle.ino(), ROOT_INO);
    assert_eq!(root_handle.ino(), root.ino().get());

    let system = child(&root, "system.slice");
    let app = child(&system, "app.scope");
    let app_ino = app.ino().get();

    let system_handle = root_handle.lookup("/system.slice").unwrap();
    assert_eq!(system_handle.path().unwrap(), "/system.slice");
    assert_eq!(system_handle.ino(), system.ino().get());
    let app_handle = mount.handle("/system.slice/app.scope").unwrap();
    assert_eq!(app_handle.path().unwrap(), "/system.slice/app.scope");
    assert_eq!(app_handle.ino(), app_ino);
    assert_eq!(
        mount.handle("//system.slice//app.scope/").unwrap().ino(),
        app_ino
    );
    assert_eq!(mount.handle("").unwrap().ino(), ROOT_INO);
    assert_eq!(
        root_handle.lookup("..").err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(
        root_handle.lookup("missing").err(),
        Some(KernelError::NotFound)
    );

    let stat = attr(&app, "cpu.stat");
    assert_eq!(app_handle.add_cpu_usage(1_500), Ok(()));
    assert_eq!(app_handle.add_cpu_usage(2_600), Ok(()));
    assert_eq!(
        read_text(&stat),
        "usage_usec 4\nuser_usec 0\nsystem_usec 0\n"
    );
    assert_eq!(
        app_handle.cpu_times().unwrap(),
        CpuTimes {
            usage_ns: 4_100,
            user_ns: 0,
            system_ns: 0,
        }
    );

    assert_eq!(app_handle.add_cpu_time(900, 600, 300), Ok(()));
    assert_eq!(
        read_text(&stat),
        "usage_usec 5\nuser_usec 0\nsystem_usec 0\n"
    );
    assert_eq!(
        app_handle.cpu_times().unwrap(),
        CpuTimes {
            usage_ns: 5_000,
            user_ns: 600,
            system_ns: 300,
        }
    );
    assert_eq!(app_handle.add_cpu_time(1_000_000, 700_000, 300_000), Ok(()));
    assert_eq!(
        read_text(&stat),
        "usage_usec 1005\nuser_usec 700\nsystem_usec 300\n"
    );

    // Counters are per node; ancestors and siblings are unaffected.
    assert_eq!(
        read_text(&attr(&system, "cpu.stat")),
        "usage_usec 0\nuser_usec 0\nsystem_usec 0\n"
    );
    assert_eq!(
        read_text(&attr(&root, "cpu.stat")),
        "usage_usec 0\nuser_usec 0\nsystem_usec 0\n"
    );

    // Counters saturate instead of wrapping and have no reset interface.
    assert_eq!(app_handle.add_cpu_usage(u64::MAX), Ok(()));
    assert_eq!(app_handle.add_cpu_usage(12_345), Ok(()));
    assert_eq!(app_handle.cpu_times().unwrap().usage_ns, u64::MAX);
    assert_eq!(
        read_text(&stat),
        "usage_usec 18446744073709551\nuser_usec 700\nsystem_usec 300\n"
    );

    // Removing the directory drops the node; the handle reports NotFound.
    system.rmdir("app.scope").unwrap();
    assert_eq!(
        app_handle.add_cpu_usage(1).err(),
        Some(KernelError::NotFound)
    );
    assert_eq!(app_handle.cpu_times().err(), Some(KernelError::NotFound));
    assert_eq!(app_handle.path().err(), Some(KernelError::NotFound));
    assert_eq!(app_handle.ino(), app_ino);
    assert_eq!(
        root_handle.lookup("system.slice/app.scope").err(),
        Some(KernelError::NotFound)
    );
    root.rmdir("system.slice").unwrap();
    assert_eq!(
        root_handle.lookup("system.slice").err(),
        Some(KernelError::NotFound)
    );
}

#[test]
fn cpu_stat_hook_supplies_live_time_and_falls_back_to_stored_counters() {
    let _guard = hook_guard();
    clear_cpu_stat_hook();
    reset_hook_state();

    let mount = Cgroup2Mount::new();
    let root = mount
        .mount("cgroup2", MountFlags::empty())
        .expect("cgroup2 mount");
    let scope = child(&root, "scope");
    let scope_handle = mount.handle("/scope").unwrap();
    assert_eq!(scope_handle.add_cpu_usage(7_000), Ok(()));

    let events_node = attr(&scope, "cgroup.events");
    let stat_node = attr(&scope, "cpu.stat");
    let root_stat = attr(&root, "cpu.stat");
    HOOK_PROBE.with(|slot| *slot.borrow_mut() = Some(events_node));

    set_cpu_stat_hook(provider_hook);
    assert_eq!(
        read_text(&stat_node),
        "usage_usec 2500\nuser_usec 1500\nsystem_usec 1000\n"
    );
    // read_all performs one data read and one EOF read, each rebuilding the
    // dynamic payload through the provider hook.
    assert_eq!(
        HOOK_CALLS.with(|calls| calls.borrow().clone()),
        alloc::vec![
            (String::from("/scope"), scope.ino().get()),
            (String::from("/scope"), scope.ino().get()),
        ]
    );
    assert_eq!(
        HOOK_PROBE_READS.with(|reads| reads.borrow().clone()),
        alloc::vec![
            String::from("populated 0\nfrozen 0\n"),
            String::from("populated 0\nfrozen 0\n"),
        ]
    );

    // Returning None from the hook falls back to the stored node counters.
    assert_eq!(
        read_text(&root_stat),
        "usage_usec 0\nuser_usec 0\nsystem_usec 0\n"
    );
    assert_eq!(
        HOOK_CALLS.with(|calls| calls.borrow().last().cloned()),
        Some((String::from("/"), ROOT_INO))
    );
    // A hook override does not mutate the stored per-node counters.
    assert_eq!(
        scope_handle.cpu_times().unwrap(),
        CpuTimes {
            usage_ns: 7_000,
            user_ns: 0,
            system_ns: 0,
        }
    );

    clear_cpu_stat_hook();
    assert_eq!(
        read_text(&stat_node),
        "usage_usec 7\nuser_usec 0\nsystem_usec 0\n"
    );
    assert_eq!(
        HOOK_CALLS.with(|calls| calls.borrow().len()),
        4,
        "no hook calls after clear"
    );
    reset_hook_state();
}
