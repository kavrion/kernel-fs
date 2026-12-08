use super::*;
use crate::tmpfs::Tmpfs;
use crate::vfs::{File, InodeFile, S_IFREG};

struct Fixture {
    lower: InodeRef,
    upper: InodeRef,
    root: InodeRef,
}

fn fixture(flags: MountFlags) -> Fixture {
    let lower_fs = Tmpfs::new();
    let upper_fs = Tmpfs::new();
    let work_fs = Tmpfs::new();
    let lower = lower_fs.root();
    let upper = upper_fs.root();
    let work = work_fs.root();

    let hello = lower.create("hello.txt", Mode::new(0o644)).unwrap();
    hello.write(0, b"hello from overlay\n").unwrap();
    let dir = lower.mkdir("dir", Mode::new(0o755)).unwrap();
    let a = dir.create("a", Mode::new(0o644)).unwrap();
    a.write(0, b"a\n").unwrap();
    lower.mkdir("emptydir", Mode::new(0o755)).unwrap();

    let fs = OverlayFs::new(lower.clone(), upper.clone(), work).unwrap();
    let root = fs.mount("overlay", flags).unwrap();
    Fixture { lower, upper, root }
}

fn names(inode: &InodeRef) -> Vec<String> {
    inode
        .readdir()
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect()
}

#[test]
fn new_requires_directories() {
    let lower_fs = Tmpfs::new();
    let upper_fs = Tmpfs::new();
    let work_fs = Tmpfs::new();
    let lower = lower_fs.root();
    let upper = upper_fs.root();
    let work = work_fs.root();
    let file = lower.create("file", Mode::new(0o644)).unwrap();

    assert_eq!(
        OverlayFs::new(file.clone(), upper.clone(), work.clone())
            .err()
            .unwrap(),
        KernelError::Abi(Errno::ENOTDIR)
    );
    assert_eq!(
        OverlayFs::new(lower.clone(), file.clone(), work.clone())
            .err()
            .unwrap(),
        KernelError::Abi(Errno::ENOTDIR)
    );
    assert_eq!(
        OverlayFs::new(lower, upper, file).err().unwrap(),
        KernelError::Abi(Errno::ENOTDIR)
    );
}

#[test]
fn reads_lower_tree_and_reports_synthetic_inodes() {
    let fixture = fixture(MountFlags::empty());
    let hello = fixture.root.lookup("hello.txt").unwrap();
    assert_eq!(hello.mode(), Mode::new(S_IFREG | 0o644));
    assert_eq!(hello.ino(), Ino::new(2 ^ LOWER_INO_FLAG));
    let mut buffer = [0u8; 32];
    assert_eq!(hello.read(0, &mut buffer).unwrap(), 19);
    assert_eq!(&buffer[..19], b"hello from overlay\n");

    let dir = fixture.root.lookup("dir").unwrap();
    assert!(dir.file_type().is_dir());
    assert_eq!(dir.mode(), Mode::new(S_IFDIR | DIR_MODE));
    let a = dir.lookup("a").unwrap();
    let mut buffer = [0u8; 2];
    assert_eq!(a.read(0, &mut buffer).unwrap(), 2);
    assert_eq!(&buffer, b"a\n");

    assert_eq!(
        fixture.root.lookup("missing").err().unwrap(),
        KernelError::NotFound
    );
    assert_eq!(
        hello.lookup("child").err().unwrap(),
        KernelError::Abi(Errno::ENOTDIR)
    );
}

#[test]
fn create_and_write_land_in_upper() {
    let fixture = fixture(MountFlags::empty());
    let file = fixture.root.create("new.txt", Mode::new(0o600)).unwrap();
    assert_eq!(file.write(0, b"upper").unwrap(), 5);
    assert_eq!(file.size(), 5);
    assert!(fixture.upper.lookup("new.txt").is_ok());
    assert!(fixture.lower.lookup("new.txt").is_err());

    let again = fixture.root.lookup("new.txt").unwrap();
    let mut buffer = [0u8; 5];
    assert_eq!(again.read(0, &mut buffer).unwrap(), 5);
    assert_eq!(&buffer, b"upper");
    assert_eq!(
        fixture
            .root
            .create("new.txt", Mode::new(0o644))
            .err()
            .unwrap(),
        KernelError::AlreadyExists
    );
}

#[test]
fn readdir_merges_both_layers_in_order() {
    let fixture = fixture(MountFlags::empty());
    fixture.root.create("zzz", Mode::new(0o644)).unwrap();
    fixture.root.mkdir("aaa", Mode::new(0o755)).unwrap();

    let listed = names(&fixture.root);
    assert_eq!(
        listed,
        [".", "..", "aaa", "dir", "emptydir", "hello.txt", "zzz"]
    );
    assert_eq!(listed.len(), 7);
    assert!(
        !names(&fixture.root)
            .iter()
            .any(|name| name.starts_with(".wh."))
    );
}

#[test]
fn unlink_lower_creates_whiteout_and_hides_entry() {
    let fixture = fixture(MountFlags::empty());
    fixture.root.unlink("hello.txt").unwrap();
    assert!(fixture.upper.lookup(".wh.hello.txt").is_ok());
    assert_eq!(
        fixture.root.lookup("hello.txt").err().unwrap(),
        KernelError::NotFound
    );
    assert!(!names(&fixture.root).iter().any(|name| name == "hello.txt"));

    // The lower layer is untouched.
    assert!(fixture.lower.lookup("hello.txt").is_ok());
    assert_eq!(
        fixture.root.unlink("hello.txt").err().unwrap(),
        KernelError::NotFound
    );
}

#[test]
fn create_after_unlink_replaces_whiteout() {
    let fixture = fixture(MountFlags::empty());
    fixture.root.unlink("hello.txt").unwrap();
    let file = fixture.root.create("hello.txt", Mode::new(0o600)).unwrap();
    file.write(0, b"reborn").unwrap();
    assert!(fixture.upper.lookup(".wh.hello.txt").is_err());
    let mut buffer = [0u8; 6];
    assert_eq!(
        fixture
            .root
            .lookup("hello.txt")
            .unwrap()
            .read(0, &mut buffer)
            .unwrap(),
        6
    );
    assert_eq!(&buffer, b"reborn");
}

#[test]
fn writing_lower_file_copies_up_data() {
    let fixture = fixture(MountFlags::empty());
    let lower_hello = fixture.root.lookup("hello.txt").unwrap();
    assert_eq!(lower_hello.write(0, b"HELLO").unwrap(), 5);

    let upper_hello = fixture.upper.lookup("hello.txt").unwrap();
    assert_eq!(upper_hello.size(), 19);
    let mut buffer = [0u8; 19];
    assert_eq!(upper_hello.read(0, &mut buffer).unwrap(), 19);
    assert_eq!(&buffer[..5], b"HELLO");

    lower_hello.truncate(5).unwrap();
    assert_eq!(fixture.upper.lookup("hello.txt").unwrap().size(), 5);
    let mut small = [0u8; 8];
    assert_eq!(lower_hello.read(0, &mut small).unwrap(), 5);
    assert_eq!(&small[..5], b"HELLO");

    let original = fixture.lower.lookup("hello.txt").unwrap();
    let mut untouched = [0u8; 19];
    assert_eq!(original.read(0, &mut untouched).unwrap(), 19);
    assert_eq!(&untouched, b"hello from overlay\n");
}

#[test]
fn creates_inside_lower_directory_copy_the_directory_up() {
    let fixture = fixture(MountFlags::empty());
    let dir = fixture.root.lookup("dir").unwrap();
    let file = dir.create("b", Mode::new(0o644)).unwrap();
    file.write(0, b"b\n").unwrap();

    assert!(fixture.upper.lookup("dir").unwrap().file_type().is_dir());
    assert!(fixture.upper.lookup("dir").unwrap().lookup("b").is_ok());
    assert!(fixture.lower.lookup("dir").unwrap().lookup("b").is_err());

    let listed = names(&fixture.root.lookup("dir").unwrap());
    assert_eq!(listed, [".", "..", "a", "b"]);
    let nested = dir.mkdir("nested", Mode::new(0o755)).unwrap();
    nested.create("c", Mode::new(0o644)).unwrap();
    assert!(
        fixture
            .upper
            .lookup("dir")
            .unwrap()
            .lookup("nested")
            .unwrap()
            .lookup("c")
            .is_ok()
    );
}

#[test]
fn rmdir_handles_lower_upper_and_nonempty_directories() {
    let fixture = fixture(MountFlags::empty());

    fixture.root.rmdir("emptydir").unwrap();
    assert!(fixture.upper.lookup(".wh.emptydir").is_ok());
    assert_eq!(
        fixture.root.lookup("emptydir").err().unwrap(),
        KernelError::NotFound
    );

    assert_eq!(
        fixture.root.rmdir("dir").err().unwrap(),
        KernelError::Abi(Errno::ENOTEMPTY)
    );
    assert_eq!(
        fixture.root.rmdir("hello.txt").err().unwrap(),
        KernelError::Abi(Errno::ENOTDIR)
    );
    assert_eq!(
        fixture.root.unlink("dir").err().unwrap(),
        KernelError::Abi(Errno::EISDIR)
    );
    assert_eq!(
        fixture.root.rmdir("missing").err().unwrap(),
        KernelError::NotFound
    );

    fixture.root.mkdir("upperdir", Mode::new(0o755)).unwrap();
    fixture.root.rmdir("upperdir").unwrap();
    assert!(fixture.upper.lookup("upperdir").is_err());
    assert!(fixture.upper.lookup(".wh.upperdir").is_err());
    fixture.root.mkdir("upperdir", Mode::new(0o755)).unwrap();
    assert!(fixture.upper.lookup("upperdir").is_ok());
}

#[test]
fn readonly_mount_reads_lower_and_rejects_mutations() {
    let fixture = fixture(MountFlags::RDONLY);
    assert_eq!(fixture.root.ino(), Ino::new(1 ^ LOWER_INO_FLAG));
    let file = fixture.root.lookup("hello.txt").unwrap();
    let mut buffer = [0u8; 19];
    assert_eq!(file.read(0, &mut buffer).unwrap(), 19);

    assert_eq!(
        fixture.root.create("x", Mode::new(0o644)).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        fixture.root.mkdir("x", Mode::new(0o755)).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        file.write(0, b"x").err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        file.truncate(0).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        fixture.root.unlink("hello.txt").err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        fixture.root.rmdir("emptydir").err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
}

#[test]
fn errors_are_typed_and_names_are_validated() {
    let fixture = fixture(MountFlags::empty());
    assert_eq!(
        fixture.root.create("", Mode::new(0o644)).err().unwrap(),
        KernelError::InvalidArgument
    );
    assert_eq!(
        fixture
            .root
            .create(".wh.x", Mode::new(0o644))
            .err()
            .unwrap(),
        KernelError::InvalidArgument
    );
    assert_eq!(
        fixture.root.lookup("a/b").err().unwrap(),
        KernelError::InvalidArgument
    );
    let dir = fixture.root.lookup("dir").unwrap();
    let mut buffer = [0u8; 1];
    assert_eq!(
        dir.read(0, &mut buffer).err().unwrap(),
        KernelError::Abi(Errno::EISDIR)
    );
    assert_eq!(
        dir.write(0, b"x").err().unwrap(),
        KernelError::Abi(Errno::EISDIR)
    );
    assert_eq!(
        fixture.root.unlink("missing").err().unwrap(),
        KernelError::NotFound
    );
}

#[test]
fn vfs_mount_and_inode_file_roundtrip() {
    let fixture = fixture(MountFlags::empty());
    let mut file = InodeFile::open(
        fixture.root.lookup("hello.txt").unwrap(),
        kernel_abi::flags::OpenFlags::RDWR,
    )
    .unwrap();
    assert_eq!(file.write(b"!").unwrap(), 1);
    assert_eq!(file.seek(Default::default(), 0).unwrap(), 0);
    let mut buffer = [0u8; 1];
    assert_eq!(file.read(&mut buffer).unwrap(), 1);
    assert_eq!(&buffer, b"!");
}
