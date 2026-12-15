//! Host tests for the minimal cgroup v2 driver.

mod attributes;
mod cpu;
mod events;
mod memory;
mod pids;
mod tree;

use alloc::string::String;
use alloc::vec::Vec;

use kernel_core::KernelResult;

use crate::mount::MountFlags;
use crate::vfs::{FileSystem, InodeRef};

use super::*;

/// Serializes tests that install global cgroup hooks (process, event, CPU).
static HOOK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn mounted() -> InodeRef {
    Cgroup2Fs::new()
        .mount("cgroup2", MountFlags::empty())
        .expect("cgroup2 mount")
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

fn read_text(node: &InodeRef) -> String {
    String::from_utf8(read_all(node)).expect("utf-8 attribute")
}

fn names(node: &InodeRef) -> Vec<String> {
    node.readdir()
        .expect("readdir")
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}

fn write_text(node: &InodeRef, text: &str) -> KernelResult<usize> {
    node.write(0, text.as_bytes())
}

fn hook_guard() -> std::sync::MutexGuard<'static, ()> {
    HOOK_LOCK.lock().expect("hook lock")
}
