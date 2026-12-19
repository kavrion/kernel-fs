use super::*;
use crate::tmpfs::Tmpfs;
use crate::vfs::{File, InodeFile, S_IFDIR, S_IFLNK, S_IFREG};

const ATIME: Timespec = Timespec::new(11, 1);
const MTIME: Timespec = Timespec::new(22, 2);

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
    assert_eq!(dir.mode(), Mode::new(S_IFDIR | 0o755));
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

#[test]
fn metadata_getters_follow_upper_then_lower() {
    let fixture = fixture(MountFlags::empty());
    let lower_hello = fixture.lower.lookup("hello.txt").unwrap();
    lower_hello.set_owner(1234, 5678).unwrap();
    lower_hello.set_times(Some(ATIME), Some(MTIME)).unwrap();
    fixture.lower.hard_link("hello2", &lower_hello).unwrap();

    let hello = fixture.root.lookup("hello.txt").unwrap();
    assert_eq!(hello.uid(), 1234);
    assert_eq!(hello.gid(), 5678);
    assert_eq!(hello.nlink(), 2);
    assert_eq!(hello.atime(), ATIME);
    assert_eq!(hello.mtime(), MTIME);
    // ctime follows the wall clock of the last metadata change.
    assert_ne!(hello.ctime(), MTIME);
    assert!(hello.ctime().tv_sec > 2);

    hello.truncate(5).unwrap();
    let upper_hello = fixture.upper.lookup("hello.txt").unwrap();
    upper_hello.set_owner(7, 8).unwrap();
    upper_hello
        .set_times(Some(Timespec::new(1, 0)), Some(Timespec::new(2, 0)))
        .unwrap();
    assert_eq!(hello.uid(), 7);
    assert_eq!(hello.gid(), 8);
    assert_eq!(hello.nlink(), 1);
    assert_eq!(hello.atime(), Timespec::new(1, 0));
    assert_eq!(hello.mtime(), Timespec::new(2, 0));
    // utimensat refreshes ctime from the wall clock, not from mtime.
    assert_ne!(hello.ctime(), Timespec::new(2, 0));
    assert!(hello.ctime().tv_sec > 2);
}

#[test]
fn copy_up_preserves_file_and_symlink_metadata() {
    let fixture = fixture(MountFlags::empty());
    let lower_hello = fixture.lower.lookup("hello.txt").unwrap();
    lower_hello.set_mode(Mode::new(0o640)).unwrap();
    lower_hello.set_owner(1234, 5678).unwrap();
    lower_hello.set_times(Some(ATIME), Some(MTIME)).unwrap();
    let lower_link = fixture.lower.symlink("lower-link", "hello.txt").unwrap();
    lower_link.set_owner(4321, 8765).unwrap();
    lower_link
        .set_times(Some(Timespec::new(3, 0)), Some(Timespec::new(4, 0)))
        .unwrap();

    let hello = fixture.root.lookup("hello.txt").unwrap();
    hello.write(0, b"HELLO").unwrap();
    let upper_hello = fixture.upper.lookup("hello.txt").unwrap();
    assert_eq!(upper_hello.mode(), Mode::new(S_IFREG | 0o640));
    assert_eq!(upper_hello.uid(), 1234);
    assert_eq!(upper_hello.gid(), 5678);
    assert_eq!(upper_hello.atime(), ATIME);
    // The data write after copy-up advances the upper mtime.
    assert!(upper_hello.mtime().tv_sec > MTIME.tv_sec);

    let link = fixture.root.lookup("lower-link").unwrap();
    assert_eq!(link.file_type(), FileType::Symlink);
    link.set_owner(1, 2).unwrap();
    let upper_link = fixture.upper.lookup("lower-link").unwrap();
    assert_eq!(upper_link.file_type(), FileType::Symlink);
    assert_eq!(upper_link.mode().get() & 0o7777, 0o777);
    assert_eq!(upper_link.uid(), 1);
    assert_eq!(upper_link.gid(), 2);
    assert_eq!(upper_link.atime(), Timespec::new(3, 0));
    assert_eq!(upper_link.mtime(), Timespec::new(4, 0));
    let mut target = [0u8; 16];
    let read = upper_link.read(0, &mut target).unwrap();
    assert_eq!(&target[..read], b"hello.txt");

    assert_eq!(lower_hello.mode().get() & 0o7777, 0o640);
    assert_eq!(lower_hello.uid(), 1234);
    assert_eq!(lower_link.uid(), 4321);
}

#[test]
fn ensure_upper_preserves_directory_metadata() {
    let fixture = fixture(MountFlags::empty());
    let lower_dir = fixture.lower.lookup("dir").unwrap();
    lower_dir.set_mode(Mode::new(0o750)).unwrap();
    lower_dir.set_owner(50, 60).unwrap();
    lower_dir
        .set_times(Some(Timespec::new(5, 0)), Some(Timespec::new(6, 0)))
        .unwrap();
    let dir = fixture.root.lookup("dir").unwrap();
    assert_eq!(dir.mode(), Mode::new(S_IFDIR | 0o750));
    assert_eq!(dir.uid(), 50);
    assert_eq!(dir.gid(), 60);
    assert_eq!(dir.atime(), Timespec::new(5, 0));

    let child = dir.create("b", Mode::new(0o600)).unwrap();
    assert_eq!(child.mode(), Mode::new(S_IFREG | 0o600));
    let upper_dir = fixture.upper.lookup("dir").unwrap();
    assert_eq!(upper_dir.mode(), Mode::new(S_IFDIR | 0o750));
    assert_eq!(upper_dir.uid(), 50);
    assert_eq!(upper_dir.gid(), 60);
    assert_eq!(upper_dir.atime(), Timespec::new(5, 0));
    // Creating a child in the upper directory advances its mtime.
    assert!(upper_dir.mtime().tv_sec > 6);

    upper_dir.set_mode(Mode::new(0o700)).unwrap();
    let dir2 = fixture.root.lookup("dir").unwrap();
    dir2.create("c", Mode::new(0o600)).unwrap();
    assert_eq!(
        fixture.upper.lookup("dir").unwrap().mode(),
        Mode::new(S_IFDIR | 0o700)
    );
    assert_eq!(lower_dir.mode(), Mode::new(S_IFDIR | 0o750));
}

#[test]
fn mkdir_uses_the_requested_mode() {
    let fixture = fixture(MountFlags::empty());
    let dir = fixture.root.mkdir("private", Mode::new(0o700)).unwrap();
    assert_eq!(dir.mode(), Mode::new(S_IFDIR | 0o700));
    assert_eq!(
        fixture.upper.lookup("private").unwrap().mode(),
        Mode::new(S_IFDIR | 0o700)
    );

    let lower_dir = fixture.root.lookup("dir").unwrap();
    let nested = lower_dir.mkdir("nested", Mode::new(0o711)).unwrap();
    assert_eq!(nested.mode(), Mode::new(S_IFDIR | 0o711));
    assert_eq!(
        fixture
            .upper
            .lookup("dir")
            .unwrap()
            .lookup("nested")
            .unwrap()
            .mode(),
        Mode::new(S_IFDIR | 0o711)
    );
}

#[test]
fn symlink_creates_upper_entry_and_replaces_whiteout() {
    let fixture = fixture(MountFlags::empty());
    let link = fixture.root.symlink("link", "hello.txt").unwrap();
    assert_eq!(link.file_type(), FileType::Symlink);
    assert_eq!(link.size(), 9);
    assert_eq!(link.mode(), Mode::new(S_IFLNK | 0o777));
    assert!(fixture.upper.lookup("link").is_ok());
    assert!(fixture.lower.lookup("link").is_err());
    let mut target = [0u8; 9];
    assert_eq!(link.read(0, &mut target).unwrap(), 9);
    assert_eq!(&target, b"hello.txt");

    fixture.root.unlink("hello.txt").unwrap();
    assert!(fixture.upper.lookup(".wh.hello.txt").is_ok());
    let reborn = fixture.root.symlink("hello.txt", "dir/a").unwrap();
    assert!(fixture.upper.lookup(".wh.hello.txt").is_err());
    assert_eq!(reborn.size(), 5);
    let mut target = [0u8; 5];
    assert_eq!(reborn.read(0, &mut target).unwrap(), 5);
    assert_eq!(&target, b"dir/a");
    assert!(fixture.lower.lookup("hello.txt").is_ok());
}

#[test]
fn symlink_rejects_existing_names_and_invalid_targets() {
    let writable = fixture(MountFlags::empty());
    assert_eq!(
        writable.root.symlink("", "x").err().unwrap(),
        KernelError::InvalidArgument
    );
    assert_eq!(
        writable.root.symlink(".wh.x", "x").err().unwrap(),
        KernelError::InvalidArgument
    );
    assert_eq!(
        writable.root.symlink("x", "").err().unwrap(),
        KernelError::InvalidArgument
    );
    assert_eq!(
        writable.root.symlink("x", "a\0b").err().unwrap(),
        KernelError::InvalidArgument
    );
    assert_eq!(
        writable.root.symlink("hello.txt", "x").err().unwrap(),
        KernelError::AlreadyExists
    );
    writable.root.symlink("link", "hello.txt").unwrap();
    assert_eq!(
        writable.root.symlink("link", "dir/a").err().unwrap(),
        KernelError::AlreadyExists
    );

    let readonly = self::fixture(MountFlags::RDONLY);
    assert_eq!(
        readonly.root.symlink("link", "hello.txt").err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
}

#[test]
fn symlink_restores_the_whiteout_when_creation_fails() {
    let fixture = fixture(MountFlags::empty());
    fixture.upper.create("ghost", Mode::new(0o644)).unwrap();
    fixture
        .upper
        .create(".wh.ghost", Mode::new(WHITEOUT_MODE))
        .unwrap();
    assert_eq!(
        fixture.root.lookup("ghost").err().unwrap(),
        KernelError::NotFound
    );
    assert_eq!(
        fixture.root.symlink("ghost", "hello.txt").err().unwrap(),
        KernelError::AlreadyExists
    );
    assert!(fixture.upper.lookup(".wh.ghost").is_ok());
    assert_eq!(
        fixture.upper.lookup("ghost").unwrap().file_type(),
        FileType::File
    );
}

#[test]
fn metadata_changes_copy_up_and_leave_lower_intact() {
    let fixture = fixture(MountFlags::empty());
    let lower_hello = fixture.lower.lookup("hello.txt").unwrap();
    lower_hello
        .set_times(Some(Timespec::new(7, 0)), Some(Timespec::new(8, 0)))
        .unwrap();
    let hello = fixture.root.lookup("hello.txt").unwrap();
    hello.set_mode(Mode::new(0o640)).unwrap();
    let upper_hello = fixture.upper.lookup("hello.txt").unwrap();
    assert_eq!(upper_hello.mode(), Mode::new(S_IFREG | 0o640));
    assert_eq!(upper_hello.atime(), Timespec::new(7, 0));
    hello.set_owner(1000, 1001).unwrap();
    assert_eq!(upper_hello.uid(), 1000);
    assert_eq!(upper_hello.gid(), 1001);
    hello
        .set_times(
            Some(Timespec::new(1234567890, 0)),
            Some(Timespec::new(1234567890, 0)),
        )
        .unwrap();
    assert_eq!(upper_hello.mtime(), Timespec::new(1234567890, 0));
    hello.set_times(None, Some(Timespec::new(99, 0))).unwrap();
    assert_eq!(upper_hello.atime(), Timespec::new(7, 0));
    assert_eq!(upper_hello.mtime(), Timespec::new(99, 0));
    assert_eq!(lower_hello.mode(), Mode::new(S_IFREG | 0o644));
    assert_eq!(lower_hello.uid(), 0);
    assert_eq!(lower_hello.atime(), Timespec::new(7, 0));
    assert_eq!(lower_hello.mtime(), Timespec::new(8, 0));

    let lower_dir = fixture.lower.lookup("dir").unwrap();
    lower_dir.set_mode(Mode::new(0o705)).unwrap();
    lower_dir
        .set_times(Some(Timespec::new(3, 0)), Some(Timespec::new(4, 0)))
        .unwrap();
    let dir = fixture.root.lookup("dir").unwrap();
    dir.set_mode(Mode::new(0o750)).unwrap();
    let upper_dir = fixture.upper.lookup("dir").unwrap();
    assert_eq!(upper_dir.mode(), Mode::new(S_IFDIR | 0o750));
    assert_eq!(upper_dir.atime(), Timespec::new(3, 0));
    dir.set_owner(70, 80).unwrap();
    assert_eq!(upper_dir.uid(), 70);
    assert_eq!(upper_dir.gid(), 80);
    dir.set_times(Some(Timespec::new(10, 0)), Some(Timespec::new(11, 0)))
        .unwrap();
    assert_eq!(upper_dir.mtime(), Timespec::new(11, 0));
    assert_eq!(lower_dir.mode(), Mode::new(S_IFDIR | 0o705));
    assert_eq!(lower_dir.uid(), 0);
    assert_eq!(lower_dir.mtime(), Timespec::new(4, 0));

    let lower_link = fixture.lower.symlink("lower-link", "hello.txt").unwrap();
    lower_link.set_owner(5, 6).unwrap();
    lower_link
        .set_times(Some(Timespec::new(31, 0)), Some(Timespec::new(32, 0)))
        .unwrap();
    let link = fixture.root.lookup("lower-link").unwrap();
    link.set_mode(Mode::new(0o700)).unwrap();
    let upper_link = fixture.upper.lookup("lower-link").unwrap();
    assert_eq!(upper_link.file_type(), FileType::Symlink);
    assert_eq!(upper_link.mode().get() & 0o7777, 0o700);
    assert_eq!(upper_link.atime(), Timespec::new(31, 0));
    link.set_owner(90, 91).unwrap();
    assert_eq!(upper_link.uid(), 90);
    assert_eq!(upper_link.gid(), 91);
    link.set_times(None, Some(Timespec::new(120, 0))).unwrap();
    assert_eq!(upper_link.atime(), Timespec::new(31, 0));
    assert_eq!(upper_link.mtime(), Timespec::new(120, 0));
    let mut target = [0u8; 16];
    let read = upper_link.read(0, &mut target).unwrap();
    assert_eq!(&target[..read], b"hello.txt");
    assert_eq!(lower_link.mode().get() & 0o7777, 0o777);
    assert_eq!(lower_link.uid(), 5);
}

#[test]
fn readonly_metadata_and_symlink_are_rejected() {
    let fixture = fixture(MountFlags::RDONLY);
    let hello = fixture.root.lookup("hello.txt").unwrap();
    assert_eq!(
        hello.set_mode(Mode::new(0o600)).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        hello.set_owner(1, 2).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        hello.set_times(None, Some(MTIME)).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    let dir = fixture.root.lookup("dir").unwrap();
    assert_eq!(
        dir.set_mode(Mode::new(0o700)).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        fixture.root.symlink("link", "hello.txt").err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
}

#[test]
fn copy_up_does_not_recreate_whiteouted_entries() {
    let fixture = fixture(MountFlags::empty());
    let stale = fixture.root.lookup("hello.txt").unwrap();
    fixture.root.unlink("hello.txt").unwrap();
    assert!(fixture.upper.lookup(".wh.hello.txt").is_ok());
    assert_eq!(stale.write(0, b"x").err().unwrap(), KernelError::NotFound);
    assert_eq!(
        stale.set_mode(Mode::new(0o600)).err().unwrap(),
        KernelError::NotFound
    );
    assert!(fixture.upper.lookup("hello.txt").is_err());
    assert!(fixture.upper.lookup(".wh.hello.txt").is_ok());
}

#[test]
fn materialize_upper_copies_files_and_directories() {
    let fixture = fixture(MountFlags::empty());
    let hello = fixture.root.lookup("hello.txt").unwrap();
    let upper = hello.materialize_upper().unwrap();
    assert_eq!(upper.ino(), hello.ino());
    assert!(fixture.upper.lookup("hello.txt").is_ok());
    assert_eq!(upper.size(), 19);

    let dir = fixture.root.lookup("dir").unwrap();
    let upper_dir = dir.materialize_upper().unwrap();
    assert!(upper_dir.file_type().is_dir());
    assert!(fixture.upper.lookup("dir").unwrap().file_type().is_dir());

    let readonly = self::fixture(MountFlags::RDONLY);
    assert_eq!(
        readonly
            .root
            .lookup("hello.txt")
            .unwrap()
            .materialize_upper()
            .err()
            .unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
}

#[test]
fn xattrs_follow_the_effective_backing_layer() {
    let fixture = fixture(MountFlags::empty());
    let lower_hello = fixture.lower.lookup("hello.txt").unwrap();
    lower_hello.set_xattr("user.origin", b"lower", 0).unwrap();

    let hello = fixture.root.lookup("hello.txt").unwrap();
    assert_eq!(&*hello.get_xattr("user.origin").unwrap(), b"lower");
    assert_eq!(
        hello.list_xattrs().unwrap(),
        vec![String::from("user.origin")]
    );

    hello.set_xattr("user.extra", b"upper", 0).unwrap();
    let upper_hello = fixture.upper.lookup("hello.txt").unwrap();
    assert_eq!(&*upper_hello.get_xattr("user.origin").unwrap(), b"lower");
    assert_eq!(&*upper_hello.get_xattr("user.extra").unwrap(), b"upper");
    let mut listed = hello.list_xattrs().unwrap();
    listed.sort();
    assert_eq!(
        listed,
        vec![String::from("user.extra"), String::from("user.origin")]
    );

    // Attributes added to the lower layer after copy-up must not leak into
    // the merged view: reads and listings never mix both backings.
    lower_hello.set_xattr("user.late", b"late", 0).unwrap();
    assert_eq!(
        hello.get_xattr("user.late").err().unwrap(),
        KernelError::Abi(Errno::ENODATA)
    );
    assert!(
        !hello
            .list_xattrs()
            .unwrap()
            .iter()
            .any(|name| name == "user.late")
    );
    assert!(
        lower_hello
            .list_xattrs()
            .unwrap()
            .iter()
            .any(|name| name == "user.late")
    );
}

#[test]
fn xattr_mutations_copy_up_and_leave_lower_intact() {
    let fixture = fixture(MountFlags::empty());
    let lower_hello = fixture.lower.lookup("hello.txt").unwrap();
    lower_hello.set_xattr("user.keep", b"lower", 0).unwrap();

    let hello = fixture.root.lookup("hello.txt").unwrap();
    hello.set_xattr("user.mine", b"value", 0).unwrap();
    let upper_hello = fixture.upper.lookup("hello.txt").unwrap();
    assert_eq!(&*upper_hello.get_xattr("user.keep").unwrap(), b"lower");
    assert_eq!(&*upper_hello.get_xattr("user.mine").unwrap(), b"value");

    hello.remove_xattr("user.keep").unwrap();
    assert_eq!(
        hello.get_xattr("user.keep").err().unwrap(),
        KernelError::Abi(Errno::ENODATA)
    );
    assert_eq!(&*lower_hello.get_xattr("user.keep").unwrap(), b"lower");
    assert_eq!(
        lower_hello.list_xattrs().unwrap(),
        vec![String::from("user.keep")]
    );

    let readonly = self::fixture(MountFlags::RDONLY);
    let readonly_hello = readonly.root.lookup("hello.txt").unwrap();
    assert_eq!(
        readonly_hello.set_xattr("user.x", b"1", 0).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        readonly_hello.remove_xattr("user.keep").err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
}

#[test]
fn copy_up_preserves_lower_file_and_symlink_xattrs() {
    let fixture = fixture(MountFlags::empty());
    let lower_hello = fixture.lower.lookup("hello.txt").unwrap();
    lower_hello.set_xattr("user.a", b"one", 0).unwrap();
    lower_hello.set_xattr("user.b", b"two", 0).unwrap();
    let lower_link = fixture.lower.symlink("lower-link", "hello.txt").unwrap();
    lower_link.set_xattr("user.link", b"target", 0).unwrap();

    let hello = fixture.root.lookup("hello.txt").unwrap();
    hello.write(0, b"H").unwrap();
    let upper_hello = fixture.upper.lookup("hello.txt").unwrap();
    assert_eq!(&*upper_hello.get_xattr("user.a").unwrap(), b"one");
    assert_eq!(&*upper_hello.get_xattr("user.b").unwrap(), b"two");

    let link = fixture.root.lookup("lower-link").unwrap();
    link.set_owner(1, 2).unwrap();
    let upper_link = fixture.upper.lookup("lower-link").unwrap();
    assert_eq!(&*upper_link.get_xattr("user.link").unwrap(), b"target");
    assert_eq!(
        lower_link.list_xattrs().unwrap(),
        vec![String::from("user.link")]
    );
}

/// Lower root that refuses extended-attribute reads, used to exercise the
/// copy-up rollback path.
struct XattrlessRoot(InodeRef);

impl Inode for XattrlessRoot {
    fn ino(&self) -> Ino {
        self.0.ino()
    }

    fn mode(&self) -> Mode {
        self.0.mode()
    }

    fn size(&self) -> u64 {
        self.0.size()
    }

    fn file_type(&self) -> FileType {
        self.0.file_type()
    }

    fn lookup(&self, name: &str) -> KernelResult<InodeRef> {
        self.0
            .lookup(name)
            .map(|child| Arc::new(Self(child)) as InodeRef)
    }

    fn readdir(&self) -> KernelResult<Vec<DirEntry>> {
        self.0.readdir()
    }

    fn read(&self, offset: u64, buffer: &mut [u8]) -> KernelResult<usize> {
        self.0.read(offset, buffer)
    }

    fn get_xattr(&self, _name: &str) -> KernelResult<Arc<[u8]>> {
        Err(KernelError::Abi(Errno::EOPNOTSUPP))
    }

    fn list_xattrs(&self) -> KernelResult<Vec<String>> {
        Err(KernelError::Abi(Errno::EOPNOTSUPP))
    }
}

#[test]
fn copy_up_rolls_back_when_lower_xattrs_cannot_be_copied() {
    let lower_fs = Tmpfs::new();
    let upper_fs = Tmpfs::new();
    let work_fs = Tmpfs::new();
    let lower_root = lower_fs.root();
    let hello = lower_root.create("hello.txt", Mode::new(0o644)).unwrap();
    hello.write(0, b"lower").unwrap();

    let wrapped: InodeRef = Arc::new(XattrlessRoot(lower_root));
    let fs = OverlayFs::new(wrapped, upper_fs.root(), work_fs.root()).unwrap();
    let root = fs.mount("overlay", MountFlags::empty()).unwrap();
    let hello = root.lookup("hello.txt").unwrap();
    assert_eq!(
        hello.write(0, b"X").err().unwrap(),
        KernelError::Abi(Errno::EOPNOTSUPP)
    );
    assert!(hello.get_xattr("user.x").is_err());
    assert!(upper_fs.root().lookup("hello.txt").is_err());
    assert!(upper_fs.root().lookup(".wh.hello.txt").is_err());
}

#[test]
fn hard_link_upper_and_lower_targets_share_upper_inodes() {
    let fixture = fixture(MountFlags::empty());
    let file = fixture.root.create("file", Mode::new(0o644)).unwrap();
    file.write(0, b"payload").unwrap();
    fixture.root.hard_link("hard", &file).unwrap();
    let hard = fixture.root.lookup("hard").unwrap();
    assert_eq!(hard.ino(), file.ino());
    assert_eq!(hard.nlink(), 2);
    assert_eq!(file.nlink(), 2);
    let mut buffer = [0u8; 7];
    assert_eq!(hard.read(0, &mut buffer).unwrap(), 7);
    assert_eq!(&buffer, b"payload");

    let hello = fixture.root.lookup("hello.txt").unwrap();
    fixture.root.hard_link("hello-hard", &hello).unwrap();
    let upper_hello = fixture.upper.lookup("hello.txt").unwrap();
    let upper_hard = fixture.upper.lookup("hello-hard").unwrap();
    assert_eq!(upper_hello.cache_id(), upper_hard.cache_id());
    assert_eq!(upper_hello.nlink(), 2);
    assert_eq!(upper_hard.nlink(), 2);
    assert_eq!(fixture.lower.lookup("hello.txt").unwrap().nlink(), 1);
    assert!(fixture.lower.lookup("hello-hard").is_err());

    fixture.root.unlink("hello-hard").unwrap();
    assert_eq!(fixture.upper.lookup("hello.txt").unwrap().nlink(), 1);
    assert!(fixture.upper.lookup("hello-hard").is_err());
}

#[test]
fn hard_link_rejects_existing_directories_and_restores_whiteouts() {
    let fixture = fixture(MountFlags::empty());
    let file = fixture.root.create("file", Mode::new(0o644)).unwrap();
    assert_eq!(
        fixture.root.hard_link("hello.txt", &file).err().unwrap(),
        KernelError::AlreadyExists
    );
    let dir = fixture.root.lookup("dir").unwrap();
    assert_eq!(
        fixture.root.hard_link("dir-hard", &dir).err().unwrap(),
        KernelError::Abi(Errno::EPERM)
    );
    assert_eq!(
        fixture.root.hard_link(".wh.bad", &file).err().unwrap(),
        KernelError::InvalidArgument
    );
    assert_eq!(
        fixture.root.hard_link("", &file).err().unwrap(),
        KernelError::InvalidArgument
    );

    // A whiteout hides a lower entry; linking over it replaces the whiteout.
    fixture.root.unlink("hello.txt").unwrap();
    assert!(fixture.upper.lookup(".wh.hello.txt").is_ok());
    fixture.root.hard_link("hello.txt", &file).unwrap();
    assert!(fixture.upper.lookup(".wh.hello.txt").is_err());
    let linked = fixture.root.lookup("hello.txt").unwrap();
    assert_eq!(linked.ino(), file.ino());
    assert_eq!(linked.nlink(), 2);
    assert!(fixture.lower.lookup("hello.txt").is_ok());

    // Ghost (upper entry plus whiteout) reports EEXIST and keeps the whiteout.
    fixture.upper.create("ghost", Mode::new(0o644)).unwrap();
    fixture
        .upper
        .create(".wh.ghost", Mode::new(WHITEOUT_MODE))
        .unwrap();
    assert_eq!(
        fixture.root.lookup("ghost").err().unwrap(),
        KernelError::NotFound
    );
    assert_eq!(
        fixture.root.hard_link("ghost", &file).err().unwrap(),
        KernelError::AlreadyExists
    );
    assert!(fixture.upper.lookup(".wh.ghost").is_ok());
    assert!(fixture.upper.lookup("ghost").is_ok());
}

#[test]
fn hard_link_rejects_cross_device_and_readonly_targets() {
    let fixture = fixture(MountFlags::empty());
    let other_lower_fs = Tmpfs::new();
    let other_upper_fs = Tmpfs::new();
    let other_work_fs = Tmpfs::new();
    let other = OverlayFs::new(
        other_lower_fs.root(),
        other_upper_fs.root(),
        other_work_fs.root(),
    )
    .unwrap();
    let other_root = other.mount("overlay", MountFlags::empty()).unwrap();
    let other_file = other_root.create("other", Mode::new(0o644)).unwrap();
    other_file.write(0, b"other").unwrap();
    assert_eq!(
        fixture.root.hard_link("cross", &other_file).err().unwrap(),
        KernelError::Abi(Errno::EXDEV)
    );
    assert!(fixture.upper.lookup("cross").is_err());
    assert!(fixture.upper.lookup(".wh.cross").is_err());

    let readonly = self::fixture(MountFlags::RDONLY);
    let hello = readonly.root.lookup("hello.txt").unwrap();
    assert_eq!(
        readonly.root.hard_link("hard", &hello).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
}

#[test]
fn rename_file_within_and_across_directories() {
    let fixture = fixture(MountFlags::empty());
    let file = fixture.root.create("new.txt", Mode::new(0o644)).unwrap();
    file.write(0, b"renamed").unwrap();

    let taken = fixture.root.take_child("new.txt").unwrap();
    assert!(fixture.upper.lookup("new.txt").is_err());
    fixture.root.put_child("moved", Arc::clone(&taken)).unwrap();
    taken.set_parent(fixture.root.ino()).unwrap();
    assert_eq!(
        fixture.root.lookup("new.txt").err().unwrap(),
        KernelError::NotFound
    );
    let moved = fixture.root.lookup("moved").unwrap();
    let mut buffer = [0u8; 7];
    assert_eq!(moved.read(0, &mut buffer).unwrap(), 7);
    assert_eq!(&buffer, b"renamed");
    assert_eq!(moved.nlink(), 1);

    let dir = fixture.root.lookup("dir").unwrap();
    let taken = fixture.root.take_child("moved").unwrap();
    dir.put_child("renamed", Arc::clone(&taken)).unwrap();
    taken.set_parent(dir.ino()).unwrap();
    assert_eq!(
        fixture.root.lookup("moved").err().unwrap(),
        KernelError::NotFound
    );
    let renamed = dir.lookup("renamed").unwrap();
    let mut buffer = [0u8; 7];
    assert_eq!(renamed.read(0, &mut buffer).unwrap(), 7);
    assert_eq!(&buffer, b"renamed");
    assert!(
        fixture
            .upper
            .lookup("dir")
            .unwrap()
            .lookup("renamed")
            .is_ok()
    );
}

#[test]
fn rename_lower_only_file_creates_whiteout_and_preserves_lower() {
    let fixture = fixture(MountFlags::empty());
    let dir = fixture.root.lookup("dir").unwrap();
    let taken = fixture.root.take_child("hello.txt").unwrap();
    assert!(fixture.upper.lookup("hello.txt").is_err());
    assert!(fixture.upper.lookup(".wh.hello.txt").is_ok());
    assert_eq!(
        fixture.root.lookup("hello.txt").err().unwrap(),
        KernelError::NotFound
    );

    dir.put_child("moved", Arc::clone(&taken)).unwrap();
    taken.set_parent(dir.ino()).unwrap();
    let moved = dir.lookup("moved").unwrap();
    let mut buffer = [0u8; 19];
    assert_eq!(moved.read(0, &mut buffer).unwrap(), 19);
    assert_eq!(&buffer, b"hello from overlay\n");

    let lower_hello = fixture.lower.lookup("hello.txt").unwrap();
    let mut lower_buffer = [0u8; 19];
    assert_eq!(lower_hello.read(0, &mut lower_buffer).unwrap(), 19);
    assert_eq!(&lower_buffer, b"hello from overlay\n");
    assert_eq!(lower_hello.nlink(), 1);
    assert!(fixture.upper.lookup(".wh.hello.txt").is_ok());
}

#[test]
fn rename_replaces_a_lower_destination() {
    let fixture = fixture(MountFlags::empty());
    let source = fixture.root.create("source", Mode::new(0o644)).unwrap();
    source.write(0, b"upper").unwrap();
    let taken = fixture.root.take_child("source").unwrap();

    // Mirrors the VFS rename sequence: unlink the merged destination first,
    // then insert the detached source under the new name.
    fixture.root.unlink("hello.txt").unwrap();
    assert!(fixture.upper.lookup(".wh.hello.txt").is_ok());
    fixture
        .root
        .put_child("hello.txt", Arc::clone(&taken))
        .unwrap();
    assert!(fixture.upper.lookup(".wh.hello.txt").is_err());

    let hello = fixture.root.lookup("hello.txt").unwrap();
    let mut buffer = [0u8; 5];
    assert_eq!(hello.read(0, &mut buffer).unwrap(), 5);
    assert_eq!(&buffer, b"upper");
    assert_eq!(fixture.lower.lookup("hello.txt").unwrap().size(), 19);
}

#[test]
fn rename_rollback_restores_the_source_when_destination_exists() {
    let fixture = fixture(MountFlags::empty());
    let source = fixture.root.create("source", Mode::new(0o644)).unwrap();
    source.write(0, b"source").unwrap();
    fixture.upper.create("occupied", Mode::new(0o644)).unwrap();

    let taken = fixture.root.take_child("source").unwrap();
    assert_eq!(
        fixture
            .root
            .put_child("occupied", Arc::clone(&taken))
            .err()
            .unwrap(),
        KernelError::AlreadyExists
    );
    assert!(fixture.upper.lookup("source").is_err());
    fixture
        .root
        .put_child("source", Arc::clone(&taken))
        .unwrap();
    let restored = fixture.root.lookup("source").unwrap();
    let mut buffer = [0u8; 6];
    assert_eq!(restored.read(0, &mut buffer).unwrap(), 6);
    assert_eq!(&buffer, b"source");
}

#[test]
fn rename_directory_and_readonly_mutations_are_rejected() {
    let fixture = fixture(MountFlags::empty());
    assert_eq!(
        fixture.root.take_child("dir").err().unwrap(),
        KernelError::Abi(Errno::EXDEV)
    );
    assert!(fixture.upper.lookup(".wh.dir").is_err());
    assert!(fixture.upper.lookup("dir").is_err());
    assert!(fixture.root.lookup("dir").is_ok());

    fixture.root.mkdir("upperdir", Mode::new(0o755)).unwrap();
    assert_eq!(
        fixture.root.take_child("upperdir").err().unwrap(),
        KernelError::Abi(Errno::EXDEV)
    );
    assert!(fixture.root.lookup("upperdir").is_ok());
    assert_eq!(
        fixture.root.take_child("missing").err().unwrap(),
        KernelError::NotFound
    );

    let readonly = self::fixture(MountFlags::RDONLY);
    let hello = readonly.root.lookup("hello.txt").unwrap();
    assert_eq!(
        readonly.root.take_child("hello.txt").err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
    assert_eq!(
        readonly.root.put_child("x", hello).err().unwrap(),
        KernelError::Abi(Errno::EROFS)
    );
}

#[test]
fn take_child_rolls_back_when_the_old_name_cannot_be_whiteouted() {
    let fixture = fixture(MountFlags::empty());
    let mut long = String::new();
    while long.len() < path::MAX_NAME_LEN - 2 {
        long.push('x');
    }
    let lower_long = fixture.lower.create(&long, Mode::new(0o644)).unwrap();
    lower_long.write(0, b"long").unwrap();

    assert_eq!(
        fixture.root.take_child(&long).err().unwrap(),
        KernelError::Abi(Errno::ENAMETOOLONG)
    );
    // The taken upper entry was put back; the merged view still resolves it
    // and the lower layer was never modified.
    let upper_long = fixture.upper.lookup(&long).unwrap();
    assert_eq!(upper_long.size(), 4);
    let mut buffer = [0u8; 4];
    assert_eq!(
        fixture
            .root
            .lookup(&long)
            .unwrap()
            .read(0, &mut buffer)
            .unwrap(),
        4
    );
    assert_eq!(&buffer, b"long");
    assert_eq!(fixture.lower.lookup(&long).unwrap().size(), 4);
}

#[test]
fn put_child_materializes_overlay_sources() {
    let fixture = fixture(MountFlags::empty());
    let hello = fixture.root.lookup("hello.txt").unwrap();
    let dir = fixture.root.lookup("dir").unwrap();
    dir.put_child("moved", hello).unwrap();

    // The source was materialized in its old parent before insertion.
    assert!(fixture.upper.lookup("hello.txt").is_ok());
    let moved = dir.lookup("moved").unwrap();
    let mut buffer = [0u8; 19];
    assert_eq!(moved.read(0, &mut buffer).unwrap(), 19);
    assert_eq!(&buffer, b"hello from overlay\n");
    assert_eq!(fixture.lower.lookup("hello.txt").unwrap().size(), 19);
}

#[test]
fn put_child_rejects_cross_device_sources() {
    let fixture = fixture(MountFlags::empty());
    let other_lower_fs = Tmpfs::new();
    let other_upper_fs = Tmpfs::new();
    let other_work_fs = Tmpfs::new();
    let other = OverlayFs::new(
        other_lower_fs.root(),
        other_upper_fs.root(),
        other_work_fs.root(),
    )
    .unwrap();
    let other_root = other.mount("overlay", MountFlags::empty()).unwrap();
    let other_file = other_root.create("other", Mode::new(0o644)).unwrap();

    assert_eq!(
        fixture.root.put_child("cross", other_file).err().unwrap(),
        KernelError::Abi(Errno::EXDEV)
    );
    assert!(fixture.upper.lookup("cross").is_err());
    assert!(fixture.upper.lookup(".wh.cross").is_err());
}

#[test]
fn set_parent_delegates_to_the_upper_inode() {
    let fixture = fixture(MountFlags::empty());
    let dir = fixture.root.lookup("dir").unwrap();
    dir.materialize_upper().unwrap();
    dir.set_parent(Ino::new(99)).unwrap();
    let upper_dir = fixture.upper.lookup("dir").unwrap();
    let parent = upper_dir
        .readdir()
        .unwrap()
        .into_iter()
        .find(|entry| entry.name == "..")
        .unwrap();
    assert_eq!(parent.ino, Ino::new(99));

    // A lower-only inode has no upper and does not need a copy-up to accept
    // the parent update.
    let hello = fixture.root.lookup("hello.txt").unwrap();
    hello.set_parent(Ino::new(7)).unwrap();
    assert!(fixture.upper.lookup("hello.txt").is_err());
}
