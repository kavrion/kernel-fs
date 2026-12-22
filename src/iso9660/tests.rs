//! Host tests for the ISO9660 driver using real xorriso images.

use super::*;
use crate::block::test_support::VecBlockDevice;
use crate::mount::MountFlags;
use alloc::string::String;
use alloc::sync::Arc;
use kernel_abi::flags::OpenFlags;
use kernel_core::KernelError;
use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;

fn tools_available() -> bool {
    Command::new("xorriso").arg("-version").output().is_ok()
}

struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "kfs-iso-{}-{name}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn build_iso(dir: &TempDir, args: &[&str]) -> Vec<u8> {
    let tree = dir.path.join("tree");
    fs::create_dir_all(tree.join("long directory name").join("sub")).unwrap();
    fs::write(
        tree.join("long directory name")
            .join("sub")
            .join("file-long-name.txt"),
        b"hello from rock ridge\n",
    )
    .unwrap();
    fs::write(
        tree.join("payload.bin"),
        (0..9000u32).map(|v| (v % 251) as u8).collect::<Vec<u8>>(),
    )
    .unwrap();
    symlink(
        "long directory name/sub/file-long-name.txt",
        tree.join("link"),
    )
    .unwrap();
    let image = dir.path.join("test.iso");
    let output = Command::new("xorriso")
        .arg("-no_rc")
        .arg("-as")
        .arg("mkisofs")
        .args(args)
        .arg("-volid")
        .arg("KAVRION_TEST")
        .arg("-output")
        .arg(&image)
        .arg(&tree)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "xorriso failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut bytes = fs::read(&image).unwrap();
    while !bytes.len().is_multiple_of(2048) {
        bytes.push(0);
    }
    bytes
}

fn mount_bytes(bytes: Vec<u8>, block_size: u32) -> Iso9660Fs {
    let device = Arc::new(VecBlockDevice::from_bytes(block_size, bytes));
    let block: Arc<dyn BlockDevice> = device;
    Iso9660Fs::new(block).unwrap()
}

fn names(inode: &InodeRef) -> Vec<String> {
    let mut names: Vec<String> = inode
        .readdir()
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    names.sort();
    names
}

#[test]
fn rock_ridge_names_modes_symlinks_and_reads() {
    if !tools_available() {
        return;
    }
    let dir = TempDir::new("rr");
    let bytes = build_iso(
        &dir,
        &[
            "-iso-level",
            "3",
            "-full-iso9660-filenames",
            "-joliet",
            "-joliet-long",
            "-rock",
        ],
    );
    let fs = mount_bytes(bytes, 2048);
    assert_eq!(fs.label(), "KAVRION_TEST");
    let root = fs.root();
    let root_names = names(&root);
    assert!(root_names.contains(&String::from("long directory name")));
    assert!(root_names.contains(&String::from("payload.bin")));
    assert!(root_names.contains(&String::from("link")));

    let long_dir = root.lookup("long directory name").unwrap();
    assert_eq!(long_dir.file_type(), FileType::Dir);
    assert_eq!(long_dir.mode().get() & 0o777, 0o755);
    let sub = long_dir.lookup("sub").unwrap();
    let file = sub.lookup("file-long-name.txt").unwrap();
    assert_eq!(file.mode().get() & 0o777, 0o644);
    let mut text = [0u8; 64];
    let read = file.read(0, &mut text).unwrap();
    assert_eq!(&text[..read], b"hello from rock ridge\n");
    assert!(file.cache_id().is_some());
    assert!(file.cache_sharable());

    let payload = root.lookup("payload.bin").unwrap();
    assert_eq!(payload.size(), 9000);
    let mut buffer = [0u8; 3000];
    let read = payload.read(4000, &mut buffer).unwrap();
    assert_eq!(read, 3000);
    for (index, &byte) in buffer.iter().enumerate() {
        assert_eq!(byte, ((4000 + index) % 251) as u8);
    }
    assert_eq!(payload.write(0, b"x"), Err(KernelError::NotSupported));

    let link = root.lookup("link").unwrap();
    assert_eq!(link.file_type(), FileType::Symlink);
    let mut target = [0u8; 128];
    let read = link.read(0, &mut target).unwrap();
    assert_eq!(
        &target[..read],
        b"long directory name/sub/file-long-name.txt"
    );

    // Mount through the FileSystem contract.
    let mounted = crate::vfs::FileSystem::mount(&fs, "sr0", MountFlags::RDONLY).unwrap();
    assert_eq!(mounted.file_type(), FileType::Dir);
    assert!(fs.statfs().unwrap().blocks > 0);
}

#[test]
fn joliet_names_are_decoded_without_rock_ridge() {
    if !tools_available() {
        return;
    }
    let dir = TempDir::new("joliet");
    let bytes = build_iso(&dir, &["-iso-level", "3", "-joliet", "-joliet-long"]);
    let fs = mount_bytes(bytes, 512);
    let root = fs.root();
    assert!(names(&root).contains(&String::from("payload.bin")));
    let payload = root.lookup("payload.bin").unwrap();
    let mut head = [0u8; 8];
    assert_eq!(payload.read(0, &mut head).unwrap(), 8);
    assert_eq!(head, [0, 1, 2, 3, 4, 5, 6, 7]);
}

#[test]
fn rejects_non_iso_devices() {
    let device = Arc::new(VecBlockDevice::from_bytes(
        2048,
        alloc::vec![0u8; 64 * 1024],
    ));
    let block: Arc<dyn BlockDevice> = device;
    assert_eq!(Iso9660Fs::new(block).err(), Some(KernelError::Corrupted));
}

#[test]
fn page_cache_open_path_reads_regular_files() {
    if !tools_available() {
        return;
    }
    let dir = TempDir::new("open");
    let bytes = build_iso(&dir, &["-iso-level", "3", "-rock"]);
    let fs = mount_bytes(bytes, 512);
    let root = fs.root();
    let file = root.lookup("payload.bin").unwrap();
    let mut inode_file = crate::vfs::InodeFile::open(file, OpenFlags::RDONLY).unwrap();
    let mut buffer = [0u8; 513];
    let read = crate::vfs::File::read(&mut inode_file, &mut buffer).unwrap();
    assert_eq!(read, 513);
    assert_eq!(buffer[0], 0);
    assert_eq!(buffer[512], (512 % 251) as u8);
}
