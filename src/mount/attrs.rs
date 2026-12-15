//! Linux `MOUNT_ATTR_*` translation for `fsmount(2)` and `mount_setattr(2)`.
//!
//! `kernel-abi` exposes the attribute bit values; this module maps them to the
//! internal [`MountFlags`] and applies `mount_setattr` style `set`/`clear`
//! updates. Linux has no separate `_CLR` constants: clearing uses the same
//! attribute bit values in a second mask. `MOUNT_ATTR_NOSYMFOLLOW` is accepted
//! and ignored because the flat VFS has no per-mount symlink-follow flag, and
//! `MOUNT_ATTR_IDMAP` is rejected until user namespaces exist.

use kernel_abi::Errno;
use kernel_abi::mount as mount_abi;
use kernel_core::{KernelError, KernelResult};

use super::MountFlags;

const SUPPORTED_ATTRS: u32 = mount_abi::MOUNT_ATTR_RDONLY
    | mount_abi::MOUNT_ATTR_NOSUID
    | mount_abi::MOUNT_ATTR_NODEV
    | mount_abi::MOUNT_ATTR_NOEXEC
    | mount_abi::MOUNT_ATTR_ATIME
    | mount_abi::MOUNT_ATTR_NODIRATIME
    | mount_abi::MOUNT_ATTR_NOSYMFOLLOW;

fn validate_set_atime(attrs: u32) -> KernelResult<()> {
    let atime = attrs & mount_abi::MOUNT_ATTR_ATIME;
    if atime == 0
        || atime == mount_abi::MOUNT_ATTR_NOATIME
        || atime == mount_abi::MOUNT_ATTR_STRICTATIME
    {
        Ok(())
    } else {
        Err(KernelError::Abi(Errno::EINVAL))
    }
}

fn validate_clear_atime(attrs: u32) -> KernelResult<()> {
    let atime = attrs & mount_abi::MOUNT_ATTR_ATIME;
    let leaf = mount_abi::MOUNT_ATTR_NOATIME | mount_abi::MOUNT_ATTR_STRICTATIME;
    if atime == 0
        || atime == leaf
        || atime == mount_abi::MOUNT_ATTR_NOATIME
        || atime == mount_abi::MOUNT_ATTR_STRICTATIME
        || atime == mount_abi::MOUNT_ATTR_ATIME
    {
        Ok(())
    } else {
        Err(KernelError::Abi(Errno::EINVAL))
    }
}

/// Validate a single `MOUNT_ATTR_*` attribute mask.
///
/// Unknown bits and `MOUNT_ATTR_IDMAP` fail with `EINVAL`; mutually exclusive
/// atime values likewise fail with `EINVAL`.
pub fn validate_mount_attrs(attrs: u32) -> KernelResult<()> {
    if attrs & !SUPPORTED_ATTRS != 0 {
        return Err(KernelError::Abi(Errno::EINVAL));
    }
    validate_set_atime(attrs)
}

/// Translate a `fsmount(2)` attribute mask into internal mount flags.
///
/// The absence of `NOATIME`/`STRICTATIME` selects `RELATIME`, matching the
/// kernel's existing `mount_flags_from_attr` behavior.
pub fn flags_from_mount_attrs(attrs: u32) -> KernelResult<MountFlags> {
    validate_mount_attrs(attrs)?;
    let mut flags = MountFlags::empty();
    if attrs & mount_abi::MOUNT_ATTR_RDONLY != 0 {
        flags |= MountFlags::RDONLY;
    }
    if attrs & mount_abi::MOUNT_ATTR_NOSUID != 0 {
        flags |= MountFlags::NOSUID;
    }
    if attrs & mount_abi::MOUNT_ATTR_NODEV != 0 {
        flags |= MountFlags::NODEV;
    }
    if attrs & mount_abi::MOUNT_ATTR_NOEXEC != 0 {
        flags |= MountFlags::NOEXEC;
    }
    if attrs & mount_abi::MOUNT_ATTR_NODIRATIME != 0 {
        flags |= MountFlags::NODIRATIME;
    }
    if attrs & mount_abi::MOUNT_ATTR_NOATIME != 0 {
        flags |= MountFlags::NOATIME;
    } else if attrs & mount_abi::MOUNT_ATTR_STRICTATIME == 0 {
        flags |= MountFlags::RELATIME;
    }
    Ok(flags)
}

/// Requested attribute delta for `mount_setattr(2)`.
///
/// `set` and `clear` carry the same `MOUNT_ATTR_*` bit values; the two masks
/// must be disjoint. Setting `MOUNT_ATTR_NOATIME` or `MOUNT_ATTR_STRICTATIME`
/// selects that atime mode; clearing any atime bit resets the mount to
/// `RELATIME` unless `set` also chooses a mode. `NOATIME` and `STRICTATIME`
/// cannot be combined in `set`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MountAttrUpdate {
    pub set: u32,
    pub clear: u32,
}

impl MountAttrUpdate {
    pub const fn new(set: u32, clear: u32) -> Self {
        Self { set, clear }
    }

    /// Validate the update masks.
    pub fn validate(self) -> KernelResult<()> {
        if self.set & self.clear != 0 {
            return Err(KernelError::Abi(Errno::EINVAL));
        }
        if (self.set | self.clear) & !SUPPORTED_ATTRS != 0 {
            return Err(KernelError::Abi(Errno::EINVAL));
        }
        validate_set_atime(self.set)?;
        validate_clear_atime(self.clear)
    }

    /// Apply this update to `current`, preserving unrelated flags such as
    /// `SYNCHRONOUS` and `MANDLOCK`.
    pub fn apply(self, current: MountFlags) -> KernelResult<MountFlags> {
        apply_mount_attr_update(current, self.set, self.clear)
    }
}

/// Apply a `mount_setattr(2)` attribute update to `current`.
pub fn apply_mount_attr_update(
    current: MountFlags,
    set: u32,
    clear: u32,
) -> KernelResult<MountFlags> {
    let update = MountAttrUpdate::new(set, clear);
    update.validate()?;

    let mut clear_flags = MountFlags::empty();
    for (attr, flag) in [
        (mount_abi::MOUNT_ATTR_RDONLY, MountFlags::RDONLY),
        (mount_abi::MOUNT_ATTR_NOSUID, MountFlags::NOSUID),
        (mount_abi::MOUNT_ATTR_NODEV, MountFlags::NODEV),
        (mount_abi::MOUNT_ATTR_NOEXEC, MountFlags::NOEXEC),
        (mount_abi::MOUNT_ATTR_NODIRATIME, MountFlags::NODIRATIME),
    ] {
        if clear & attr != 0 {
            clear_flags |= flag;
        }
    }
    let mut next = current.without(clear_flags);

    if clear & mount_abi::MOUNT_ATTR_ATIME != 0 {
        next = next
            .without(MountFlags::NOATIME | MountFlags::RELATIME)
            .union(MountFlags::RELATIME);
    }
    if set & mount_abi::MOUNT_ATTR_NOATIME != 0 {
        next = next
            .without(MountFlags::RELATIME | MountFlags::NOATIME)
            .union(MountFlags::NOATIME);
    } else if set & mount_abi::MOUNT_ATTR_STRICTATIME != 0 {
        next = next.without(MountFlags::RELATIME | MountFlags::NOATIME);
    }

    let mut set_flags = MountFlags::empty();
    for (attr, flag) in [
        (mount_abi::MOUNT_ATTR_RDONLY, MountFlags::RDONLY),
        (mount_abi::MOUNT_ATTR_NOSUID, MountFlags::NOSUID),
        (mount_abi::MOUNT_ATTR_NODEV, MountFlags::NODEV),
        (mount_abi::MOUNT_ATTR_NOEXEC, MountFlags::NOEXEC),
        (mount_abi::MOUNT_ATTR_NODIRATIME, MountFlags::NODIRATIME),
    ] {
        if set & attr != 0 {
            set_flags |= flag;
        }
    }
    Ok(next.union(set_flags))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attrs_translate_to_mount_flags() {
        let attrs = mount_abi::MOUNT_ATTR_RDONLY
            | mount_abi::MOUNT_ATTR_NOSUID
            | mount_abi::MOUNT_ATTR_NODEV
            | mount_abi::MOUNT_ATTR_NOEXEC
            | mount_abi::MOUNT_ATTR_NOATIME
            | mount_abi::MOUNT_ATTR_NODIRATIME;
        let flags = flags_from_mount_attrs(attrs).unwrap();
        assert_eq!(
            flags,
            MountFlags::RDONLY
                | MountFlags::NOSUID
                | MountFlags::NODEV
                | MountFlags::NOEXEC
                | MountFlags::NOATIME
                | MountFlags::NODIRATIME
        );
        assert_eq!(flags_from_mount_attrs(0).unwrap(), MountFlags::RELATIME);
        assert_eq!(
            flags_from_mount_attrs(mount_abi::MOUNT_ATTR_STRICTATIME).unwrap(),
            MountFlags::empty()
        );
        assert!(flags_from_mount_attrs(mount_abi::MOUNT_ATTR_NOSYMFOLLOW).is_ok());
    }

    #[test]
    fn invalid_attributes_are_rejected() {
        for attrs in [
            mount_abi::MOUNT_ATTR_IDMAP,
            0x100,
            mount_abi::MOUNT_ATTR_NOATIME | mount_abi::MOUNT_ATTR_STRICTATIME,
            0x40,
        ] {
            assert_eq!(
                flags_from_mount_attrs(attrs).err(),
                Some(KernelError::Abi(Errno::EINVAL)),
                "{attrs:#x}"
            );
        }
    }

    #[test]
    fn update_sets_and_clears_attributes() {
        let current = MountFlags::NOEXEC | MountFlags::MANDLOCK | MountFlags::RELATIME;
        let update = MountAttrUpdate::new(
            mount_abi::MOUNT_ATTR_RDONLY | mount_abi::MOUNT_ATTR_NODEV,
            mount_abi::MOUNT_ATTR_NOEXEC,
        );
        let next = update.apply(current).unwrap();
        assert!(next.contains(MountFlags::RDONLY));
        assert!(next.contains(MountFlags::NODEV));
        assert!(!next.contains(MountFlags::NOEXEC));
        assert!(next.contains(MountFlags::MANDLOCK));
        assert!(next.contains(MountFlags::RELATIME));
        assert_eq!(update.validate(), Ok(()));
        assert_eq!(
            MountAttrUpdate::new(mount_abi::MOUNT_ATTR_RDONLY, mount_abi::MOUNT_ATTR_RDONLY)
                .apply(current)
                .err(),
            Some(KernelError::Abi(Errno::EINVAL))
        );
        assert_eq!(
            MountAttrUpdate::new(0x8000, 0).apply(current).err(),
            Some(KernelError::Abi(Errno::EINVAL))
        );
    }

    #[test]
    fn atime_modes_set_and_clear() {
        let relatime = MountFlags::RELATIME;
        let noatime = MountAttrUpdate::new(mount_abi::MOUNT_ATTR_NOATIME, 0)
            .apply(relatime)
            .unwrap();
        assert!(noatime.contains(MountFlags::NOATIME));
        assert!(!noatime.contains(MountFlags::RELATIME));

        let strict = MountAttrUpdate::new(mount_abi::MOUNT_ATTR_STRICTATIME, 0)
            .apply(noatime)
            .unwrap();
        assert!(!strict.contains(MountFlags::NOATIME));
        assert!(!strict.contains(MountFlags::RELATIME));

        let back_relatime = MountAttrUpdate::new(0, mount_abi::MOUNT_ATTR_ATIME)
            .apply(strict)
            .unwrap();
        assert!(back_relatime.contains(MountFlags::RELATIME));
        assert!(!back_relatime.contains(MountFlags::NOATIME));

        assert_eq!(
            MountAttrUpdate::new(
                mount_abi::MOUNT_ATTR_NOATIME | mount_abi::MOUNT_ATTR_STRICTATIME,
                0
            )
            .validate()
            .err(),
            Some(KernelError::Abi(Errno::EINVAL))
        );
    }
}
