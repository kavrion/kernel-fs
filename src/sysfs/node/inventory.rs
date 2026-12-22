//! Inode layout and directory helpers for synthetic sysfs nodes.

use super::*;

pub(super) fn parse_dev_number(name: &str) -> Option<(u32, u32)> {
    let (major, minor) = name.split_once(':')?;
    if major.is_empty() || minor.is_empty() {
        return None;
    }
    let major = major.parse().ok()?;
    let minor = minor.parse().ok()?;
    if name != format!("{major}:{minor}") {
        return None;
    }
    Some((major, minor))
}

/// Device directory behind one `/sys/dev` link.
///
/// The target is relative to `/sys/dev/<type>`, matching Linux and keeping the
/// link valid inside a mount snapshot or a chroot whose logical root is not
/// the global `/`.
pub(super) fn link_target(class: Class, device: &Device) -> String {
    format!(
        "../../devices/virtual/{}/{}",
        class.name(),
        device.name.as_str()
    )
}

/// Inode of one `/sys/dev/{char,block}/MAJOR:MINOR` link.
pub(super) fn dev_link_ino(class: Class, slot: usize) -> u64 {
    DEV_LINK_INO_BASE + class.index() * DEV_LINK_CLASS_STRIDE + slot as u64
}

/// Inode of one `/sys/class/<class>/<device>` link.
pub(super) fn class_link_ino(class: Class, slot: usize) -> u64 {
    CLASS_LINK_INO_BASE + class.index() * CLASS_LINK_CLASS_STRIDE + slot as u64
}

/// List the `MAJOR:MINOR` links of `classes`, sorted and deduplicated.
///
/// Numbers are unique per class in the lab model, but a live block registry can
/// theoretically collide with a fallback entry; the first device in class
/// order wins so the directory never repeats a name.
pub(super) fn push_dev_links(entries: &mut Vec<DirEntry>, classes: &[Class]) {
    let mut links = Vec::new();
    for class in classes {
        for (slot, device) in class.devices().iter().enumerate() {
            if let Some((major, minor)) = device.kind.numbers() {
                links.push((major, minor, *class, slot));
            }
        }
    }
    links.sort_by_key(|(major, minor, _, _)| (*major, *minor));
    links.dedup_by_key(|(major, minor, _, _)| (*major, *minor));
    for (major, minor, class, slot) in links {
        entries.push(entry(
            &format!("{major}:{minor}"),
            dev_link_ino(class, slot),
            FileType::Symlink,
        ));
    }
}

pub(super) fn device_ino(class: Class, slot: usize) -> u64 {
    class.device_ino_base() + slot as u64 * class.device_ino_stride()
}

pub(super) fn input_subdir_ino(slot: usize, subdir: Subdir) -> u64 {
    INPUT_SUB_INO_BASE
        + slot as u64 * INPUT_SUB_INO_STRIDE
        + subdir.index() * INPUT_SUBDIR_INO_STRIDE
}

pub(super) fn drm_parent_ino(slot: usize) -> u64 {
    DRM_PARENT_INO_BASE + slot as u64 * DRM_PARENT_INO_STRIDE
}

pub(super) fn entry(name: &str, ino: u64, file_type: FileType) -> DirEntry {
    DirEntry::new(String::from(name), Ino::new(ino), file_type)
}

pub(super) fn push_devices(entries: &mut Vec<DirEntry>, class: Class) {
    for (slot, device) in class.devices().iter().enumerate() {
        entries.push(entry(&device.name, device_ino(class, slot), FileType::Dir));
    }
}

pub(super) fn push_class_links(entries: &mut Vec<DirEntry>, class: Class) {
    for (slot, device) in class.devices().iter().enumerate() {
        entries.push(entry(
            &device.name,
            class_link_ino(class, slot),
            FileType::Symlink,
        ));
    }
}

pub(super) fn push_classes(entries: &mut Vec<DirEntry>, in_class: bool) {
    for class in Class::ALL {
        let ino = if in_class {
            class.class_ino()
        } else {
            class.devices_ino()
        };
        entries.push(entry(class.name(), ino, FileType::Dir));
    }
}

pub(super) fn push_dots(entries: &mut Vec<DirEntry>, ino: u64, parent: u64) {
    entries.push(entry(".", ino, FileType::Dir));
    entries.push(entry("..", parent, FileType::Dir));
}

pub(super) fn copy_out(data: &[u8], offset: u64, buf: &mut [u8]) -> usize {
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    if start >= data.len() || buf.is_empty() {
        return 0;
    }
    let count = buf.len().min(data.len() - start);
    buf[..count].copy_from_slice(&data[start..start + count]);
    count
}
