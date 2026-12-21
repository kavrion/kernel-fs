//! Host tests for the SquashFS driver using real mksquashfs images.

use super::*;
use crate::block::test_support::VecBlockDevice;
use crate::mount::MountFlags;
use crate::vfs::{FileType, InodeRef};
use alloc::string::String;
use alloc::sync::Arc;
use kernel_core::KernelError;
use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;

fn tools_available() -> bool {
    Command::new("mksquashfs").arg("-version").output().is_ok()
}

struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "kfs-sfs-{}-{name}-{}",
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

fn build_image(dir: &TempDir, compression: &str, large_dir: bool) -> Vec<u8> {
    let tree = dir.path.join("tree");
    fs::create_dir_all(tree.join("dir/sub")).unwrap();
    fs::write(tree.join("dir/sub/file.txt"), b"hello squashfs world\n").unwrap();
    fs::write(tree.join("small.txt"), b"small fragment file\n").unwrap();
    let payload: Vec<u8> = (0..300_000u32).map(|v| ((v * 7) % 251) as u8).collect();
    fs::write(tree.join("big.bin"), &payload).unwrap();
    symlink("dir/sub/file.txt", tree.join("link")).unwrap();
    if large_dir {
        let bigdir = tree.join("bigdir");
        fs::create_dir_all(&bigdir).unwrap();
        for index in 0..2500 {
            fs::write(bigdir.join(format!("file_{index:04}.txt")), b"x").unwrap();
        }
    }
    let image = dir.path.join("test.sfs");
    let output = Command::new("mksquashfs")
        .arg(&tree)
        .arg(&image)
        .args([
            "-noappend",
            "-comp",
            compression,
            "-b",
            "131072",
            "-no-progress",
            "-quiet",
            "-mkfs-time",
            "1000",
            "-inode-time",
            "1000",
            "-all-root",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "mksquashfs failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut bytes = fs::read(&image).unwrap();
    while !bytes.len().is_multiple_of(512) {
        bytes.push(0);
    }
    bytes
}

fn mount_image(bytes: Vec<u8>, block_size: u32) -> SquashFs {
    let device = Arc::new(VecBlockDevice::from_bytes(block_size, bytes));
    let block: Arc<dyn BlockDevice> = device;
    SquashFs::new(block).unwrap()
}

fn names(inode: &InodeRef) -> Vec<String> {
    let mut result: Vec<String> = inode
        .readdir()
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    result.sort();
    result
}

fn verify_tree(fs: &SquashFs, large_dir: bool) {
    let root = fs.root();
    assert_eq!(root.file_type(), FileType::Dir);
    let root_names = names(&root);
    assert!(root_names.contains(&String::from("big.bin")));
    assert!(root_names.contains(&String::from("dir")));
    assert!(root_names.contains(&String::from("link")));
    assert!(root_names.contains(&String::from("small.txt")));
    if large_dir {
        assert!(root_names.contains(&String::from("bigdir")));
    }

    let big = root.lookup("big.bin").unwrap();
    assert_eq!(big.size(), 300_000);
    assert_eq!(big.mode().get() & 0o777, 0o644);
    assert!(big.cache_id().is_some());
    assert!(big.cache_sharable());
    let mut window = [0u8; 1024];
    let read = big.read(131_000, &mut window).unwrap();
    assert_eq!(read, 1024);
    for (index, &byte) in window.iter().enumerate() {
        let value = ((131_000 + index) as u32 * 7) % 251;
        assert_eq!(byte, value as u8);
    }
    let mut tail = [0u8; 64];
    let read = big.read(299_990, &mut tail).unwrap();
    assert_eq!(read, 10);
    assert_eq!(
        &tail[..10],
        &(0..10)
            .map(|i| (((299_990 + i) as u32 * 7) % 251) as u8)
            .collect::<Vec<_>>()[..]
    );
    assert_eq!(big.read(300_000, &mut tail).unwrap(), 0);

    let small = root.lookup("small.txt").unwrap();
    assert_eq!(small.size(), 20);
    let mut text = [0u8; 32];
    let read = small.read(0, &mut text).unwrap();
    assert_eq!(&text[..read], b"small fragment file\n");

    let sub = root.lookup("dir").unwrap().lookup("sub").unwrap();
    let file = sub.lookup("file.txt").unwrap();
    let mut text = [0u8; 32];
    let read = file.read(0, &mut text).unwrap();
    assert_eq!(&text[..read], b"hello squashfs world\n");

    let link = root.lookup("link").unwrap();
    assert_eq!(link.file_type(), FileType::Symlink);
    let mut target = [0u8; 64];
    let read = link.read(0, &mut target).unwrap();
    assert_eq!(&target[..read], b"dir/sub/file.txt");

    if large_dir {
        let bigdir = root.lookup("bigdir").unwrap();
        let listing = bigdir.readdir().unwrap();
        // Includes "." and ".." plus the 2500 files.
        assert_eq!(listing.len(), 2502);
        let entry = bigdir.lookup("file_1999.txt").unwrap();
        let mut single = [0u8; 4];
        assert_eq!(entry.read(0, &mut single).unwrap(), 1);
        assert_eq!(single[0], b'x');
    }

    let mounted = crate::vfs::FileSystem::mount(fs, "loop0", MountFlags::RDONLY).unwrap();
    assert_eq!(mounted.file_type(), FileType::Dir);
    assert!(fs.statfs().unwrap().blocks > 0);
}

#[test]
fn gzip_image_reads_files_fragments_symlinks_and_extended_dirs() {
    if !tools_available() {
        return;
    }
    let dir = TempDir::new("gzip");
    let bytes = build_image(&dir, "gzip", true);
    let fs = mount_image(bytes, 512);
    verify_tree(&fs, true);
}

#[test]
fn lz4_image_reads_files_fragments_and_symlinks() {
    if !tools_available() {
        return;
    }
    let dir = TempDir::new("lz4");
    let bytes = build_image(&dir, "lz4", false);
    let fs = mount_image(bytes, 2048);
    verify_tree(&fs, false);
}

#[test]
fn reads_real_shared_objects_byte_for_byte() {
    if !tools_available() {
        return;
    }
    let env_source = std::env::var("KFS_SFS_SOURCE").ok();
    let source = env_source.as_deref().or_else(|| {
        [
            "/usr/bin/gawk",
            "/usr/bin/bash",
            "/usr/lib/ld-linux-x86-64.so.2",
        ]
        .into_iter()
        .find(|path| fs::metadata(path).is_ok())
    });
    let Some(source) = source else {
        return;
    };
    let dir = TempDir::new("real");
    let tree = dir.path.join("tree");
    fs::create_dir_all(&tree).unwrap();
    let expected = fs::read(source).unwrap();
    fs::write(tree.join("binary.bin"), &expected).unwrap();
    // A second hard link forces mksquashfs to emit an extended LREG inode.
    fs::hard_link(tree.join("binary.bin"), tree.join("binary-link.bin")).unwrap();
    let image = dir.path.join("test.sfs");
    let output = Command::new("mksquashfs")
        .arg(&tree)
        .arg(&image)
        .args([
            "-noappend",
            "-comp",
            "gzip",
            "-b",
            "131072",
            "-no-progress",
            "-quiet",
            "-all-root",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut bytes = fs::read(&image).unwrap();
    while !bytes.len().is_multiple_of(512) {
        bytes.push(0);
    }
    let fs = mount_image(bytes, 512);
    let file = fs.root().lookup("binary.bin").unwrap();
    assert_eq!(file.size(), expected.len() as u64, "source {source}");
    let mut got = alloc::vec![0u8; expected.len()];
    let mut offset = 0usize;
    while offset < got.len() {
        let chunk = core::cmp::min(65536, got.len() - offset);
        let read = file
            .read(offset as u64, &mut got[offset..offset + chunk])
            .unwrap();
        assert!(read > 0, "short read at {offset}");
        offset += read;
    }
    if got != expected {
        let mismatch = got
            .iter()
            .zip(expected.iter())
            .position(|(a, b)| a != b)
            .unwrap();
        panic!(
            "byte mismatch at {mismatch} (source {source}, len {})",
            expected.len()
        );
    }
    let linked = fs.root().lookup("binary-link.bin").unwrap();
    let mut sample = [0u8; 4096];
    assert_eq!(linked.read(131072, &mut sample).unwrap(), 4096);
    assert_eq!(&sample[..], &expected[131072..131072 + 4096]);
}

#[test]
fn rejects_non_squashfs_devices() {
    let device = Arc::new(VecBlockDevice::from_bytes(512, alloc::vec![0u8; 4096]));
    let block: Arc<dyn BlockDevice> = device;
    assert_eq!(SquashFs::new(block).err(), Some(KernelError::Corrupted));
}

#[test]
fn rejects_unsupported_compressor() {
    if !tools_available() {
        return;
    }
    let dir = TempDir::new("zstd");
    let tree = dir.path.join("tree");
    fs::create_dir_all(&tree).unwrap();
    fs::write(tree.join("a.txt"), b"a").unwrap();
    let image = dir.path.join("z.sfs");
    let output = Command::new("mksquashfs")
        .arg(&tree)
        .arg(&image)
        .args(["-noappend", "-comp", "zstd", "-no-progress", "-quiet"])
        .output()
        .unwrap();
    if !output.status.success() {
        return;
    }
    let mut bytes = fs::read(&image).unwrap();
    while !bytes.len().is_multiple_of(512) {
        bytes.push(0);
    }
    let device = Arc::new(VecBlockDevice::from_bytes(512, bytes));
    let block: Arc<dyn BlockDevice> = device;
    assert_eq!(SquashFs::new(block).err(), Some(KernelError::NotSupported));
}

struct FileBlockDevice {
    file: std::fs::File,
    block_size: u32,
    len: u64,
}

impl BlockDevice for FileBlockDevice {
    fn block_size(&self) -> u32 {
        self.block_size
    }
    fn read_blocks(&self, first: u64, buf: &mut [u8]) -> KernelResult<()> {
        use std::io::{Read, Seek, SeekFrom};
        if !buf.len().is_multiple_of(self.block_size as usize) {
            return Err(KernelError::InvalidArgument);
        }
        let offset = first * u64::from(self.block_size);
        if offset + buf.len() as u64 > self.len {
            return Err(KernelError::Io);
        }
        let mut file = &self.file;
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| KernelError::Io)?;
        file.read_exact(buf).map_err(|_| KernelError::Io)
    }
}

#[test]
fn reads_images_from_disk_when_requested() {
    let Ok(path) = std::env::var("KFS_SFS_IMAGE") else {
        return;
    };
    let file = std::fs::File::open(&path).unwrap();
    let len = file.metadata().unwrap().len();
    let device: Arc<dyn BlockDevice> = Arc::new(FileBlockDevice {
        file,
        block_size: 512,
        len,
    });
    let fs = SquashFs::new(device).unwrap();
    let root = fs.root();
    let gawk = root
        .lookup("usr")
        .unwrap()
        .lookup("bin")
        .unwrap()
        .lookup("gawk")
        .unwrap();
    let expected_size = gawk.size();
    assert!(expected_size > 1_000_000);
    let mut buf = alloc::vec![0u8; 65536];
    let mut offset = 0u64;
    while offset < expected_size {
        let want = core::cmp::min(buf.len() as u64, expected_size - offset) as usize;
        let read = match gawk.read(offset, &mut buf[..want]) {
            Ok(read) => read,
            Err(error) => panic!("read error at offset {offset} want {want}: {error:?}"),
        };
        assert_eq!(read, want, "offset {offset}");
        offset += read as u64;
    }
    let ld = root
        .lookup("usr")
        .unwrap()
        .lookup("lib")
        .unwrap()
        .lookup("ld-linux-x86-64.so.2")
        .unwrap();
    let mut head = [0u8; 16];
    assert_eq!(ld.read(0, &mut head).unwrap(), 16);
    let awk = root
        .lookup("usr")
        .unwrap()
        .lookup("bin")
        .unwrap()
        .lookup("awk")
        .unwrap();
    assert_eq!(awk.file_type(), FileType::Symlink);
    let mut target = [0u8; 8];
    let n = awk.read(0, &mut target).unwrap();
    assert_eq!(&target[..n], b"gawk");
    for path in [
        "/etc/ld.so.cache",
        "/etc/os-release",
        "/usr/lib/os-release",
        "/etc/passwd",
        "/usr/share/kavrion/installer/network.sh",
        "/usr/bin/mount",
        "/usr/lib/systemd/systemd-journald",
        "/usr/lib/systemd/systemd-executor",
        "/usr/lib/systemd/systemd-logind",
        "/usr/bin/agetty",
        "/usr/bin/dbus-broker",
    ] {
        let mut node = fs.root();
        for comp in path.trim_start_matches('/').split('/') {
            node = match node.lookup(comp) {
                Ok(child) => child,
                Err(error) => panic!("lookup {path} component {comp}: {error:?}"),
            };
        }
        let size = node.size();
        let mut data = alloc::vec![0u8; size as usize];
        let mut read = 0usize;
        while read < data.len() {
            let n = node.read(read as u64, &mut data[read..]).unwrap();
            if n == 0 {
                break;
            }
            read += n;
        }
        assert_eq!(read as u64, size, "short read {path}");
        eprintln!("read {path} {} bytes", size);
    }
}
