//! Path normalization and validated path helpers.
//!
//! Normalization is lexical: `.` and `..` are collapsed without touching the
//! filesystem and symlinks are not followed. Absolute paths never escape
//! `/`; relative paths keep leading `..` components so a later join against an
//! absolute `cwd` can still clamp at the root.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::{KernelError, KernelResult};

/// Maximum path length accepted from userspace (`PATH_MAX`).
pub const MAX_PATH_LEN: usize = 4096;
/// Maximum length of a single component (`NAME_MAX`).
pub const MAX_NAME_LEN: usize = 255;
/// Maximum number of symlinks followed during a resolution.
pub const MAX_SYMLINKS: usize = 40;
/// Maximum number of components in a normalized path.
pub const MAX_DEPTH: usize = 1024;

pub fn is_absolute(path: &str) -> bool {
    path.starts_with('/')
}

/// Lexically normalize `path`.
///
/// - `//` and trailing slashes are removed.
/// - `.` components are dropped.
/// - `..` pops a previous component; on absolute paths it cannot escape `/`.
/// - Empty paths, embedded NULs and over-long components are rejected.
pub fn normalize(path: &str) -> KernelResult<String> {
    if path.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    if path.len() > MAX_PATH_LEN {
        return Err(KernelError::Abi(Errno::ENAMETOOLONG));
    }
    if path.as_bytes().contains(&0) {
        return Err(KernelError::InvalidArgument);
    }

    if path.starts_with('/') && is_simple_absolute(path) {
        return Ok(String::from(path));
    }

    let absolute = is_absolute(path);
    let mut parts: Vec<&str> = Vec::new();

    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => match parts.last() {
                Some(&last) if last != ".." => {
                    parts.pop();
                }
                _ => {
                    if !absolute {
                        parts.push("..");
                    }
                }
            },
            _ => {
                if component.len() > MAX_NAME_LEN {
                    return Err(KernelError::Abi(Errno::ENAMETOOLONG));
                }
                parts.push(component);
            }
        }
    }

    if parts.len() > MAX_DEPTH {
        return Err(KernelError::Abi(Errno::ELOOP));
    }

    let mut out = String::with_capacity(path.len());
    if absolute {
        out.push('/');
    }
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            out.push('/');
        }
        out.push_str(part);
    }
    if out.is_empty() {
        out.push('.');
    }
    Ok(out)
}

/// True when `path` is already the canonical form of an absolute path.
///
/// Public wrapper used by callers that keep normalized paths between syscall
/// layers so they can skip a second normalization pass.
pub fn is_normalized_absolute(path: &str) -> bool {
    path.starts_with('/') && is_simple_absolute(path)
}

/// True when `path` is already the canonical form of an absolute path.
///
/// Rejects empty components, trailing slashes, `.`/`..`, over-long names and
/// excessive depth so the caller can return it without allocating the
/// component vector and output buffer used by the general normalizer.
fn is_simple_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    if bytes.first() != Some(&b'/') || bytes.len() > MAX_PATH_LEN || bytes.contains(&0) {
        return false;
    }
    let mut depth = 0usize;
    let mut start = 1usize;
    let mut index = 1usize;
    while index <= bytes.len() {
        let at_end = index == bytes.len();
        if at_end || bytes[index] == b'/' {
            let length = index - start;
            if length == 0 {
                if !at_end || index > 1 {
                    return false;
                }
            } else {
                let component = &path[start..index];
                if component == "." || component == ".." || length > MAX_NAME_LEN {
                    return false;
                }
                depth += 1;
                if depth > MAX_DEPTH {
                    return false;
                }
            }
            start = index + 1;
        }
        index += 1;
    }
    true
}

/// Resolve a possibly relative path against an absolute `cwd`.
pub fn resolve_at(cwd: &str, path: &str) -> KernelResult<String> {
    if path.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    if is_absolute(path) {
        return normalize(path);
    }
    if !is_absolute(cwd) {
        return Err(KernelError::InvalidArgument);
    }

    let base = normalize(cwd)?;
    let relative = normalize(path)?;
    if relative == "." {
        return Ok(base);
    }
    let combined = if base == "/" {
        format!("/{relative}")
    } else {
        format!("{base}/{relative}")
    };
    normalize(&combined)
}

/// Join a relative `path` onto an absolute `cwd` without collapsing the
/// `..` components of `path`.
///
/// Unlike [`resolve_at`], this keeps the caller's components intact so the
/// symlink-aware walker can apply POSIX `..` semantics after following a
/// link. The `cwd` itself is normalized lexically.
pub fn join_raw(cwd: &str, path: &str) -> KernelResult<String> {
    if path.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    if path.len() > MAX_PATH_LEN {
        return Err(KernelError::Abi(Errno::ENAMETOOLONG));
    }
    if path.as_bytes().contains(&0) {
        return Err(KernelError::InvalidArgument);
    }
    if is_absolute(path) {
        return Ok(String::from(path));
    }
    if !is_absolute(cwd) {
        return Err(KernelError::InvalidArgument);
    }

    let base = normalize(cwd)?;
    let mut out = String::with_capacity(base.len() + path.len() + 1);
    out.push_str(&base);
    if base != "/" {
        out.push('/');
    }
    out.push_str(path);
    Ok(out)
}

/// Split a normalized, absolute path into `(parent, name)`.
///
/// `/` and paths with a trailing slash are rejected.
pub fn split_parent(path: &str) -> KernelResult<(&str, &str)> {
    if !is_absolute(path) || path == "/" || path.ends_with('/') {
        return Err(KernelError::InvalidArgument);
    }
    let (parent, name) = match path.rfind('/') {
        Some(0) => ("/", &path[1..]),
        Some(index) => (&path[..index], &path[index + 1..]),
        None => return Err(KernelError::InvalidArgument),
    };
    if name.is_empty() {
        return Err(KernelError::InvalidArgument);
    }
    Ok((parent, name))
}

/// Validate a single directory-entry name.
pub fn validate_name(name: &str) -> KernelResult<()> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(KernelError::InvalidArgument);
    }
    if name.len() > MAX_NAME_LEN {
        return Err(KernelError::Abi(Errno::ENAMETOOLONG));
    }
    if name.contains('/') || name.as_bytes().contains(&0) {
        return Err(KernelError::InvalidArgument);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_absolute_paths() {
        assert_eq!(normalize("/").unwrap(), "/");
        assert_eq!(normalize("///").unwrap(), "/");
        assert_eq!(normalize("/a/./b//c/").unwrap(), "/a/b/c");
        assert_eq!(normalize("/a/../b").unwrap(), "/b");
        assert_eq!(normalize("/../../x").unwrap(), "/x");
        assert_eq!(normalize("/a/b/..").unwrap(), "/a");
    }

    #[test]
    fn normalizes_relative_paths() {
        assert_eq!(normalize(".").unwrap(), ".");
        assert_eq!(normalize("a/./b").unwrap(), "a/b");
        assert_eq!(normalize("a/../b").unwrap(), "b");
        assert_eq!(normalize("../a").unwrap(), "../a");
        assert_eq!(normalize("../../a").unwrap(), "../../a");
    }

    #[test]
    fn join_never_escapes_root() {
        assert_eq!(resolve_at("/a/b", "../../../../etc").unwrap(), "/etc");
        assert_eq!(resolve_at("/", "tmp/x").unwrap(), "/tmp/x");
        assert_eq!(resolve_at("/a/b", "/c").unwrap(), "/c");
        assert_eq!(resolve_at("/a", ".").unwrap(), "/a");
    }

    #[test]
    fn rejects_invalid_paths() {
        assert_eq!(normalize("").unwrap_err(), KernelError::InvalidArgument);
        assert_eq!(
            normalize("/a\0b").unwrap_err(),
            KernelError::InvalidArgument
        );
        assert_eq!(
            normalize(&"a".repeat(300)).unwrap_err(),
            KernelError::Abi(Errno::ENAMETOOLONG)
        );
        assert_eq!(
            normalize(&format!("/{}", "a/".repeat(MAX_DEPTH + 1))).unwrap_err(),
            KernelError::Abi(Errno::ELOOP)
        );
    }

    #[test]
    fn simple_absolute_fast_path_matches_normalizer() {
        assert_eq!(
            normalize("/usr/lib/libc.so.6").unwrap(),
            "/usr/lib/libc.so.6"
        );
        assert!(is_normalized_absolute("/usr/lib/libc.so.6"));
        assert!(is_normalized_absolute("/"));
        for path in [
            "",
            "relative",
            "//double",
            "/trailing/",
            "/dot/./x",
            "/dot/../x",
            "/a\0b",
        ] {
            assert!(
                !is_normalized_absolute(path),
                "unexpected fast path for {path:?}"
            );
        }
        let long = alloc::format!("/{}", "a".repeat(MAX_NAME_LEN + 1));
        assert!(!is_normalized_absolute(&long));
        let deep = alloc::format!("/{}", "a/".repeat(MAX_DEPTH + 1));
        assert!(!is_normalized_absolute(&deep));
    }

    #[test]
    fn split_parent_and_validate_name() {
        assert_eq!(split_parent("/a/b").unwrap(), ("/a", "b"));
        assert_eq!(split_parent("/a").unwrap(), ("/", "a"));
        assert_eq!(split_parent("/").unwrap_err(), KernelError::InvalidArgument);
        assert_eq!(
            split_parent("/a/").unwrap_err(),
            KernelError::InvalidArgument
        );

        assert!(validate_name("ok").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name(".").is_err());
        assert!(validate_name("..").is_err());
        assert!(validate_name("a/b").is_err());
    }
}
