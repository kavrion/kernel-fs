//! Rock Ridge SUSP extension parser for ISO9660 directories.
//!
//! Supports the entries needed by xorriso/mkisofs live media: `SP`, `PX`
//! (mode/uid/gid/nlink), `NM` (long names), `SL` (symlinks), `TF`
//! (timestamps), `CL`/`RE` (relocated directories) and `CE` (continuation
//! areas). Unknown entries are ignored.

use alloc::string::String;
use alloc::vec::Vec;

use kernel_core::{KernelError, KernelResult};

use super::{IsoContext, RecordTimes, decode_iso_datetime};

/// Parsed Rock Ridge attributes of one directory record.
#[derive(Debug, Default)]
pub(crate) struct ParsedSusp {
    pub(crate) posix_mode: Option<u32>,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) nlink: u32,
    pub(crate) name: Option<Vec<u8>>,
    pub(crate) symlink: Option<String>,
    pub(crate) times: Option<RecordTimes>,
    pub(crate) relocated: bool,
    pub(crate) child_link: Option<u64>,
}

impl ParsedSusp {
    fn merge(&mut self, other: ParsedSusp) {
        if other.posix_mode.is_some() {
            self.posix_mode = other.posix_mode;
            self.uid = other.uid;
            self.gid = other.gid;
            self.nlink = other.nlink;
        }
        if let Some(name) = other.name {
            match &mut self.name {
                Some(existing) => existing.extend_from_slice(&name),
                None => self.name = Some(name),
            }
        }
        if other.symlink.is_some() {
            self.symlink = other.symlink;
        }
        if other.times.is_some() {
            self.times = other.times;
        }
        if other.relocated {
            self.relocated = true;
        }
        if other.child_link.is_some() {
            self.child_link = other.child_link;
        }
    }
}

const MAX_CONTINUATION_DEPTH: u8 = 4;
const MAX_SUSP_ENTRIES: usize = 128;

/// Parse one SUSP/continuation area into Rock Ridge attributes.
pub(crate) fn parse_susp(ctx: &IsoContext, bytes: &[u8], depth: u8) -> KernelResult<ParsedSusp> {
    if depth > MAX_CONTINUATION_DEPTH {
        return Err(KernelError::Corrupted);
    }
    let mut parsed = ParsedSusp::default();
    let mut name = Vec::new();
    let mut symlink = String::new();
    let mut symlink_absolute = false;
    let mut have_symlink = false;
    let mut times = None;
    let mut entries = 0usize;
    let mut offset = 0usize;
    while offset + 4 <= bytes.len() {
        entries += 1;
        if entries > MAX_SUSP_ENTRIES {
            return Err(KernelError::Corrupted);
        }
        let len = bytes[offset + 2] as usize;
        if len == 0 {
            break;
        }
        if len < 4 || offset + len > bytes.len() {
            break;
        }
        let entry = &bytes[offset..offset + len];
        match &entry[0..2] {
            b"SP" => {
                if len >= 7 && entry[4] == 0xbe && entry[5] == 0xef {
                    // Valid SUSP indicator; nothing else to store.
                }
            }
            b"PX" => {
                if len < 36 {
                    return Err(KernelError::Corrupted);
                }
                parsed.posix_mode =
                    Some(u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]));
                parsed.nlink = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]);
                parsed.uid = u32::from_le_bytes([entry[20], entry[21], entry[22], entry[23]]);
                parsed.gid = u32::from_le_bytes([entry[28], entry[29], entry[30], entry[31]]);
            }
            b"NM" => {
                if len >= 5 {
                    let flags = entry[4];
                    if flags & 0x02 != 0 {
                        name.clear();
                        name.extend_from_slice(b".");
                    } else if flags & 0x04 != 0 {
                        name.clear();
                        name.extend_from_slice(b"..");
                    } else {
                        name.extend_from_slice(&entry[5..len]);
                    }
                }
            }
            b"SL" => {
                if len >= 5 {
                    have_symlink = true;
                    let mut cursor = 5usize;
                    while cursor + 2 <= len {
                        let flags = entry[cursor];
                        let comp_len = entry[cursor + 1] as usize;
                        cursor += 2;
                        if cursor + comp_len > len {
                            return Err(KernelError::Corrupted);
                        }
                        let comp = &entry[cursor..cursor + comp_len];
                        cursor += comp_len;
                        if flags & 0x08 != 0 {
                            symlink_absolute = true;
                            symlink.clear();
                            symlink.push('/');
                        } else if flags & 0x04 != 0 {
                            push_component(&mut symlink, "..");
                        } else if flags & 0x02 != 0 {
                            push_component(&mut symlink, ".");
                        } else if flags & 0x01 != 0 {
                            symlink.push_str(
                                core::str::from_utf8(comp).map_err(|_| KernelError::Corrupted)?,
                            );
                        } else {
                            let text =
                                core::str::from_utf8(comp).map_err(|_| KernelError::Corrupted)?;
                            push_component(&mut symlink, text);
                        }
                    }
                }
            }
            b"TF" => {
                if len >= 5 {
                    let flags = entry[4];
                    let mut cursor = 5usize;
                    let mut created = None;
                    let mut modified = None;
                    let mut accessed = None;
                    let mut attributes = None;
                    for bit in 0..7u8 {
                        if flags & (1 << bit) == 0 {
                            continue;
                        }
                        if cursor + 7 > len {
                            return Err(KernelError::Corrupted);
                        }
                        let stamp = decode_iso_datetime(&entry[cursor..cursor + 7]);
                        cursor += 7;
                        match bit {
                            0 => created = Some(stamp),
                            1 => modified = Some(stamp),
                            2 => accessed = Some(stamp),
                            3 => attributes = Some(stamp),
                            _ => {}
                        }
                    }
                    let mtime = modified.or(created).or(attributes).unwrap_or(0);
                    let atime = accessed.unwrap_or(mtime);
                    let ctime = attributes.or(created).unwrap_or(mtime);
                    times = Some(RecordTimes::new(atime, mtime, ctime));
                }
            }
            b"CE" => {
                if len < 28 {
                    return Err(KernelError::Corrupted);
                }
                let block = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]) as u64;
                let offset =
                    u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as u64;
                let length =
                    u32::from_le_bytes([entry[20], entry[21], entry[22], entry[23]]) as u64;
                let continuation = ctx.read_metadata(block * 2048 + offset, length)?;
                let extra = parse_susp(ctx, &continuation, depth + 1)?;
                parsed.merge(extra);
            }
            b"CL" => {
                if len < 12 {
                    return Err(KernelError::Corrupted);
                }
                let block = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]) as u64;
                parsed.child_link = Some(block);
            }
            b"RE" => {
                parsed.relocated = true;
            }
            _ => {}
        }
        offset += len;
    }
    if !name.is_empty() {
        parsed.name = Some(name);
    }
    if have_symlink {
        // Absolute targets already start with '/'; relative ones never do.
        let _ = symlink_absolute;
        parsed.symlink = Some(symlink);
    }
    if let Some(times) = times {
        parsed.times = Some(times);
    }
    Ok(parsed)
}

fn push_component(target: &mut String, component: &str) {
    if target.is_empty() || target == "/" {
        target.push_str(component);
    } else {
        target.push('/');
        target.push_str(component);
    }
}
