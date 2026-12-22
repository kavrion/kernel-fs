//! Host tests for `pids.*` and the recorded-PID model.

use kernel_abi::Errno;
use kernel_abi::types::Mode;
use kernel_core::KernelError;

use super::*;

fn child(root: &InodeRef, name: &str) -> InodeRef {
    root.mkdir(name, Mode::new(0o755)).expect("mkdir")
}

fn attr(node: &InodeRef, name: &str) -> InodeRef {
    node.lookup(name).expect("attribute")
}

#[test]
fn written_pids_are_deduplicated_per_node_without_hooks() {
    let _guard = hook_guard();
    clear_process_hooks();
    let root = mounted();
    let scope = child(&root, "scope");
    let other = child(&root, "other");

    assert_eq!(read_text(&attr(&scope, "pids.current")), "0\n");
    assert_eq!(read_text(&attr(&scope, "pids.peak")), "0\n");
    assert!(read_all(&attr(&scope, "cgroup.procs")).is_empty());

    assert_eq!(
        write_text(&attr(&scope, "cgroup.procs"), "42 7 42 7"),
        Ok(9)
    );
    assert_eq!(read_text(&attr(&scope, "pids.current")), "2\n");
    assert_eq!(read_text(&attr(&scope, "pids.peak")), "2\n");

    assert_eq!(write_text(&attr(&scope, "cgroup.procs"), "7 9"), Ok(3));
    assert_eq!(read_text(&attr(&scope, "pids.current")), "3\n");
    assert_eq!(read_text(&attr(&scope, "pids.peak")), "3\n");

    // Writing a PID to another cgroup migrates it out of the old node.
    assert_eq!(read_text(&attr(&other, "pids.current")), "0\n");
    assert_eq!(write_text(&attr(&other, "cgroup.procs"), "9 11"), Ok(4));
    assert_eq!(read_text(&attr(&other, "pids.current")), "2\n");
    assert_eq!(read_text(&attr(&scope, "pids.current")), "2\n");
    assert_eq!(read_text(&attr(&root, "pids.current")), "0\n");

    // Rejected writes do not change the recorded set.
    for invalid in ["0", "not-a-pid", "7x", "-3"] {
        assert_eq!(
            write_text(&attr(&scope, "cgroup.procs"), invalid).err(),
            Some(KernelError::InvalidArgument),
            "accepted {invalid:?}"
        );
    }
    assert_eq!(read_text(&attr(&scope, "pids.current")), "2\n");

    // Threads are validated but do not count as processes.
    assert_eq!(write_text(&attr(&scope, "cgroup.threads"), "5 6"), Ok(3));
    assert_eq!(read_text(&attr(&scope, "pids.current")), "2\n");

    // pids.max stores the limit but is not enforced by the laboratory model.
    let max = attr(&scope, "pids.max");
    assert_eq!(read_text(&max), "max\n");
    assert_eq!(write_text(&max, "2"), Ok(1));
    assert_eq!(read_text(&max), "2\n");
    assert_eq!(write_text(&attr(&scope, "cgroup.procs"), "13 17"), Ok(5));
    assert_eq!(read_text(&attr(&scope, "pids.current")), "4\n");
    assert_eq!(read_text(&attr(&scope, "pids.peak")), "4\n");
    for invalid in ["1k", "-1", "", "MAX", "18446744073709551616"] {
        assert_eq!(
            write_text(&max, invalid).err(),
            Some(KernelError::InvalidArgument),
            "accepted {invalid:?}"
        );
    }
    assert_eq!(read_text(&max), "2\n");
    assert_eq!(write_text(&max, "max"), Ok(3));
    assert_eq!(read_text(&max), "max\n");

    for name in ["pids.current", "pids.events", "pids.peak"] {
        assert_eq!(
            write_text(&attr(&scope, name), "1").err(),
            Some(KernelError::Abi(Errno::EROFS)),
            "{name}"
        );
    }
    assert_eq!(read_text(&attr(&scope, "pids.events")), "max 0\n");
}

#[test]
fn populated_tracks_recorded_pids_across_the_subtree() {
    let _guard = hook_guard();
    clear_process_hooks();
    let root = mounted();
    let system = child(&root, "system.slice");
    let app = system.mkdir("app.slice", Mode::new(0o755)).expect("mkdir");

    assert_eq!(
        read_text(&attr(&root, "cgroup.events")),
        "populated 2\nfrozen 0\n"
    );
    assert_eq!(
        read_text(&attr(&system, "cgroup.events")),
        "populated 0\nfrozen 0\n"
    );
    assert_eq!(
        read_text(&attr(&app, "cgroup.events")),
        "populated 0\nfrozen 0\n"
    );

    assert_eq!(write_text(&attr(&app, "cgroup.procs"), "42\n"), Ok(3));
    assert_eq!(
        read_text(&attr(&app, "cgroup.events")),
        "populated 1\nfrozen 0\n"
    );
    assert_eq!(
        read_text(&attr(&system, "cgroup.events")),
        "populated 1\nfrozen 0\n"
    );
    // The root keeps its historical constant even with populated children.
    assert_eq!(
        read_text(&attr(&root, "cgroup.events")),
        "populated 2\nfrozen 0\n"
    );
    assert_eq!(read_text(&attr(&app, "pids.current")), "1\n");
    assert_eq!(read_text(&attr(&system, "pids.current")), "0\n");

    assert_eq!(write_text(&attr(&system, "cgroup.procs"), "7"), Ok(1));
    assert_eq!(read_text(&attr(&system, "pids.current")), "1\n");

    system.rmdir("app.slice").unwrap();
    assert_eq!(
        read_text(&attr(&system, "cgroup.events")),
        "populated 1\nfrozen 0\n"
    );
    // Recorded PIDs are dropped with the node; rmdir does not fail on them.
    root.rmdir("system.slice").unwrap();
    assert_eq!(
        read_text(&attr(&root, "cgroup.events")),
        "populated 2\nfrozen 0\n"
    );
}

#[test]
fn pid_writes_honor_the_process_hooks() {
    let _guard = hook_guard();
    clear_process_hooks();
    let root = mounted();
    let scope = child(&root, "scope");
    let procs = attr(&scope, "cgroup.procs");

    set_process_hooks(|| 7, |pid| pid == 7);
    assert!(read_all(&procs).is_empty());
    assert_eq!(write_text(&procs, "7"), Ok(1));
    assert_eq!(read_text(&procs), "7\n");
    assert_eq!(read_text(&attr(&scope, "pids.current")), "1\n");
    assert_eq!(
        write_text(&procs, "8").err(),
        Some(KernelError::InvalidArgument)
    );
    // A write is atomic: if one PID fails, none is recorded.
    assert_eq!(
        write_text(&procs, "7 8").err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(read_text(&attr(&scope, "pids.current")), "1\n");
    assert_eq!(write_text(&attr(&scope, "cgroup.threads"), "7"), Ok(1));
    assert_eq!(
        write_text(&attr(&scope, "cgroup.threads"), "8").err(),
        Some(KernelError::InvalidArgument)
    );
    clear_process_hooks();
}

#[test]
fn pids_events_stays_coherent_and_threads_populate_without_counting_as_processes() {
    let _guard = hook_guard();
    clear_process_hooks();
    clear_event_hook();
    let root = mounted();
    let scope = child(&root, "scope");
    let events = attr(&scope, "cgroup.events");
    let procs = attr(&scope, "cgroup.procs");
    let threads = attr(&scope, "cgroup.threads");
    let pids_events = attr(&scope, "pids.events");

    assert_eq!(read_text(&pids_events), "max 0\n");
    assert_eq!(read_text(&events), "populated 0\nfrozen 0\n");

    // Threads populate the cgroup but do not count as processes.
    assert_eq!(write_text(&threads, "11 11"), Ok(5));
    assert_eq!(read_text(&events), "populated 1\nfrozen 0\n");
    assert_eq!(read_text(&attr(&scope, "pids.current")), "0\n");
    assert_eq!(read_text(&attr(&scope, "pids.peak")), "0\n");
    assert_eq!(read_text(&pids_events), "max 0\n");

    // PID and thread writes are validated atomically through the hooks.
    set_process_hooks(|| 0, |pid| pid == 11 || pid == 12);
    assert_eq!(
        write_text(&threads, "12 99").err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(
        write_text(&procs, "12 99").err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(read_text(&attr(&scope, "pids.current")), "0\n");
    assert_eq!(write_text(&threads, "12"), Ok(2));
    assert_eq!(read_text(&attr(&scope, "pids.current")), "0\n");
    assert_eq!(write_text(&procs, "12"), Ok(2));
    assert_eq!(read_text(&attr(&scope, "pids.current")), "1\n");
    assert_eq!(read_text(&attr(&scope, "pids.peak")), "1\n");

    // pids.max is stored but not enforced, so pids.events:max remains 0.
    let max = attr(&scope, "pids.max");
    assert_eq!(write_text(&max, "1"), Ok(1));
    assert_eq!(write_text(&procs, "11 12"), Ok(5));
    assert_eq!(read_text(&attr(&scope, "pids.current")), "2\n");
    assert_eq!(read_text(&attr(&scope, "pids.peak")), "2\n");
    assert_eq!(read_text(&max), "1\n");
    assert_eq!(read_text(&pids_events), "max 0\n");
    assert_eq!(
        write_text(&pids_events, "1").err(),
        Some(KernelError::Abi(Errno::EROFS))
    );
    clear_process_hooks();
}

#[test]
fn cgroup_procs_lists_recorded_pids_migrates_and_filters_dead_entries() {
    let _guard = hook_guard();
    clear_process_hooks();
    let root = mounted();
    let first = child(&root, "first.scope");
    let second = child(&root, "second.scope");
    let first_procs = attr(&first, "cgroup.procs");
    let second_procs = attr(&second, "cgroup.procs");

    assert!(read_all(&first_procs).is_empty());
    assert_eq!(write_text(&first_procs, "42 7"), Ok(4));
    assert_eq!(read_text(&first_procs), "7\n42\n");
    assert_eq!(read_text(&attr(&first, "pids.current")), "2\n");

    // Writing a PID to another cgroup migrates it out of the old node.
    assert_eq!(write_text(&second_procs, "42"), Ok(2));
    assert_eq!(read_text(&first_procs), "7\n");
    assert_eq!(read_text(&second_procs), "42\n");
    assert_eq!(read_text(&attr(&first, "pids.current")), "1\n");
    assert_eq!(read_text(&attr(&second, "pids.current")), "1\n");

    // Entries whose PID no longer exists are not listed.
    set_process_hooks(|| 0, |pid| pid == 7);
    assert_eq!(read_text(&first_procs), "7\n");
    assert!(read_all(&second_procs).is_empty());
    clear_process_hooks();
}

#[test]
fn populated_and_counters_drop_entries_once_the_pid_is_gone() {
    let _guard = hook_guard();
    clear_process_hooks();
    let root = mounted();
    let scope = child(&root, "scope");
    let procs = attr(&scope, "cgroup.procs");
    let events = attr(&scope, "cgroup.events");

    set_process_hooks(|| 0, |pid| pid == 42);
    assert_eq!(write_text(&procs, "42"), Ok(2));
    assert_eq!(read_text(&events), "populated 1\nfrozen 0\n");
    assert_eq!(read_text(&attr(&scope, "pids.current")), "1\n");

    // The process exited (or became a zombie): the recorded PID is no longer
    // part of the cgroup, so the unit can finish stopping.
    set_process_hooks(|| 0, |_| false);
    assert!(read_all(&procs).is_empty());
    assert_eq!(read_text(&events), "populated 0\nfrozen 0\n");
    assert_eq!(read_text(&attr(&scope, "pids.current")), "0\n");
    // The historical peak stays monotonic.
    assert_eq!(read_text(&attr(&scope, "pids.peak")), "1\n");
    clear_process_hooks();
}
