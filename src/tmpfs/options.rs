//! tmpfs mount option parsing (`mode=`, `size=`, `uid=`, `gid=`, `nr_inodes=`).
//!
//! Mount data is a comma-separated `key=value` list. `mode=` is octal
//! permissions up to `0o7777`; `size=` is bytes with an optional binary
//! `K`/`M`/`G` suffix; `uid=`/`gid=` are decimal 32-bit IDs; `nr_inodes=` is a
//! positive decimal inode limit. Unknown options are ignored so existing
//! callers with extra tmpfs options keep working. Invalid values for the
//! recognized keys fail with `EINVAL`.

use core::sync::atomic::{AtomicU64, Ordering};

use kernel_abi::types::Mode;
use kernel_core::{KernelError, KernelResult};

/// Default permission bits of a freshly created tmpfs root directory.
///
/// Matches Linux `tmpfs` (`ctx->mode = 0777 | S_ISVTX`): mounts that do not
/// pass `mode=` start as sticky world-writable directories, which is required
/// by `/dev/shm` and `/tmp` mount points used by unprivileged services.
pub const TMPFS_DEFAULT_ROOT_MODE: u32 = 0o1777;
/// Maximum permission bits accepted by `mode=`.
const MAX_MODE: u32 = 0o7777;
/// Fallback physical-memory total used by `size=NN%` before the kernel
/// publishes the real boot memory total (2 GiB).
const DEFAULT_TOTAL_MEMORY_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Boot memory total in bytes, published by the kernel after frame setup.
static TOTAL_MEMORY_BYTES: AtomicU64 = AtomicU64::new(0);

/// Publish the total usable physical memory for `size=NN%` tmpfs options.
pub fn set_total_memory_bytes(bytes: u64) {
    if bytes != 0 {
        TOTAL_MEMORY_BYTES.store(bytes, Ordering::Relaxed);
    }
}

/// Total memory used to resolve percentage tmpfs sizes.
pub fn total_memory_bytes() -> u64 {
    match TOTAL_MEMORY_BYTES.load(Ordering::Relaxed) {
        0 => DEFAULT_TOTAL_MEMORY_BYTES,
        bytes => bytes,
    }
}

/// Parsed tmpfs mount options. Missing fields keep the existing defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TmpfsMountOptions {
    /// Root directory permission bits from `mode=`.
    pub mode: Option<Mode>,
    /// Total filesystem size limit in bytes from `size=`.
    pub size: Option<u64>,
    /// Root directory owner user ID from `uid=`.
    pub uid: Option<u32>,
    /// Root directory owner group ID from `gid=`.
    pub gid: Option<u32>,
    /// Percentage of total memory from `size=NN%`.
    pub size_percent: Option<u8>,
    /// Maximum live inode count from `nr_inodes=`.
    pub nr_inodes: Option<u64>,
}

impl TmpfsMountOptions {
    /// Parse a mount `data` string.
    pub fn parse(data: &str) -> KernelResult<Self> {
        let mut options = Self::default();
        for raw in data.split(',') {
            let token = raw.trim();
            if token.is_empty() {
                continue;
            }
            let Some((key, value)) = token.split_once('=') else {
                if matches!(token, "mode" | "size" | "uid" | "gid" | "nr_inodes") {
                    return Err(KernelError::InvalidArgument);
                }
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "mode" => options.mode = Some(parse_octal_mode(value)?),
                "size" => {
                    if let Some(percent) = value.strip_suffix('%') {
                        options.size = None;
                        options.size_percent = Some(parse_percent(percent)?);
                    } else {
                        options.size_percent = None;
                        options.size = Some(parse_size(value)?);
                    }
                }
                "uid" => options.uid = Some(parse_decimal_u32(value)?),
                "gid" => options.gid = Some(parse_decimal_u32(value)?),
                "nr_inodes" => options.nr_inodes = Some(parse_positive_count(value)?),
                _ => {}
            }
        }
        Ok(options)
    }

    /// Resolved byte limit from `size=` or `size=NN%`.
    pub fn resolved_size(&self) -> Option<u64> {
        if let Some(size) = self.size {
            return Some(size);
        }
        self.size_percent.map(|percent| {
            let total = total_memory_bytes();
            total.saturating_mul(u64::from(percent)) / 100
        })
    }

    /// Root permission bits with the default applied.
    pub fn root_permissions(&self) -> u32 {
        self.mode
            .map_or(TMPFS_DEFAULT_ROOT_MODE, |mode| mode.get() & MAX_MODE)
    }
}

/// Free-function form of [`TmpfsMountOptions::parse`].
pub fn parse_mount_options(data: &str) -> KernelResult<TmpfsMountOptions> {
    TmpfsMountOptions::parse(data)
}

/// Parse an octal mode (`mode=1777`, `mode=0755`).
pub fn parse_octal_mode(value: &str) -> KernelResult<Mode> {
    if value.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    let mut mode: u32 = 0;
    for byte in value.bytes() {
        if !(b'0'..=b'7').contains(&byte) {
            return Err(KernelError::InvalidArgument);
        }
        mode = mode
            .checked_mul(8)
            .and_then(|current| current.checked_add(u32::from(byte - b'0')))
            .ok_or(KernelError::InvalidArgument)?;
        if mode > MAX_MODE {
            return Err(KernelError::InvalidArgument);
        }
    }
    Ok(Mode::new(mode))
}

/// Parse a byte count with an optional `K`/`M`/`G` binary suffix.
pub fn parse_size(value: &str) -> KernelResult<u64> {
    if value.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    let bytes = value.as_bytes();
    let (digits, multiplier) = match bytes[bytes.len() - 1] {
        b'K' | b'k' => (&value[..value.len() - 1], 1024u64),
        b'M' | b'm' => (&value[..value.len() - 1], 1024u64 * 1024),
        b'G' | b'g' => (&value[..value.len() - 1], 1024u64 * 1024 * 1024),
        _ => (value, 1u64),
    };
    let amount = parse_decimal_u64(digits)?;
    amount
        .checked_mul(multiplier)
        .ok_or(KernelError::InvalidArgument)
}

/// Parse a non-negative decimal `u64` with no suffix.
fn parse_decimal_u64(value: &str) -> KernelResult<u64> {
    if value.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    let mut amount: u64 = 0;
    for byte in value.bytes() {
        if !byte.is_ascii_digit() {
            return Err(KernelError::InvalidArgument);
        }
        amount = amount
            .checked_mul(10)
            .and_then(|current| current.checked_add(u64::from(byte - b'0')))
            .ok_or(KernelError::InvalidArgument)?;
    }
    Ok(amount)
}

/// Parse a decimal 32-bit ID (`uid=`, `gid=`).
pub fn parse_decimal_u32(value: &str) -> KernelResult<u32> {
    u32::try_from(parse_decimal_u64(value)?).map_err(|_| KernelError::InvalidArgument)
}

/// Parse a percentage (`size=50%`): decimal 1..=100.
fn parse_percent(value: &str) -> KernelResult<u8> {
    let amount = parse_decimal_u64(value)?;
    if !(1..=100).contains(&amount) {
        return Err(KernelError::InvalidArgument);
    }
    u8::try_from(amount).map_err(|_| KernelError::InvalidArgument)
}

/// Parse a positive decimal inode limit (`nr_inodes=`).
pub fn parse_positive_u64(value: &str) -> KernelResult<u64> {
    let amount = parse_decimal_u64(value)?;
    if amount == 0 {
        return Err(KernelError::InvalidArgument);
    }
    Ok(amount)
}

/// Parse a positive inode count accepting an optional `K`/`M`/`G` suffix.
fn parse_positive_count(value: &str) -> KernelResult<u64> {
    let amount = parse_size(value)?;
    if amount == 0 {
        return Err(KernelError::InvalidArgument);
    }
    Ok(amount)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mode_and_size_options() {
        let options = TmpfsMountOptions::parse("mode=1777,size=4K").unwrap();
        assert_eq!(options.mode, Some(Mode::new(0o1777)));
        assert_eq!(options.size, Some(4096));
        assert_eq!(options.root_permissions(), 0o1777);

        let defaults = TmpfsMountOptions::parse("").unwrap();
        assert_eq!(defaults.mode, None);
        assert_eq!(defaults.size, None);
        assert_eq!(defaults.root_permissions(), 0o1777);

        assert_eq!(parse_size("1M").unwrap(), 1024 * 1024);
        assert_eq!(parse_size("2G").unwrap(), 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_size("3k").unwrap(), 3 * 1024);
        assert_eq!(parse_size("0").unwrap(), 0);
        let percent = TmpfsMountOptions::parse("size=50%").unwrap();
        assert_eq!(percent.size_percent, Some(50));
        assert_eq!(
            percent.resolved_size(),
            Some(total_memory_bytes().saturating_mul(50) / 100)
        );
        let inode_suffix = TmpfsMountOptions::parse("nr_inodes=64k").unwrap();
        assert_eq!(inode_suffix.nr_inodes, Some(64 * 1024));
        let inode_mega = TmpfsMountOptions::parse("nr_inodes=1m").unwrap();
        assert_eq!(inode_mega.nr_inodes, Some(1024 * 1024));
        let numeric_after_percent = TmpfsMountOptions::parse("size=50%,size=4K").unwrap();
        assert_eq!(numeric_after_percent.size, Some(4096));
        assert_eq!(numeric_after_percent.size_percent, None);
        assert_eq!(parse_octal_mode("0755").unwrap(), Mode::new(0o755));
        assert_eq!(parse_octal_mode("1777").unwrap(), Mode::new(0o1777));

        // Owner and inode options are parsed; unknown options and bare flags
        // are ignored.
        let parsed =
            TmpfsMountOptions::parse("uid=1000,gid=1000,nr_inodes=10,ro,size=512").unwrap();
        assert_eq!(parsed.mode, None);
        assert_eq!(parsed.size, Some(512));
        assert_eq!(parsed.uid, Some(1000));
        assert_eq!(parsed.gid, Some(1000));
        assert_eq!(parsed.nr_inodes, Some(10));
        assert_eq!(parse_decimal_u32("4294967295").unwrap(), u32::MAX);
        // Later duplicate values win.
        let duplicate = TmpfsMountOptions::parse("size=1K,size=2K,uid=0,uid=7").unwrap();
        assert_eq!(duplicate.size, Some(2048));
        assert_eq!(duplicate.uid, Some(7));
    }

    #[test]
    fn rejects_invalid_values_with_einval() {
        for data in [
            "mode=",
            "mode",
            "mode=888",
            "mode=77777",
            "mode=0x755",
            "mode=-1",
            "size=",
            "size",
            "size=abc",
            "size=4T",
            "size=12KB",
            "size=-1",
            "size=999999999999999999999999999",
            "size=18446744073709551615G",
            "uid=",
            "uid",
            "uid=abc",
            "uid=-1",
            "uid=4294967296",
            "gid=",
            "gid=1K",
            "gid=4294967296",
            "nr_inodes=",
            "nr_inodes",
            "nr_inodes=0",
            "nr_inodes=abc",
            "nr_inodes=-1",
            "nr_inodes=0K",
            "nr_inodes=18446744073709551616",
            "size=0%",
            "size=101%",
            "size=-5%",
            "size=%",
            "size=50%x",
        ] {
            assert_eq!(
                TmpfsMountOptions::parse(data).err(),
                Some(KernelError::InvalidArgument),
                "{data}"
            );
        }
        assert_eq!(
            parse_size(&format!("{}G", u64::MAX)).err(),
            Some(KernelError::InvalidArgument)
        );
    }
}
