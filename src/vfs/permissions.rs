//! POSIX discretionary access control and capability checks.
//!
//! The kernel drives these helpers with the caller's filesystem IDs, effective
//! capability mask and supplementary groups. Legacy paths that have no process
//! credential use [`Credentials::root`], which preserves the historical
//! "always allowed" behavior while still applying the Linux rule that a
//! directory needs at least one execute bit before even root may search it.

use kernel_abi::Errno;
use kernel_abi::caps::{CAP_DAC_OVERRIDE, CAP_DAC_READ_SEARCH, CAP_FOWNER, CAP_LAST_CAP};
use kernel_abi::flags::OpenFlags;
use kernel_abi::types::Mode;
use kernel_core::{KernelError, KernelResult};

pub use kernel_abi::flags::AccessMode;

use super::node::{Inode, S_IFDIR, S_IFMT};

/// Maximum number of supplementary groups stored in [`Credentials`].
///
/// Mirrors the fixed-size `[u32; 32]` list used by the process credentials;
/// callers with a longer list must reject it before converting.
pub const MAX_GROUPS: usize = 32;

/// Bit mask with every capability known by the ABI, `(1 << (CAP_LAST_CAP + 1)) - 1`.
pub const ALL_CAPABILITIES: u64 = (1u64 << (CAP_LAST_CAP + 1)) - 1;

/// Permission bits used by sticky-bit directories (`S_ISVTX`).
pub const S_ISVTX: u32 = 0o1000;

/// Filesystem identity and effective capabilities of a caller.
///
/// `uid` and `gid` are the filesystem IDs (`fsuid`/`fsgid` in Linux terms)
/// used for owner and group matching; `capabilities` is a bit mask indexed by
/// the Linux capability numbers in [`kernel_abi::caps`]. `uid == 0` also gets
/// the conventional root shortcuts for read, write and directory search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Credentials {
    /// Effective filesystem user ID.
    pub uid: u32,
    /// Effective filesystem group ID.
    pub gid: u32,
    /// Supplementary groups; only the first [`Self::group_count`] entries are valid.
    pub groups: [u32; MAX_GROUPS],
    /// Number of valid entries in [`Self::groups`].
    pub group_count: u8,
    /// Effective capability bit mask.
    pub capabilities: u64,
}

impl Credentials {
    /// Conventional root credentials: all IDs zero, every known capability.
    pub const fn root() -> Self {
        Self {
            uid: 0,
            gid: 0,
            groups: [0; MAX_GROUPS],
            group_count: 0,
            capabilities: ALL_CAPABILITIES,
        }
    }

    /// Build credentials with filesystem IDs and an effective capability mask.
    pub const fn new(uid: u32, gid: u32, capabilities: u64) -> Self {
        Self {
            uid,
            gid,
            groups: [0; MAX_GROUPS],
            group_count: 0,
            capabilities,
        }
    }

    /// Replace the effective capability mask.
    pub const fn with_capabilities(mut self, capabilities: u64) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Attach supplementary groups.
    ///
    /// More than [`MAX_GROUPS`] entries is rejected with `EINVAL` instead of
    /// truncating the list.
    pub fn with_groups(mut self, groups: &[u32]) -> KernelResult<Self> {
        if groups.len() > MAX_GROUPS {
            return Err(KernelError::Abi(Errno::EINVAL));
        }
        self.groups = [0; MAX_GROUPS];
        self.groups[..groups.len()].copy_from_slice(groups);
        self.group_count = groups.len() as u8;
        Ok(self)
    }

    /// Valid supplementary groups.
    pub fn groups(&self) -> &[u32] {
        let count = usize::from(self.group_count).min(MAX_GROUPS);
        &self.groups[..count]
    }

    /// Whether the effective capability mask contains `cap`.
    pub const fn has_cap(&self, cap: u32) -> bool {
        cap <= CAP_LAST_CAP && (self.capabilities & (1u64 << cap)) != 0
    }

    /// Whether these credentials belong to the root user.
    pub const fn is_root(&self) -> bool {
        self.uid == 0
    }

    const fn dac_override(&self) -> bool {
        self.is_root() || self.has_cap(CAP_DAC_OVERRIDE)
    }

    const fn dac_read_search(&self) -> bool {
        self.dac_override() || self.has_cap(CAP_DAC_READ_SEARCH)
    }
}

impl Default for Credentials {
    fn default() -> Self {
        Self::root()
    }
}

/// Metadata subset needed for POSIX permission checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InodeMeta {
    pub mode: Mode,
    pub uid: u32,
    pub gid: u32,
}

impl InodeMeta {
    pub const fn new(mode: Mode, uid: u32, gid: u32) -> Self {
        Self { mode, uid, gid }
    }

    /// Read the permission-relevant metadata from an inode handle.
    pub fn from_inode(inode: &dyn Inode) -> Self {
        Self::new(inode.mode(), inode.uid(), inode.gid())
    }

    pub const fn is_dir(self) -> bool {
        (self.mode.get() & S_IFMT) == S_IFDIR
    }

    /// Whether this directory carries the sticky bit (`S_ISVTX`).
    pub const fn is_sticky(self) -> bool {
        self.mode.get() & S_ISVTX != 0
    }

    /// Whether `access` is granted by the POSIX owner/group/other mode bits.
    fn mode_bits_allow(self, creds: &Credentials, wanted: u32) -> bool {
        let mode = self.mode.get();
        let granted = if creds.uid == self.uid {
            (mode >> 6) & 0o7
        } else if creds.gid == self.gid || creds.groups().contains(&self.gid) {
            (mode >> 3) & 0o7
        } else {
            mode & 0o7
        };
        (granted & wanted) == wanted
    }

    /// Whether `access` is granted by capabilities or root semantics.
    fn capabilities_allow(self, creds: &Credentials, wanted: u32) -> bool {
        let mode = self.mode.get();
        let read = wanted & AccessMode::READ.0 != 0;
        let write = wanted & AccessMode::WRITE.0 != 0;
        let exec = wanted & AccessMode::EXEC.0 != 0;

        if read && !creds.dac_read_search() {
            return false;
        }
        if write && !creds.dac_override() {
            return false;
        }
        if exec {
            // Linux still requires at least one execute bit, including for
            // directory search and for root/CAP_DAC_OVERRIDE.
            if mode & 0o111 == 0 {
                return false;
            }
            let allowed = if self.is_dir() {
                creds.dac_read_search()
            } else {
                creds.dac_override()
            };
            if !allowed {
                return false;
            }
        }
        true
    }

    /// True when `creds` may perform `access` on this inode.
    pub fn may_access(self, creds: &Credentials, access: AccessMode) -> bool {
        let wanted = access.bits();
        if wanted & !0o7 != 0 {
            return false;
        }
        if wanted == 0 {
            return true;
        }
        if self.mode_bits_allow(creds, wanted) {
            return true;
        }
        self.capabilities_allow(creds, wanted)
    }

    /// Check `access` and return `EACCES` on denial or `EINVAL` for bad bits.
    pub fn check_access(self, creds: &Credentials, access: AccessMode) -> KernelResult<()> {
        if access.bits() & !0o7 != 0 {
            return Err(KernelError::InvalidArgument);
        }
        if self.may_access(creds, access) {
            Ok(())
        } else {
            Err(KernelError::Abi(Errno::EACCES))
        }
    }

    /// Check the permission implied by `open(2)` flags, including `O_TRUNC`.
    pub fn check_open(self, creds: &Credentials, flags: OpenFlags) -> KernelResult<()> {
        let access = open_access_mode(flags)?;
        self.check_access(creds, access)
    }

    /// Check creating a directory entry inside this directory (`W | X`).
    pub fn check_create(self, creds: &Credentials) -> KernelResult<()> {
        if !self.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        self.check_access(creds, AccessMode(AccessMode::WRITE.0 | AccessMode::EXEC.0))
    }

    /// Check writing to this inode; directories fail with `EISDIR`.
    pub fn check_write(self, creds: &Credentials) -> KernelResult<()> {
        if self.is_dir() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        self.check_access(creds, AccessMode::WRITE)
    }

    /// Check truncating this inode; directories fail with `EISDIR`.
    pub fn check_truncate(self, creds: &Credentials) -> KernelResult<()> {
        if self.is_dir() {
            return Err(KernelError::Abi(Errno::EISDIR));
        }
        self.check_access(creds, AccessMode::WRITE)
    }

    /// Apply the sticky-bit restriction for deleting `victim_uid` from this
    /// directory.
    ///
    /// Without `S_ISVTX` this is always allowed. With it, only the owner of
    /// the victim, the owner of the directory, root or `CAP_FOWNER` may delete
    /// or rename the entry; other callers get `EPERM`.
    pub fn check_sticky_delete(self, victim_uid: u32, creds: &Credentials) -> KernelResult<()> {
        if self.mode.get() & S_ISVTX == 0 {
            return Ok(());
        }
        if creds.uid == victim_uid
            || creds.uid == self.uid
            || creds.is_root()
            || creds.has_cap(CAP_FOWNER)
        {
            return Ok(());
        }
        Err(KernelError::Abi(Errno::EPERM))
    }

    /// Check deleting or renaming a child out of this directory: `W | X` plus
    /// the sticky-bit rule.
    pub fn check_delete(self, victim_uid: u32, creds: &Credentials) -> KernelResult<()> {
        if !self.is_dir() {
            return Err(KernelError::Abi(Errno::ENOTDIR));
        }
        self.check_access(creds, AccessMode(AccessMode::WRITE.0 | AccessMode::EXEC.0))?;
        self.check_sticky_delete(victim_uid, creds)
    }

    /// Check renaming `victim_uid` from this directory into `new_parent`.
    ///
    /// The caller must separately apply the sticky rule to an existing target
    /// replaced in `new_parent`.
    pub fn check_rename(
        self,
        victim_uid: u32,
        new_parent: InodeMeta,
        creds: &Credentials,
    ) -> KernelResult<()> {
        self.check_delete(victim_uid, creds)?;
        new_parent.check_create(creds)
    }
}

/// Translate `open(2)` access flags into the `R/W/X` bits checked by DAC.
///
/// `O_RDONLY`, `O_WRONLY` and `O_RDWR` map to `READ`, `WRITE` and
/// `READ | WRITE`; `O_TRUNC` additionally requires write permission.
pub fn open_access_mode(flags: OpenFlags) -> KernelResult<AccessMode> {
    let access = match flags.bits() & 0o3 {
        0 => AccessMode::READ.0,
        1 => AccessMode::WRITE.0,
        2 => AccessMode::READ.0 | AccessMode::WRITE.0,
        _ => return Err(KernelError::InvalidArgument),
    };
    let access = if flags.contains(OpenFlags::TRUNC) {
        access | AccessMode::WRITE.0
    } else {
        access
    };
    Ok(AccessMode(access))
}

/// Free-function form of [`InodeMeta::check_access`].
pub fn check_access(meta: InodeMeta, creds: &Credentials, access: AccessMode) -> KernelResult<()> {
    meta.check_access(creds, access)
}

/// Free-function form of [`InodeMeta::may_access`].
pub fn may_access(meta: InodeMeta, creds: &Credentials, access: AccessMode) -> bool {
    meta.may_access(creds, access)
}

/// Free-function form of [`InodeMeta::check_create`].
pub fn check_create(meta: InodeMeta, creds: &Credentials) -> KernelResult<()> {
    meta.check_create(creds)
}

/// Free-function form of [`InodeMeta::check_write`].
pub fn check_write(meta: InodeMeta, creds: &Credentials) -> KernelResult<()> {
    meta.check_write(creds)
}

/// Free-function form of [`InodeMeta::check_truncate`].
pub fn check_truncate(meta: InodeMeta, creds: &Credentials) -> KernelResult<()> {
    meta.check_truncate(creds)
}

/// Free-function form of [`InodeMeta::check_open`].
pub fn check_open(meta: InodeMeta, creds: &Credentials, flags: OpenFlags) -> KernelResult<()> {
    meta.check_open(creds, flags)
}

/// Free-function form of [`InodeMeta::check_sticky_delete`].
pub fn check_sticky_delete(
    meta: InodeMeta,
    victim_uid: u32,
    creds: &Credentials,
) -> KernelResult<()> {
    meta.check_sticky_delete(victim_uid, creds)
}

/// Free-function form of [`InodeMeta::check_delete`].
pub fn check_delete(meta: InodeMeta, victim_uid: u32, creds: &Credentials) -> KernelResult<()> {
    meta.check_delete(victim_uid, creds)
}

/// Check rename between two parent directories plus the sticky rule on the
/// source entry.
pub fn check_rename(
    old_parent: InodeMeta,
    victim_uid: u32,
    new_parent: InodeMeta,
    creds: &Credentials,
) -> KernelResult<()> {
    old_parent.check_rename(victim_uid, new_parent, creds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(mode: u32, uid: u32, gid: u32) -> InodeMeta {
        InodeMeta::new(Mode::new(mode), uid, gid)
    }

    #[test]
    fn owner_group_other_bits_apply() {
        let file = meta(0o100640, 1000, 100);
        let owner = Credentials::new(1000, 2000, 0);
        let group = Credentials::new(2000, 100, 0);
        let other = Credentials::new(3000, 3000, 0);
        let rw = AccessMode(AccessMode::READ.0 | AccessMode::WRITE.0);

        assert!(file.may_access(&owner, rw));
        assert!(!file.may_access(&owner, AccessMode::EXEC));
        assert!(file.may_access(&group, AccessMode::READ));
        assert!(!file.may_access(&group, AccessMode::WRITE));
        assert!(!file.may_access(&other, AccessMode::READ));
        assert!(file.may_access(&other, AccessMode::F_OK));
    }

    #[test]
    fn supplementary_groups_grant_group_bits() {
        let file = meta(0o100640, 1000, 100);
        let creds = Credentials::new(2000, 2000, 0)
            .with_groups(&[10, 100, 20])
            .unwrap();
        assert!(file.may_access(&creds, AccessMode::READ));
        assert!(!file.may_access(&creds, AccessMode::WRITE));
        assert_eq!(creds.groups(), &[10, 100, 20]);
        assert_eq!(
            Credentials::new(1, 1, 0)
                .with_groups(&[0; MAX_GROUPS + 1])
                .err(),
            Some(KernelError::Abi(Errno::EINVAL))
        );
    }

    #[test]
    fn root_and_capabilities_bypass_dac() {
        let file = meta(0o100000, 1000, 1000);
        let root = Credentials::root();
        let override_cap = Credentials::new(2000, 2000, 1u64 << CAP_DAC_OVERRIDE);
        let read_search_cap = Credentials::new(2000, 2000, 1u64 << CAP_DAC_READ_SEARCH);
        let none = Credentials::new(2000, 2000, 0);

        assert!(file.may_access(&root, AccessMode::READ));
        assert!(file.may_access(&root, AccessMode::WRITE));
        assert!(file.may_access(&override_cap, AccessMode::WRITE));
        assert!(!file.may_access(&read_search_cap, AccessMode::WRITE));
        assert!(file.may_access(&read_search_cap, AccessMode::READ));
        assert!(!file.may_access(&none, AccessMode::READ));
        assert_eq!(
            file.check_access(&none, AccessMode::READ).err(),
            Some(KernelError::Abi(Errno::EACCES))
        );
        assert_eq!(
            file.check_access(&none, AccessMode(0o10)).err(),
            Some(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn execute_requires_at_least_one_execute_bit() {
        let dir_zero = meta(0o040000, 0, 0);
        let dir_other_search = meta(0o040001, 1000, 1000);
        let dir_owner_search = meta(0o040100, 1000, 1000);
        let file_zero = meta(0o100666, 0, 0);
        let file_owner_exec = meta(0o100100, 1000, 1000);
        let root = Credentials::root();
        let override_cap = Credentials::new(2000, 2000, 1u64 << CAP_DAC_OVERRIDE);
        let read_search_cap = Credentials::new(2000, 2000, 1u64 << CAP_DAC_READ_SEARCH);

        assert!(!dir_zero.may_access(&root, AccessMode::EXEC));
        assert!(dir_other_search.may_access(&root, AccessMode::EXEC));
        assert!(!dir_zero.may_access(&override_cap, AccessMode::EXEC));
        assert!(dir_owner_search.may_access(&read_search_cap, AccessMode::EXEC));

        assert!(!file_zero.may_access(&root, AccessMode::EXEC));
        assert!(file_owner_exec.may_access(&root, AccessMode::EXEC));
        assert!(file_owner_exec.may_access(&override_cap, AccessMode::EXEC));
        assert!(!file_owner_exec.may_access(&read_search_cap, AccessMode::EXEC));
    }

    #[test]
    fn create_write_truncate_and_open_helpers() {
        let dir = meta(0o040700, 1000, 1000);
        let file = meta(0o100400, 1000, 1000);
        let other = Credentials::new(2000, 2000, 0);
        let owner = Credentials::new(1000, 1000, 0);

        assert_eq!(
            dir.check_create(&other).err(),
            Some(KernelError::Abi(Errno::EACCES))
        );
        assert!(dir.check_create(&owner).is_ok());
        assert_eq!(
            file.check_write(&owner).err(),
            Some(KernelError::Abi(Errno::EACCES))
        );
        assert_eq!(
            file.check_write(&other).err(),
            Some(KernelError::Abi(Errno::EACCES))
        );
        assert_eq!(
            file.check_truncate(&owner).err(),
            Some(KernelError::Abi(Errno::EACCES))
        );
        assert_eq!(
            dir.check_truncate(&owner).err(),
            Some(KernelError::Abi(Errno::EISDIR))
        );
        let writable = meta(0o100600, 1000, 1000);
        assert!(writable.check_write(&owner).is_ok());
        assert!(writable.check_truncate(&owner).is_ok());
        assert_eq!(
            writable.check_write(&other).err(),
            Some(KernelError::Abi(Errno::EACCES))
        );

        assert!(file.check_open(&owner, OpenFlags::RDONLY).is_ok());
        assert_eq!(
            file.check_open(&owner, OpenFlags::RDWR).err(),
            Some(KernelError::Abi(Errno::EACCES))
        );
        assert!(
            meta(0o100600, 1000, 1000)
                .check_open(&owner, OpenFlags::RDWR | OpenFlags::TRUNC)
                .is_ok()
        );
        assert!(
            meta(0o100600, 1000, 1000)
                .check_open(&owner, OpenFlags::WRONLY | OpenFlags::TRUNC)
                .is_ok()
        );
        assert_eq!(
            open_access_mode(OpenFlags::RDONLY).unwrap().bits(),
            AccessMode::READ.0
        );
        assert_eq!(
            open_access_mode(OpenFlags::WRONLY).unwrap().bits(),
            AccessMode::WRITE.0
        );
        assert_eq!(
            open_access_mode(OpenFlags::RDWR | OpenFlags::TRUNC)
                .unwrap()
                .bits(),
            AccessMode::READ.0 | AccessMode::WRITE.0
        );
        assert_eq!(
            open_access_mode(OpenFlags(3)).err(),
            Some(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn sticky_directory_checks_deletion_owner_or_root() {
        let sticky = meta(0o041777, 1000, 1000);
        let owner = Credentials::new(1000, 1000, 0);
        let victim_owner = Credentials::new(2000, 2000, 0);
        let stranger = Credentials::new(3000, 3000, 0);
        let fowner = Credentials::new(3000, 3000, 1u64 << CAP_FOWNER);
        let root = Credentials::root();

        // Directory owner and victim owner may delete; so do root and CAP_FOWNER.
        assert!(sticky.check_sticky_delete(2000, &owner).is_ok());
        assert!(sticky.check_sticky_delete(2000, &victim_owner).is_ok());
        assert!(sticky.check_sticky_delete(2000, &root).is_ok());
        assert!(sticky.check_sticky_delete(2000, &fowner).is_ok());
        assert_eq!(
            sticky.check_sticky_delete(2000, &stranger).err(),
            Some(KernelError::Abi(Errno::EPERM))
        );
        // A non-sticky directory imposes no ownership restriction.
        assert!(
            meta(0o040777, 1000, 1000)
                .check_sticky_delete(2000, &stranger)
                .is_ok()
        );
    }

    #[test]
    fn rename_checks_both_parents_and_sticky() {
        let old_parent = meta(0o041777, 1000, 1000);
        let new_parent = meta(0o040777, 2000, 2000);
        let owner = Credentials::new(1000, 1000, 0);
        let stranger = Credentials::new(3000, 3000, 0);

        assert!(check_rename(old_parent, 2000, new_parent, &owner).is_ok());
        assert_eq!(
            check_rename(old_parent, 2000, new_parent, &stranger).err(),
            Some(KernelError::Abi(Errno::EPERM))
        );
        let open_old = meta(0o040777, 1000, 1000);
        let closed_new = meta(0o040700, 4000, 4000);
        assert_eq!(
            check_rename(open_old, 1000, closed_new, &stranger).err(),
            Some(KernelError::Abi(Errno::EACCES))
        );
    }
}
