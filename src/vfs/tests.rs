use alloc::format;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::Errno;
use kernel_abi::flags::OpenFlags;
use kernel_abi::types::{Ino, Mode, Off, seek};
use kernel_core::KernelError;

use super::*;
use crate::mount::{MountFlags, MountPoint, OpenTree};
use crate::tmpfs::Tmpfs;

mod mount_api;
mod permissions;
mod walk;

static HOOK_FS_ID: AtomicU64 = AtomicU64::new(0);
static HOOK_INO: AtomicU64 = AtomicU64::new(0);

fn capture_hook(id: CacheId) {
    HOOK_FS_ID.store(id.0, Ordering::Relaxed);
    HOOK_INO.store(id.1, Ordering::Relaxed);
}

#[test]
fn type_bits_roundtrip() {
    assert_eq!(
        FileType::from_mode(Mode::new(S_IFDIR | 0o755)),
        FileType::Dir
    );
    assert_eq!(
        FileType::from_mode(Mode::new(S_IFREG | 0o644)),
        FileType::File
    );
    assert_eq!(FileType::Dir.to_mode(), S_IFDIR);
    assert_eq!(FileType::File.to_mode(), S_IFREG);
}

#[test]
fn vfs_resolves_and_opens() {
    let fs = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &fs, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/etc", Mode::new(0o755)).unwrap();
    vfs.create("/etc/motd", Mode::new(0o644)).unwrap();

    let inode = vfs.resolve("/etc/./motd").unwrap();
    assert_eq!(inode.file_type(), FileType::File);

    let mut file = vfs.open("/etc/motd", OpenFlags::RDWR).unwrap();
    assert_eq!(file.write(b"kernel\n").unwrap(), 7);
    assert_eq!(file.seek(Off::new(0), seek::SET).unwrap(), 0);
    let mut buf = [0u8; 7];
    assert_eq!(file.read(&mut buf).unwrap(), 7);
    assert_eq!(&buf, b"kernel\n");
}

#[test]
fn nested_mount_wins_longest_prefix() {
    let root_fs = Tmpfs::new();
    let mnt_fs = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &root_fs, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mount_fs("/mnt", &mnt_fs, "tmpfs", MountFlags::empty())
        .unwrap();

    vfs.create("/a", Mode::new(0o644)).unwrap();
    vfs.create("/mnt/b", Mode::new(0o644)).unwrap();

    assert_eq!(vfs.resolve("/a").unwrap().ino(), Ino::new(2));
    assert_eq!(vfs.resolve("/mnt").unwrap().ino(), Ino::new(1));
    assert_eq!(vfs.resolve("/mnt/b").unwrap().ino(), Ino::new(2));
    assert_eq!(
        vfs.resolve("/missing").err().unwrap(),
        KernelError::NotFound
    );
}

#[test]
fn readonly_mount_rejects_writes() {
    let fs = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &fs, "tmpfs", MountFlags::RDONLY).unwrap();
    vfs.create("/f", Mode::new(0o644)).unwrap();

    let err = vfs.open("/f", OpenFlags::RDWR).err().unwrap();
    assert_eq!(err, KernelError::Abi(Errno::EROFS));
    assert!(vfs.open("/f", OpenFlags::RDONLY).is_ok());
}

#[test]
fn umount_root_is_busy() {
    let fs = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &fs, "tmpfs", MountFlags::empty())
        .unwrap();
    assert_eq!(vfs.umount("/").err().unwrap(), KernelError::Busy);
    assert_eq!(vfs.umount("/nope").err().unwrap(), KernelError::NotFound);
}

#[test]
fn overmount_replaces_the_previous_tree() {
    let root = Tmpfs::new();
    let first = Tmpfs::new();
    let second = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/mnt", Mode::new(0o755)).unwrap();
    vfs.mount_fs("/mnt", &first, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.create("/mnt/old", Mode::new(0o644)).unwrap();

    vfs.mount_fs("/mnt", &second, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.create("/mnt/new", Mode::new(0o644)).unwrap();

    assert_eq!(vfs.resolve("/mnt/new").unwrap().ino(), Ino::new(2));
    assert_eq!(
        vfs.resolve("/mnt/old").err().unwrap(),
        KernelError::NotFound
    );
    assert_eq!(
        vfs.mounts()
            .iter()
            .filter(|mount| mount.target() == "/mnt")
            .count(),
        1
    );
}

#[test]
fn bind_mount_directory_shares_the_source_inode() {
    let root = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/src", Mode::new(0o755)).unwrap();
    vfs.mkdir("/dst", Mode::new(0o755)).unwrap();
    vfs.create("/src/file", Mode::new(0o644)).unwrap();
    vfs.mount_fs("/dst", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.create("/dst/old", Mode::new(0o644)).unwrap();

    vfs.bind_mount("/src", "/dst", false, MountFlags::empty())
        .unwrap();

    let source = vfs.resolve("/src/file").unwrap();
    let bound = vfs.resolve("/dst/file").unwrap();
    assert!(Arc::ptr_eq(&source, &bound));
    assert_eq!(
        vfs.resolve("/dst/old").err().unwrap(),
        KernelError::NotFound
    );
    assert_eq!(vfs.resolve("/dst").unwrap().file_type(), FileType::Dir);
    assert_eq!(
        vfs.mounts()
            .iter()
            .find(|mount| mount.target() == "/dst")
            .map(MountPoint::fs_name),
        Some("tmpfs")
    );
}

#[test]
fn bind_mount_file_shares_the_source_inode() {
    let root = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.create("/source", Mode::new(0o644)).unwrap();
    vfs.create("/target", Mode::new(0o644)).unwrap();

    vfs.bind_mount("/source", "/target", false, MountFlags::empty())
        .unwrap();

    assert!(Arc::ptr_eq(
        &vfs.resolve("/source").unwrap(),
        &vfs.resolve("/target").unwrap()
    ));
    assert_eq!(vfs.resolve("/target").unwrap().file_type(), FileType::File);
}

#[test]
fn recursive_bind_clones_submounts() {
    let root = Tmpfs::new();
    let outer = Tmpfs::new();
    let inner = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/mnt", Mode::new(0o755)).unwrap();
    vfs.mount_fs("/mnt", &outer, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.create("/mnt/top", Mode::new(0o644)).unwrap();
    vfs.mkdir("/mnt/sub", Mode::new(0o755)).unwrap();
    vfs.mount_fs("/mnt/sub", &inner, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.create("/mnt/sub/deep", Mode::new(0o644)).unwrap();
    vfs.mkdir("/copy", Mode::new(0o755)).unwrap();

    vfs.bind_mount("/mnt", "/copy", true, MountFlags::empty())
        .unwrap();

    assert!(vfs.mounts().iter().any(|mount| mount.target() == "/copy"));
    assert!(
        vfs.mounts()
            .iter()
            .any(|mount| mount.target() == "/copy/sub")
    );
    assert!(Arc::ptr_eq(
        &vfs.resolve("/mnt/top").unwrap(),
        &vfs.resolve("/copy/top").unwrap()
    ));
    assert!(Arc::ptr_eq(
        &vfs.resolve("/mnt/sub/deep").unwrap(),
        &vfs.resolve("/copy/sub/deep").unwrap()
    ));
}

#[test]
fn remount_applies_or_replaces_mutable_flags() {
    let root = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/tmp", Mode::new(0o755)).unwrap();
    vfs.mount_fs("/tmp", &Tmpfs::new(), "tmpfs", MountFlags::NOEXEC)
        .unwrap();

    // Bind-style remount: only the requested flags are applied.
    vfs.remount("/tmp", MountFlags::RDONLY, true).unwrap();
    let flags = vfs
        .mounts()
        .iter()
        .find(|mount| mount.target() == "/tmp")
        .map(MountPoint::flags)
        .unwrap();
    assert!(flags.contains(MountFlags::RDONLY));
    assert!(flags.contains(MountFlags::NOEXEC));

    // Classic remount: the mutable set is replaced.
    vfs.remount("/tmp", MountFlags::NODEV, false).unwrap();
    let flags = vfs
        .mounts()
        .iter()
        .find(|mount| mount.target() == "/tmp")
        .map(MountPoint::flags)
        .unwrap();
    assert!(flags.contains(MountFlags::NODEV));
    assert!(!flags.contains(MountFlags::RDONLY));
    assert!(!flags.contains(MountFlags::NOEXEC));

    assert_eq!(
        vfs.remount("/missing", MountFlags::empty(), false)
            .err()
            .unwrap(),
        KernelError::NotFound
    );
}

#[test]
fn move_mount_preserves_identity_and_overmounts_target() {
    let root = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/src", Mode::new(0o755)).unwrap();
    vfs.mkdir("/dst", Mode::new(0o755)).unwrap();
    vfs.mount_fs("/src", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.create("/src/file", Mode::new(0o644)).unwrap();
    let id = vfs
        .mounts()
        .iter()
        .find(|mount| mount.target() == "/src")
        .map(MountPoint::id)
        .unwrap();

    vfs.move_mount("/src", "/dst").unwrap();

    let moved = vfs
        .mounts()
        .iter()
        .find(|mount| mount.target() == "/dst")
        .unwrap();
    assert_eq!(moved.id(), id);
    assert_eq!(vfs.resolve("/dst/file").unwrap().ino(), Ino::new(2));
    assert_eq!(
        vfs.resolve("/src/file").err().unwrap(),
        KernelError::NotFound
    );
    assert_eq!(
        vfs.move_mount("/missing", "/dst").err().unwrap(),
        KernelError::InvalidArgument
    );
}

#[test]
fn umount_detach_removes_the_subtree() {
    let root = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/mnt", Mode::new(0o755)).unwrap();
    vfs.mount_fs("/mnt", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/mnt/sub", Mode::new(0o755)).unwrap();
    vfs.mount_fs("/mnt/sub", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();

    assert_eq!(vfs.umount("/mnt").err().unwrap(), KernelError::Busy);
    vfs.umount_detach("/mnt").unwrap();
    assert!(
        !vfs.mounts()
            .iter()
            .any(|mount| mount.target() == "/mnt" || mount.target() == "/mnt/sub")
    );
    assert_eq!(vfs.resolve("/mnt").unwrap().file_type(), FileType::Dir);
    assert_eq!(
        vfs.umount_detach("/mnt/sub").err().unwrap(),
        KernelError::NotFound
    );
}

#[test]
fn fs_ids_are_unique_and_monotonic() {
    let first = next_fs_id();
    let second = next_fs_id();
    assert!(second > first);

    let ids: Vec<u64> = (0..16).map(|_| next_fs_id()).collect();
    for pair in ids.windows(2) {
        assert!(pair[1] > pair[0]);
    }
    let mut unique = ids.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), ids.len());
}

#[test]
fn modify_hook_installs_and_fires() {
    let _guard = TEST_HOOK_LOCK.lock();
    let reset = HookReset;

    set_modify_hook(capture_hook);
    notify_modified((u64::MAX, 42));
    assert_eq!(HOOK_FS_ID.load(Ordering::Relaxed), u64::MAX);
    assert_eq!(HOOK_INO.load(Ordering::Relaxed), 42);

    drop(reset);
    notify_modified((7, 9));
    assert_eq!(HOOK_FS_ID.load(Ordering::Relaxed), u64::MAX);
    assert_eq!(HOOK_INO.load(Ordering::Relaxed), 42);
}

fn root_vfs() -> Vfs {
    let fs = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &fs, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs
}

fn symlink_at(vfs: &Vfs, link: &str, target: &str) {
    let (parent, name) = vfs.parent(link).unwrap();
    parent.symlink(&name, target).unwrap();
}

fn assert_same_inode(left: &InodeRef, right: &InodeRef) {
    assert!(
        Arc::ptr_eq(left, right),
        "expected the same inode, got {} and {}",
        left.ino().get(),
        right.ino().get()
    );
}

#[test]
fn bind_mount_subdirectory_under_a_child_mount_keeps_the_subdirectory_root() {
    let root = Tmpfs::new();
    let child = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/mnt", Mode::new(0o755)).unwrap();
    vfs.mount_fs("/mnt", &child, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/mnt/src", Mode::new(0o755)).unwrap();
    vfs.create("/mnt/src/file", Mode::new(0o644)).unwrap();
    vfs.mkdir("/dst", Mode::new(0o755)).unwrap();

    vfs.bind_mount("/mnt/src", "/dst", false, MountFlags::empty())
        .unwrap();

    let source_dir = vfs.resolve("/mnt/src").unwrap();
    let bound_dir = vfs.resolve("/dst").unwrap();
    assert!(Arc::ptr_eq(&source_dir, &bound_dir));
    assert!(Arc::ptr_eq(
        &vfs.resolve("/mnt/src/file").unwrap(),
        &vfs.resolve("/dst/file").unwrap()
    ));
}

#[test]
fn open_tree_clone_of_subdirectory_roots_at_subdirectory_and_rebases_children() {
    let root = Tmpfs::new();
    let child = Tmpfs::new();
    let nested = Tmpfs::new();
    let mut vfs = Vfs::new();
    vfs.mount_fs("/", &root, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/mnt", Mode::new(0o755)).unwrap();
    vfs.mount_fs("/mnt", &child, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.mkdir("/mnt/src", Mode::new(0o755)).unwrap();
    vfs.create("/mnt/src/file", Mode::new(0o644)).unwrap();
    vfs.mkdir("/mnt/src/inner", Mode::new(0o755)).unwrap();
    vfs.mount_fs("/mnt/src/inner", &nested, "tmpfs", MountFlags::empty())
        .unwrap();
    vfs.create("/mnt/src/inner/deep", Mode::new(0o644)).unwrap();
    vfs.mkdir("/copy", Mode::new(0o755)).unwrap();

    let tree = match vfs.open_tree("/mnt/src", true, true).unwrap() {
        OpenTree::Detached(tree) => tree,
        OpenTree::Reference(_) => panic!("expected detached tree"),
    };
    assert!(Arc::ptr_eq(
        &tree.root_inode().unwrap(),
        &vfs.resolve("/mnt/src").unwrap()
    ));
    assert!(
        tree.mounts().iter().any(|mount| mount.target() == "/inner"),
        "child mounts must be re-based relative to the cloned subdirectory"
    );
    vfs.attach_mount_tree(&tree, "/copy").unwrap();
    assert!(Arc::ptr_eq(
        &vfs.resolve("/mnt/src").unwrap(),
        &vfs.resolve("/copy").unwrap()
    ));
    assert!(Arc::ptr_eq(
        &vfs.resolve("/mnt/src/inner/deep").unwrap(),
        &vfs.resolve("/copy/inner/deep").unwrap()
    ));
    assert!(
        vfs.mounts()
            .iter()
            .any(|mount| mount.target() == "/copy/inner")
    );
}
