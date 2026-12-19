//! Host tests for the VFAT driver using real `mkfs.vfat` images.

use super::*;
use crate::block::test_support::VecBlockDevice;
use crate::mount::MountFlags;
use crate::vfs::{FileSystem, FileType, InodeRef};
use alloc::string::String;
use alloc::sync::Arc;
use kernel_abi::types::{Ino, Mode};
use kernel_core::{KernelError, KernelResult};
use std::fs;
use std::process::Command;

fn tools_available() -> bool {
    Command::new("mkfs.vfat").arg("--help").output().is_ok()
        && Command::new("fsck.vfat").arg("--help").output().is_ok()
}

struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "kfs-vfat-{}-{name}-{}",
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

/// Create a FAT image with `mkfs.vfat` and return its bytes.
fn make_image(dir: &TempDir, label: &str, args: &[&str], kib: usize) -> Vec<u8> {
    let path = dir.path.join(label);
    let _ = fs::remove_file(&path);
    let status = Command::new("mkfs.vfat")
        .args(args)
        .arg("-C")
        .arg(&path)
        .arg(kib.to_string())
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "mkfs.vfat failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    fs::read(&path).unwrap()
}

fn check_fsck(dir: &TempDir, label: &str, bytes: &[u8]) {
    if Command::new("fsck.vfat").arg("--help").output().is_err() {
        return;
    }
    let path = dir.path.join(format!("{label}.check"));
    fs::write(&path, bytes).unwrap();
    let output = Command::new("fsck.vfat")
        .args(["-n"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fsck.vfat failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn mount_bytes(bytes: Vec<u8>) -> (Arc<VecBlockDevice>, Arc<VFatFs>) {
    let device = Arc::new(VecBlockDevice::from_bytes(512, bytes));
    let block: Arc<dyn BlockDevice> = device.clone();
    let fs = Arc::new(VFatFs::new(block).unwrap());
    (device, fs)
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
fn vfat32_round_trips_files_directories_and_lfn() {
    if !tools_available() {
        return;
    }
    let dir = TempDir::new("fat32");
    let image = make_image(&dir, "fat32.img", &["-F", "32", "-s", "1"], 36_000);
    let (device, fs) = mount_bytes(image);
    let root = fs.root();
    assert_eq!(root.file_type(), FileType::Dir);
    let stat_before = fs.statfs().unwrap();
    assert!(stat_before.blocks > 60_000);

    let hello = root.create("hello.txt", Mode::new(0o644)).unwrap();
    assert_eq!(hello.write(0, b"hello world").unwrap(), 11);
    assert_eq!(hello.size(), 11);
    assert_eq!(hello.uid(), 0);
    // The returned file handle keeps the changed size.
    let mut buffer = [0u8; 16];
    assert_eq!(hello.read(0, &mut buffer).unwrap(), 11);
    assert_eq!(&buffer[..11], b"hello world");

    let sub = root.mkdir("Sub Directory", Mode::new(0o755)).unwrap();
    let long = sub
        .create(
            "a very long file name with spaces and mixed Case.txt",
            Mode::new(0o644),
        )
        .unwrap();
    let payload = vec![0x5Au8; 5000];
    assert_eq!(long.write(0, &payload).unwrap(), payload.len());
    assert_eq!(long.size(), payload.len() as u64);

    let renamed = sub.create("small.bin", Mode::new(0o644)).unwrap();
    renamed.write(0, b"0123456789").unwrap();
    sub.rename("small.bin", &sub, "renamed.bin").unwrap();
    assert_eq!(sub.lookup("small.bin").err(), Some(KernelError::NotFound));
    let reopened = sub.lookup("renamed.bin").unwrap();
    assert_eq!(reopened.size(), 10);
    assert_eq!(
        sub.lookup("RENAMED.BIN").unwrap().mode().get() & crate::vfs::S_IFMT,
        crate::vfs::S_IFREG
    );

    // Replace an existing target through rename.
    let other = sub.create("other.txt", Mode::new(0o644)).unwrap();
    other.write(0, b"old").unwrap();
    sub.rename("other.txt", &sub, "renamed.bin").unwrap();
    assert_eq!(sub.lookup("renamed.bin").unwrap().size(), 3);

    let found = names(&root);
    assert!(found.contains(&String::from(".")));
    assert!(found.contains(&String::from("..")));
    assert!(found.contains(&String::from("hello.txt")));
    assert!(found.contains(&String::from("Sub Directory")));
    let sub_names = names(&sub);
    assert!(sub_names.contains(&String::from(
        "a very long file name with spaces and mixed Case.txt"
    )));
    assert!(sub_names.contains(&String::from("renamed.bin")));

    // Truncate and delete free clusters again.
    long.truncate(17).unwrap();
    assert_eq!(long.size(), 17);
    assert_eq!(long.read(0, &mut [0u8; 64]).unwrap(), 17);
    let free_after_write = fs.statfs().unwrap().blocks_free;
    assert!(free_after_write < stat_before.blocks_free);
    sub.unlink("a very long file name with spaces and mixed Case.txt")
        .unwrap();
    sub.unlink("renamed.bin").unwrap();
    assert_eq!(sub.readdir().unwrap().len(), 2);
    root.rmdir("Sub Directory").unwrap();
    assert_eq!(
        names(&root),
        vec![
            String::from("."),
            String::from(".."),
            String::from("hello.txt")
        ]
    );

    let stat_after = fs.statfs().unwrap();
    assert_eq!(stat_after.blocks_free, stat_before.blocks_free - 1);

    root.unlink("hello.txt").unwrap();
    assert_eq!(names(&root), vec![String::from("."), String::from("..")]);

    let bytes = device.snapshot(0, device.len());
    check_fsck(&dir, "fat32", &bytes);
}

#[test]
fn vfat12_and_vfat16_create_write_and_fsck() {
    if !tools_available() {
        return;
    }
    for (label, format, kib) in [("fat12", "12", 1440usize), ("fat16", "16", 16_384usize)] {
        let dir = TempDir::new(label);
        let image = make_image(
            &dir,
            &format!("{label}.img"),
            &["-F", format, "-s", "1"],
            kib,
        );
        let (device, fs) = mount_bytes(image);
        let root = fs.root();
        let file = root.create("short.txt", Mode::new(0o644)).unwrap();
        file.write(0, b"fat data").unwrap();
        file.write(4096, b"tail").unwrap();
        assert_eq!(file.size(), 4100);
        let nested = root.mkdir("nested", Mode::new(0o755)).unwrap();
        let inner = nested.create("inner-file.txt", Mode::new(0o644)).unwrap();
        inner.write(0, b"inner").unwrap();
        let tree = nested.mkdir("deep", Mode::new(0o755)).unwrap();
        tree.create("deep.txt", Mode::new(0o644)).unwrap();
        // Rename across directories.
        root.rename("short.txt", &nested, "moved.txt").unwrap();
        assert!(root.lookup("short.txt").is_err());
        let moved = nested.lookup("moved.txt").unwrap();
        assert_eq!(moved.size(), 4100);
        let mut readback = [0u8; 4];
        assert_eq!(
            nested
                .lookup("moved.txt")
                .unwrap()
                .read(4096, &mut readback)
                .unwrap(),
            4
        );
        assert_eq!(&readback, b"tail");

        let bytes = device.snapshot(0, device.len());
        check_fsck(&dir, label, &bytes);

        // Reopen the written image and verify persistence.
        let (_device2, fs2) = mount_bytes(bytes);
        let root2 = fs2.root();
        let nested2 = root2.lookup("nested").unwrap();
        let moved2 = nested2.lookup("moved.txt").unwrap();
        let mut content = vec![0u8; 4];
        assert_eq!(moved2.read(4096, &mut content).unwrap(), 4);
        assert_eq!(&content, b"tail");
        assert_eq!(nested2.lookup("inner-file.txt").unwrap().size(), 5);
        assert_eq!(
            nested2
                .lookup("deep")
                .unwrap()
                .lookup("deep.txt")
                .unwrap()
                .file_type(),
            FileType::File
        );
    }
}

#[test]
fn vfat_files_are_visible_to_mtools_and_retain_long_names() {
    if !tools_available() || Command::new("mcopy").arg("--help").output().is_err() {
        return;
    }
    let dir = TempDir::new("mtools");
    let image = make_image(&dir, "esp.img", &["-F", "32", "-s", "1"], 36_000);
    let (device, fs) = mount_bytes(image);
    let root = fs.root();
    let file = root
        .create("LongFileNameFromKernel.txt", Mode::new(0o644))
        .unwrap();
    file.write(0, b"visible through mtools\n").unwrap();
    let sub = root.mkdir("BootEnt", Mode::new(0o755)).unwrap();
    sub.create("upper.efi", Mode::new(0o644))
        .unwrap()
        .write(0, b"EFI")
        .unwrap();
    let bytes = device.snapshot(0, device.len());
    let path = dir.path.join("final.img");
    fs::write(&path, &bytes).unwrap();
    let output = Command::new("mcopy")
        .args(["-i"])
        .arg(&path)
        .args(["::LongFileNameFromKernel.txt", "-"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "mcopy failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"visible through mtools\n");
    let mdir = Command::new("mdir")
        .args(["-i"])
        .arg(&path)
        .arg("::BootEnt")
        .output()
        .unwrap();
    assert!(mdir.status.success());
    let listing = String::from_utf8_lossy(&mdir.stdout);
    assert!(listing.contains("UPPER") || listing.contains("upper.efi"));
    check_fsck(&dir, "mtools", &bytes);
}

#[test]
fn vfat_mount_requires_writable_device_for_rw() {
    if !tools_available() {
        return;
    }
    let dir = TempDir::new("ro");
    let image = make_image(&dir, "ro.img", &["-F", "12"], 1440);
    struct ReadOnly(VecBlockDevice);
    impl BlockDevice for ReadOnly {
        fn block_size(&self) -> u32 {
            self.0.block_size()
        }
        fn read_blocks(&self, first: u64, buf: &mut [u8]) -> KernelResult<()> {
            self.0.read_blocks(first, buf)
        }
    }
    let inner = VecBlockDevice::from_bytes(512, image);
    let fs = VFatFs::new(Arc::new(ReadOnly(inner))).unwrap();
    assert!(!fs.is_writable());
    assert_eq!(
        fs.mount("", MountFlags::empty()).err(),
        Some(KernelError::Abi(kernel_abi::Errno::EROFS))
    );
    assert!(fs.mount("", MountFlags::RDONLY).is_ok());
    assert_eq!(fs.root().ino(), Ino::new(1));
}

#[test]
fn vfat_reads_host_created_tree_and_renames_directories() {
    if !tools_available()
        || Command::new("mmd").arg("--help").output().is_err()
        || Command::new("mcopy").arg("--help").output().is_err()
    {
        return;
    }
    let dir = TempDir::new("hosttree");
    let image_path = dir.path.join("host.img");
    let status = Command::new("mkfs.vfat")
        .args(["-F", "32", "-s", "1", "-C"])
        .arg(&image_path)
        .arg("36000")
        .output()
        .unwrap();
    assert!(status.status.success());
    let source = dir.path.join("source with spaces.txt");
    fs::write(&source, b"from host tools").unwrap();
    let status = Command::new("mmd")
        .args(["-i"])
        .arg(&image_path)
        .arg("::HostDir")
        .output()
        .unwrap();
    assert!(status.status.success());
    let status = Command::new("mcopy")
        .args(["-i"])
        .arg(&image_path)
        .arg(&source)
        .arg("::HostDir/long name from mcopy.txt")
        .output()
        .unwrap();
    assert!(status.status.success());
    let bytes = fs::read(&image_path).unwrap();
    let (device, fs) = mount_bytes(bytes);
    let root = fs.root();
    let host_dir = root.lookup("hostdir").unwrap();
    assert_eq!(host_dir.file_type(), FileType::Dir);
    let nested = host_dir.lookup("long name from mcopy.txt").unwrap();
    let mut buffer = [0u8; 32];
    let read = nested.read(0, &mut buffer).unwrap();
    assert_eq!(&buffer[..read], b"from host tools");

    // Rename the directory across the root and verify its `..` entry is
    // updated and the moved tree stays consistent on host fsck.
    let target = root.mkdir("target", Mode::new(0o755)).unwrap();
    root.rename("HostDir", &target, "moved").unwrap();
    assert!(root.lookup("HostDir").is_err());
    let moved = target.lookup("moved").unwrap();
    assert_eq!(moved.file_type(), FileType::Dir);
    let child = moved.lookup("long name from mcopy.txt").unwrap();
    let read = child.read(0, &mut buffer).unwrap();
    assert_eq!(&buffer[..read], b"from host tools");
    // Moving a directory into its own child must fail.
    assert!(matches!(
        target.rename("moved", &moved, "inside"),
        Err(KernelError::Abi(kernel_abi::Errno::EINVAL))
    ));

    let bytes = device.snapshot(0, device.len());
    check_fsck(&dir, "hosttree", &bytes);
}

#[test]
fn vfat_create_gap_is_zero_filled() {
    if !tools_available() {
        return;
    }
    let dir = TempDir::new("gap");
    let image = make_image(&dir, "gap.img", &["-F", "12", "-s", "1"], 1440);
    let (device, fs) = mount_bytes(image);
    let root = fs.root();
    let file = root.create("gap.bin", Mode::new(0o644)).unwrap();
    file.write(0, b"abc").unwrap();
    file.write(100, b"z").unwrap();
    let mut buffer = vec![0u8; 101];
    assert_eq!(file.read(0, &mut buffer).unwrap(), 101);
    assert_eq!(&buffer[..3], b"abc");
    assert!(buffer[3..100].iter().all(|byte| *byte == 0));
    assert_eq!(buffer[100], b'z');
    let bytes = device.snapshot(0, device.len());
    check_fsck(&dir, "gap", &bytes);
}
