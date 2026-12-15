//! Host tests for the `memory.*` attributes.

use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::Mode;
use kernel_core::KernelError;

use super::*;

fn child(root: &InodeRef, name: &str) -> InodeRef {
    root.mkdir(name, Mode::new(0o755)).expect("mkdir")
}

#[test]
fn memory_defaults_and_static_files_are_coherent() {
    let root = mounted();
    let scope = child(&root, "scope");

    for node in [&root, &scope] {
        for (name, expected) in [
            ("memory.current", "0\n"),
            ("memory.max", "max\n"),
            ("memory.high", "max\n"),
            ("memory.low", "0\n"),
            ("memory.min", "0\n"),
            ("memory.peak", "0\n"),
            ("memory.swap.current", "0\n"),
            ("memory.swap.max", "max\n"),
            ("memory.oom.group", "0\n"),
        ] {
            assert_eq!(
                read_text(&node.lookup(name).expect("memory attribute")),
                expected,
                "{name}"
            );
        }
    }

    let stat = read_text(&scope.lookup("memory.stat").unwrap());
    assert!(stat.lines().count() >= 50);
    for line in stat.lines() {
        let (key, value) = line.split_once(' ').expect("memory.stat line");
        assert!(!key.is_empty());
        assert_eq!(value, "0", "{key}");
    }
    for key in [
        "anon",
        "file",
        "kernel",
        "sock",
        "shmem",
        "pgscan",
        "nr_free_cma",
    ] {
        assert!(stat.lines().any(|line| line.starts_with(key)), "{key}");
    }

    let events = read_text(&scope.lookup("memory.events").unwrap());
    let mut seen = Vec::new();
    for line in events.lines() {
        let (key, value) = line.split_once(' ').expect("memory.events line");
        assert_eq!(value, "0", "{key}");
        seen.push(key);
    }
    for key in [
        "low",
        "high",
        "max",
        "oom",
        "oom_kill",
        "oom_group_kill",
        "sock_throttled",
    ] {
        assert!(seen.contains(&key), "missing {key}");
    }
}

#[test]
fn memory_limits_are_stored_per_node() {
    let root = mounted();
    let scope = child(&root, "scope");
    let other = child(&root, "other");

    assert_eq!(read_text(&root.lookup("memory.max").unwrap()), "max\n");
    assert_eq!(read_text(&scope.lookup("memory.max").unwrap()), "max\n");

    assert_eq!(
        write_text(&root.lookup("memory.max").unwrap(), "4096"),
        Ok(4)
    );
    assert_eq!(
        write_text(&scope.lookup("memory.max").unwrap(), "8192"),
        Ok(4)
    );
    assert_eq!(
        write_text(&scope.lookup("memory.high").unwrap(), "1024"),
        Ok(4)
    );
    assert_eq!(
        write_text(&scope.lookup("memory.low").unwrap(), "512"),
        Ok(3)
    );
    assert_eq!(
        write_text(&scope.lookup("memory.min").unwrap(), "256"),
        Ok(3)
    );
    assert_eq!(
        write_text(&scope.lookup("memory.swap.max").unwrap(), "2048"),
        Ok(4)
    );

    assert_eq!(read_text(&root.lookup("memory.max").unwrap()), "4096\n");
    assert_eq!(read_text(&scope.lookup("memory.max").unwrap()), "8192\n");
    assert_eq!(read_text(&scope.lookup("memory.high").unwrap()), "1024\n");
    assert_eq!(read_text(&scope.lookup("memory.low").unwrap()), "512\n");
    assert_eq!(read_text(&scope.lookup("memory.min").unwrap()), "256\n");
    assert_eq!(
        read_text(&scope.lookup("memory.swap.max").unwrap()),
        "2048\n"
    );
    assert_eq!(read_text(&other.lookup("memory.max").unwrap()), "max\n");

    // A rejected write leaves the previous limit untouched.
    assert_eq!(
        write_text(&scope.lookup("memory.max").unwrap(), "12k").err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(read_text(&scope.lookup("memory.max").unwrap()), "8192\n");

    assert_eq!(
        write_text(&root.lookup("memory.max").unwrap(), "max"),
        Ok(3)
    );
    assert_eq!(read_text(&root.lookup("memory.max").unwrap()), "max\n");
    assert_eq!(read_text(&scope.lookup("memory.max").unwrap()), "8192\n");

    // memory.peak is reset by any non-empty write; current memory is zero.
    let peak = scope.lookup("memory.peak").unwrap();
    assert_eq!(write_text(&peak, "0\n"), Ok(2));
    assert_eq!(read_text(&peak), "0\n");
    assert_eq!(write_text(&peak, "reset"), Ok(5));
    assert_eq!(read_text(&peak), "0\n");
    assert_eq!(
        write_text(&peak, "").err(),
        Some(KernelError::InvalidArgument)
    );
}

#[test]
fn memory_limit_writes_only_accept_max_or_digits() {
    let root = mounted();
    let scope = child(&root, "scope");

    for name in [
        "memory.max",
        "memory.high",
        "memory.low",
        "memory.min",
        "memory.swap.max",
    ] {
        let node = scope.lookup(name).expect("limit attribute");
        assert_eq!(write_text(&node, "123"), Ok(3), "{name}");
        assert_eq!(read_text(&node), "123\n", "{name}");

        for invalid in ["1k", "-5", "+5", "", "MAX", "  ", "18446744073709551616"] {
            assert_eq!(
                write_text(&node, invalid).err(),
                Some(KernelError::InvalidArgument),
                "{name} accepted {invalid:?}"
            );
        }
        assert_eq!(read_text(&node), "123\n", "{name} after rejected writes");

        assert_eq!(write_text(&node, "max"), Ok(3), "{name}");
        assert_eq!(read_text(&node), "max\n", "{name}");
        assert_eq!(write_text(&node, " 42 "), Ok(4), "{name}");
        assert_eq!(read_text(&node), "42\n", "{name}");
    }
}

#[test]
fn read_only_memory_files_fail_with_erofs_and_oom_group_validates() {
    let root = mounted();
    for name in [
        "memory.current",
        "memory.swap.current",
        "memory.stat",
        "memory.events",
    ] {
        assert_eq!(
            write_text(&root.lookup(name).unwrap(), "1").err(),
            Some(KernelError::Abi(Errno::EROFS)),
            "{name}"
        );
    }

    let group = root.lookup("memory.oom.group").unwrap();
    assert_eq!(read_text(&group), "0\n");
    assert_eq!(write_text(&group, "1"), Ok(1));
    assert_eq!(read_text(&group), "1\n");
    assert_eq!(write_text(&group, "0"), Ok(1));
    assert_eq!(read_text(&group), "0\n");
    for invalid in ["2", "-1", "", "true"] {
        assert_eq!(
            write_text(&group, invalid).err(),
            Some(KernelError::InvalidArgument),
            "accepted {invalid:?}"
        );
    }
    assert_eq!(read_text(&group), "0\n");
}
