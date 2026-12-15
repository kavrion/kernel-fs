use super::*;
use kernel_abi::types::Mode;

use crate::tmpfs::Tmpfs;
use crate::vfs::FileType;

fn mount_at(target: &str) -> MountPoint {
    let fs = Tmpfs::new();
    MountPoint::new(target, fs.root(), MountFlags::empty(), "tmpfs").unwrap()
}

fn namespace_with_root() -> MountNamespace {
    let mut namespace = MountNamespace::new();
    namespace
        .mount_fs("/", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    namespace.mount(mount_at("/mnt")).unwrap();
    namespace
}

fn has_exact_mount(namespace: &MountNamespace, target: &str) -> bool {
    namespace
        .mounts()
        .iter()
        .any(|mount| mount.target() == target)
}

#[test]
fn flags_compose() {
    let flags = MountFlags::RDONLY | MountFlags::NOEXEC;
    assert!(flags.contains(MountFlags::RDONLY));
    assert!(flags.contains(MountFlags::NOEXEC));
    assert!(!flags.contains(MountFlags::NOSUID));
    assert_eq!(flags.bits(), 0b1001);
}

#[test]
fn covers_exact_and_children() {
    let root = mount_at("/");
    assert!(root.covers("/"));
    assert!(root.covers("/anything"));

    let mnt = mount_at("/mnt");
    assert!(mnt.covers("/mnt"));
    assert!(mnt.covers("/mnt/a/b"));
    assert!(!mnt.covers("/mntx"));
    assert!(!mnt.covers("/"));
}

#[test]
fn rejects_relative_targets() {
    let fs = Tmpfs::new();
    assert_eq!(
        MountPoint::new("mnt", fs.root(), MountFlags::empty(), "tmpfs")
            .err()
            .unwrap(),
        KernelError::InvalidArgument
    );
}

#[test]
fn mount_ids_are_unique_and_nonzero() {
    let first = mount_at("/");
    let second = mount_at("/mnt");
    let third = mount_at("/mnt/nested");
    assert_ne!(first.id(), 0);
    assert_ne!(first.id(), second.id());
    assert_ne!(second.id(), third.id());
    assert_ne!(first.id(), third.id());
    assert_eq!(first.clone().id(), first.id());
}

#[test]
fn covering_mount_prefers_the_longest_target() {
    let root = mount_at("/");
    let mnt = mount_at("/mnt");
    let nested = mount_at("/mnt/a/b");
    let mounts = [root.clone(), mnt.clone(), nested.clone()];

    assert_eq!(
        covering_mount(&mounts, "/hello").map(MountPoint::id),
        Some(root.id())
    );
    assert_eq!(
        covering_mount(&mounts, "/mnt").map(MountPoint::id),
        Some(mnt.id())
    );
    assert_eq!(
        covering_mount(&mounts, "/mnt/file").map(MountPoint::id),
        Some(mnt.id())
    );
    assert_eq!(
        covering_mount(&mounts, "/mnt/a/b/c").map(MountPoint::id),
        Some(nested.id())
    );
    assert_eq!(
        covering_mount(&mounts, "/mnt/a/bc").map(MountPoint::id),
        Some(mnt.id())
    );
    assert_eq!(mount_id_for_path(&mounts, "/mnt/a/b"), Some(nested.id()));
    assert_eq!(mount_id_for_path(&mounts, "/missing"), Some(root.id()));
    assert_eq!(mount_id_for_path(&[], "/"), None);
}

#[test]
fn bind_at_clones_the_root_with_a_new_identity() {
    let source = mount_at("/mnt");
    let bound = source.bind_at("/copy").unwrap();
    assert_ne!(bound.id(), source.id());
    assert!(Arc::ptr_eq(bound.root(), source.root()));
    assert_eq!(bound.flags(), source.flags());
    assert_eq!(bound.fs_name(), source.fs_name());
    assert_eq!(bound.target(), "/copy");
}

#[test]
fn moved_to_keeps_the_mount_identity() {
    let source = mount_at("/mnt");
    let id = source.id();
    let moved = source.moved_to("/new").unwrap();
    assert_eq!(moved.id(), id);
    assert_eq!(moved.target(), "/new");
}

#[test]
fn mutable_flags_cover_the_remountable_set() {
    assert!(MountFlags::MUTABLE.contains(MountFlags::RDONLY));
    assert!(MountFlags::MUTABLE.contains(MountFlags::NOSUID));
    assert!(MountFlags::MUTABLE.contains(MountFlags::NODEV));
    assert!(MountFlags::MUTABLE.contains(MountFlags::NOEXEC));
    assert!(MountFlags::MUTABLE.contains(MountFlags::RELATIME));
    assert!(MountFlags::MUTABLE.contains(MountFlags::NOATIME));
    assert!(MountFlags::MUTABLE.contains(MountFlags::NODIRATIME));
    assert!(MountFlags::MUTABLE.contains(MountFlags::SYNCHRONOUS));
    assert!(MountFlags::MUTABLE.contains(MountFlags::MANDLOCK));
    let flags = MountFlags::RDONLY | MountFlags::NOEXEC;
    assert_eq!(flags.without(MountFlags::RDONLY), MountFlags::NOEXEC);
}

#[test]
fn path_covers_respects_component_boundaries() {
    assert!(path_covers("/", "/anything"));
    assert!(path_covers("/mnt", "/mnt"));
    assert!(path_covers("/mnt", "/mnt/a"));
    assert!(!path_covers("/mnt", "/mntx"));
    assert!(!path_covers("/mnt", "/"));
}

#[test]
fn namespace_tracks_parent_and_children() {
    let mut namespace = namespace_with_root();
    namespace
        .mount_fs("/mnt/sub", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    let root_id = namespace.covering_mount("/").map(MountPoint::id).unwrap();
    let mnt_id = namespace
        .covering_mount("/mnt")
        .map(MountPoint::id)
        .unwrap();
    let sub_id = namespace
        .covering_mount("/mnt/sub")
        .map(MountPoint::id)
        .unwrap();

    assert_eq!(
        namespace.parent_of(mnt_id).map(MountPoint::id),
        Some(root_id)
    );
    assert_eq!(
        namespace.parent_of(sub_id).map(MountPoint::id),
        Some(mnt_id)
    );
    assert_eq!(namespace.parent_of(root_id).map(MountPoint::id), None);
    let children: Vec<u64> = namespace
        .children_of(mnt_id)
        .iter()
        .map(|mount| mount.id())
        .collect();
    assert!(children.contains(&sub_id));
}

#[test]
fn namespace_unshare_isolates_mount_table() {
    let original = namespace_with_root();
    let mut clone = original.unshare();
    clone
        .mount_fs("/tmp", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    assert!(has_exact_mount(&clone, "/tmp"));
    assert!(!has_exact_mount(&original, "/tmp"));

    clone.umount("/mnt").unwrap();
    assert!(!has_exact_mount(&clone, "/mnt"));
    assert!(has_exact_mount(&original, "/mnt"));

    // Binding and moving inside the clone do not leak.
    clone
        .covering_mount("/")
        .unwrap()
        .root()
        .mkdir("bound", Mode::new(0o755))
        .unwrap();
    clone
        .bind_mount("/", "/bound", false, MountFlags::RDONLY)
        .unwrap();
    assert!(!has_exact_mount(&original, "/bound"));
    assert_eq!(
        clone
            .mount_by_id(clone.covering_mount("/bound").unwrap().id())
            .map(|mount| mount.flags()),
        Some(MountFlags::RDONLY)
    );
}

#[test]
fn propagation_is_a_validated_noop() {
    let mut namespace = namespace_with_root();
    for propagation in [
        MountPropagation::Shared,
        MountPropagation::Slave,
        MountPropagation::Private,
        MountPropagation::Unbindable,
    ] {
        namespace.set_propagation("/mnt", propagation).unwrap();
        assert_eq!(
            namespace.propagation("/mnt").unwrap(),
            MountPropagation::Private
        );
    }
    // The table is unchanged by propagation requests.
    let before: Vec<u64> = namespace.mounts().iter().map(MountPoint::id).collect();
    namespace
        .set_propagation("/", MountPropagation::Shared)
        .unwrap();
    let after: Vec<u64> = namespace.mounts().iter().map(MountPoint::id).collect();
    assert_eq!(before, after);
    assert_eq!(
        namespace
            .set_propagation("/missing", MountPropagation::Private)
            .err(),
        Some(KernelError::NotFound)
    );
    assert_eq!(
        namespace
            .set_propagation("relative", MountPropagation::Private)
            .err(),
        Some(KernelError::InvalidArgument)
    );
}

#[test]
fn registry_keeps_initial_namespace_and_clones_it() {
    let mut registry = MountNamespaceRegistry::new();
    let mut initial = namespace_with_root();
    initial
        .mount_fs("/init", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    let previous = registry.replace_initial(initial);
    assert!(previous.mounts().is_empty());

    let mut first = registry.initial_clone();
    let second = registry.initial();
    assert!(has_exact_mount(&first, "/init"));
    assert!(has_exact_mount(second, "/init"));
    first
        .mount_fs("/clone-only", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    assert!(!has_exact_mount(registry.initial(), "/clone-only"));
    assert!(has_exact_mount(&registry.unshare(), "/init"));
}

#[test]
fn global_initial_namespace_snapshot_roundtrips() {
    let previous = set_initial_namespace(namespace_with_root());
    let snapshot = initial_namespace();
    assert_eq!(snapshot.mounts().len(), 2);
    assert!(has_exact_mount(&snapshot, "/mnt"));
    let cloned = unshare_mount_namespace();
    assert_eq!(cloned.mounts().len(), 2);
    let restored = install_initial_namespace(previous);
    assert_eq!(restored.mounts().len(), 2);
}

#[test]
fn namespace_mount_fs_with_data_applies_tmpfs_options() {
    let mut namespace = MountNamespace::new();
    namespace
        .mount_fs("/", &Tmpfs::new(), "tmpfs", MountFlags::empty())
        .unwrap();
    namespace
        .mount_fs_with_data(
            "/tmp",
            &Tmpfs::new(),
            "tmpfs",
            MountFlags::empty(),
            "mode=1777",
        )
        .unwrap();
    let root = namespace.covering_mount("/tmp").unwrap().root().clone();
    assert_eq!(root.file_type(), FileType::Dir);
    assert_eq!(root.mode().get() & 0o7777, 0o1777);
}
