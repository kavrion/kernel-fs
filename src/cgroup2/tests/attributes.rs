//! Attribute inventory tests: every standard file is listed and readable.

use alloc::string::String;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_abi::types::Mode;
use kernel_core::KernelError;

use crate::vfs::FileType;

use super::*;

#[test]
fn every_attribute_is_listed_readable_and_unique() {
    let root = mounted();
    let entries = names(&root);
    let mut inos = Vec::new();

    for attr in Attr::ALL {
        let name = attr.name();
        assert!(entries.contains(&String::from(name)), "missing {name}");
        let node = root.lookup(name).expect("attribute lookup");
        assert_eq!(node.file_type(), FileType::File, "{name}");
        assert_eq!(node.mode(), Mode::new(FILE_MODE), "{name}");
        assert_eq!(node.ino(), root.lookup(name).unwrap().ino(), "{name}");

        let data = read_all(&node);
        // Without process hooks `cgroup.procs` and `cgroup.threads` are empty;
        // every other attribute has a payload.
        if !matches!(attr, Attr::Procs | Attr::Threads) {
            assert!(!data.is_empty(), "{name} must not be empty");
        }
        assert_eq!(node.size(), data.len() as u64, "{name}");
        assert!(!inos.contains(&node.ino()), "duplicate inode for {name}");
        inos.push(node.ino());
    }

    assert_eq!(inos.len(), Attr::ALL.len());
    assert_eq!(Attr::ALL.len(), 30);
}

#[test]
fn new_attributes_exist_inside_child_cgroups() {
    let root = mounted();
    let child = root.mkdir("system.slice", Mode::new(0o755)).unwrap();
    for name in [
        "memory.current",
        "memory.max",
        "pids.current",
        "pids.max",
        "cpu.stat",
        "cpu.max",
        "cpu.weight",
    ] {
        let node = child.lookup(name).expect("child attribute");
        assert_eq!(node.file_type(), FileType::File);
        assert!(!read_all(&node).is_empty());
    }
    assert_eq!(
        child.mkdir("memory.max", Mode::new(0o755)).err(),
        Some(KernelError::AlreadyExists)
    );
    assert_eq!(
        child.rmdir("pids.max").err(),
        Some(KernelError::Abi(Errno::ENOTDIR))
    );
}
