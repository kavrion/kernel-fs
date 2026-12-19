//! FAT short names, long-file-name (LFN) entries and timestamp helpers.

use alloc::string::String;
use alloc::string::ToString;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::{KernelError, KernelResult};

/// Directory entry attribute bits.
pub(crate) const ATTR_READ_ONLY: u8 = 0x01;
pub(crate) const ATTR_VOLUME_ID: u8 = 0x08;
pub(crate) const ATTR_DIRECTORY: u8 = 0x10;
pub(crate) const ATTR_ARCHIVE: u8 = 0x20;
pub(crate) const ATTR_LFN: u8 = 0x0F;
/// Mask of the attribute bits used for LFN entries (`ATTR_LFN`).
pub(crate) const ATTR_LFN_MASK: u8 = 0x3F;

/// One 32-byte directory entry.
pub(crate) type DirEntryBytes = [u8; 32];

fn ascii_upper(byte: u8) -> u8 {
    if byte.is_ascii_lowercase() {
        byte.to_ascii_uppercase()
    } else {
        byte
    }
}

fn short_char_allowed(byte: u8) -> bool {
    byte.is_ascii_uppercase()
        || byte.is_ascii_digit()
        || matches!(
            byte,
            b'$' | b'%'
                | b'\''
                | b'-'
                | b'_'
                | b'@'
                | b'~'
                | b'`'
                | b'!'
                | b'('
                | b')'
                | b'{'
                | b'}'
                | b'^'
                | b'#'
                | b'&'
        )
}

/// Validate a FAT long file name.
pub(crate) fn validate_name(name: &str) -> KernelResult<()> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(KernelError::InvalidArgument);
    }
    if name.len() > 255 || name.as_bytes().contains(&0) || name.contains('/') {
        return Err(KernelError::Abi(Errno::EINVAL));
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(KernelError::Abi(Errno::EINVAL));
    }
    for ch in name.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*') {
            return Err(KernelError::Abi(Errno::EINVAL));
        }
    }
    Ok(())
}

/// Case-insensitive comparison used by FAT directory lookups.
pub(crate) fn names_equal(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    if left.len() != right.len() {
        return false;
    }
    left.bytes()
        .zip(right.bytes())
        .all(|(a, b)| ascii_upper(a) == ascii_upper(b))
}

fn trim_short_name(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .rposition(|byte| *byte != b' ')
        .map_or(0, |index| index + 1);
    bytes.get(..end).unwrap_or(&[])
}

fn reserved_short_name(base: &[u8]) -> bool {
    let base = trim_short_name(base);
    matches!(base, b"CON" | b"PRN" | b"AUX" | b"NUL")
        || (base.len() == 4
            && matches!(&base[..3], b"COM" | b"LPT")
            && base[3].is_ascii_digit()
            && base[3] != b'0')
}

fn sanitize_component(raw: &str, max: usize) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut lossy = false;
    for ch in raw.chars() {
        if out.len() >= max {
            lossy = true;
            break;
        }
        if ch.is_ascii() {
            let upper = ascii_upper(ch as u8);
            if short_char_allowed(upper) {
                out.push(upper);
            } else if upper == b' ' || upper == b'.' {
                lossy = true;
                if out.is_empty() {
                    continue;
                }
                out.push(b'_');
            } else {
                lossy = true;
                out.push(b'_');
            }
        } else {
            lossy = true;
            out.push(b'_');
        }
    }
    if out.is_empty() {
        lossy = true;
        out.push(b'_');
    }
    (out, lossy)
}

fn split_short_parts(name: &str) -> (&str, &str) {
    // A leading dot is part of the base for LFN names; only split on a dot
    // that has at least one byte before it.
    let dot = name.rfind('.');
    match dot {
        Some(index) if index > 0 => (
            name.get(..index).unwrap_or(name),
            name.get(index + 1..).unwrap_or(""),
        ),
        _ => (name, ""),
    }
}

/// Build a unique 11-byte 8.3 short name for `name`.
///
/// `existing` lists the short names already present in the target directory.
pub(crate) fn make_short_name(name: &str, existing: &[[u8; 11]]) -> KernelResult<[u8; 11]> {
    validate_name(name)?;
    let (base_raw, ext_raw) = split_short_parts(name);
    let (base_full, base_lossy) = sanitize_component(base_raw, 8);
    let (ext, ext_lossy) = if ext_raw.is_empty() {
        (Vec::new(), false)
    } else {
        sanitize_component(ext_raw, 3)
    };
    let ext_lossy = ext_lossy || ext_raw.len() > 3;
    let mut base = base_full.clone();
    if base.len() > 8 {
        base.truncate(8);
    }
    let mut need_tail = base_lossy || ext_lossy || base.len() > 8 || reserved_short_name(&base);
    for tail in 0..1_000_000u32 {
        let candidate_base: Vec<u8> = if !need_tail && tail == 0 {
            base.clone()
        } else {
            let suffix = if tail == 0 {
                Vec::new()
            } else {
                let mut text = String::new();
                text.push('~');
                for ch in tail.to_string().chars() {
                    text.push(ch);
                }
                text.into_bytes()
            };
            if suffix.len() >= 8 {
                continue;
            }
            let keep = 8usize.saturating_sub(suffix.len());
            let mut value = base.get(..keep.min(base.len())).unwrap_or(&base).to_vec();
            value.extend_from_slice(&suffix);
            value
        };
        if candidate_base.is_empty() || candidate_base.len() > 8 {
            continue;
        }
        let mut short = [b' '; 11];
        if let Some(slot) = short.get_mut(..candidate_base.len()) {
            slot.copy_from_slice(&candidate_base);
        }
        if let Some(slot) = short.get_mut(8..8 + ext.len()) {
            slot.copy_from_slice(&ext);
        }
        let collision = existing.contains(&short);
        if !collision {
            return Ok(short);
        }
        need_tail = true;
    }
    Err(KernelError::Abi(Errno::ENOSPC))
}

/// Standard FAT short-name checksum used by LFN entries.
pub(crate) fn short_name_checksum(short: &[u8; 11]) -> u8 {
    let mut sum = 0u8;
    for byte in short {
        sum = ((sum & 1) << 7).wrapping_add(sum >> 1).wrapping_add(*byte);
    }
    sum
}

fn lfn_char(units: &[u16], index: usize) -> u16 {
    if let Some(unit) = units.get(index) {
        *unit
    } else if index == units.len() {
        0
    } else {
        0xFFFF
    }
}

fn write_lfn_chars(slot: &mut DirEntryBytes, units: &[u16], start: usize) {
    let mut places = [(1usize, 5usize), (14usize, 6usize), (28usize, 2usize)];
    let mut unit_index = start;
    for (offset, count) in &mut places {
        for index in 0..*count {
            let value = lfn_char(units, unit_index);
            let pos = *offset + index * 2;
            if let Some(pair) = slot.get_mut(pos..pos + 2) {
                pair.copy_from_slice(&value.to_le_bytes());
            }
            unit_index += 1;
        }
    }
}

/// Encode the LFN entries for `name` in on-disk order (highest ordinal first).
pub(crate) fn encode_lfn(name: &str, short: &[u8; 11]) -> KernelResult<Vec<DirEntryBytes>> {
    let mut units: Vec<u16> = Vec::new();
    for ch in name.chars() {
        let mut buffer = [0u16; 2];
        let encoded = ch.encode_utf16(&mut buffer);
        for unit in encoded {
            if units.try_reserve(1).is_err() {
                return Err(KernelError::NoMemory);
            }
            units.push(*unit);
        }
    }
    if units.is_empty() || units.len() > 255 {
        return Err(KernelError::Abi(Errno::EINVAL));
    }
    let count = units.len().div_ceil(13);
    if count > 20 {
        return Err(KernelError::Abi(Errno::ENAMETOOLONG));
    }
    let checksum = short_name_checksum(short);
    let mut slots = Vec::new();
    if slots.try_reserve_exact(count).is_err() {
        return Err(KernelError::NoMemory);
    }
    for chunk in (0..count).rev() {
        let mut slot = [0u8; 32];
        let ordinal = u8::try_from(chunk + 1).map_err(|_| KernelError::Corrupted)?;
        slot[0] = if chunk == count - 1 {
            ordinal | 0x40
        } else {
            ordinal
        };
        slot[11] = ATTR_LFN;
        slot[12] = 0;
        slot[13] = checksum;
        write_lfn_chars(&mut slot, &units, chunk * 13);
        slots.push(slot);
    }
    Ok(slots)
}

/// Extract the 13 UTF-16 code units stored in one LFN entry.
pub(crate) fn lfn_entry_chars(entry: &[u8]) -> Option<[u16; 13]> {
    if entry.len() != 32 || entry[11] & ATTR_LFN_MASK != ATTR_LFN {
        return None;
    }
    let mut units = [0u16; 13];
    let mut index = 0usize;
    for (offset, count) in [(1usize, 5usize), (14usize, 6usize), (28usize, 2usize)] {
        for item in 0..count {
            let pos = offset + item * 2;
            let bytes = entry.get(pos..pos + 2)?;
            units[index] = u16::from_le_bytes([bytes[0], bytes[1]]);
            index += 1;
        }
    }
    Some(units)
}

/// Decode UTF-16 units into a Rust string, replacing unpaired surrogates.
pub(crate) fn decode_utf16(units: &[u16]) -> KernelResult<String> {
    let mut output = String::new();
    for result in char::decode_utf16(units.iter().copied().take_while(|unit| *unit != 0)) {
        output.push(result.unwrap_or('\u{FFFD}'));
    }
    Ok(output)
}

/// Display form of an 8.3 short name, applying NT case bits.
pub(crate) fn short_name_display(short: &[u8; 11], ntres: u8) -> String {
    let mut raw = *short;
    if raw[0] == 0x05 {
        raw[0] = 0xE5;
    }
    let base_end = raw
        .get(..8)
        .and_then(|bytes| bytes.iter().rposition(|byte| *byte != b' '))
        .map_or(0, |index| index + 1);
    let ext_end = raw
        .get(8..11)
        .and_then(|bytes| bytes.iter().rposition(|byte| *byte != b' '))
        .map_or(0, |index| index + 1);
    let mut output = String::new();
    let lower_base = ntres & 0x08 != 0;
    let lower_ext = ntres & 0x10 != 0;
    for byte in raw.get(..base_end).unwrap_or(&[]) {
        let byte = if lower_base {
            byte.to_ascii_lowercase()
        } else {
            *byte
        };
        if byte.is_ascii() && byte >= 0x20 {
            output.push(char::from(byte));
        }
    }
    if ext_end > 0 {
        output.push('.');
        for byte in raw.get(8..8 + ext_end).unwrap_or(&[]) {
            let byte = if lower_ext {
                byte.to_ascii_lowercase()
            } else {
                *byte
            };
            if byte.is_ascii() && byte >= 0x20 {
                output.push(char::from(byte));
            }
        }
    }
    output
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let month_index = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * month_index + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year, month, day)
}

/// Convert a DOS date/time pair into seconds since the Unix epoch.
pub(crate) fn dos_to_unix(date: u16, time: u16) -> i64 {
    let day = i64::from(date & 0x1F);
    let month = i64::from((date >> 5) & 0x0F);
    let year = i64::from((date >> 9) & 0x7F) + 1980;
    if !(1..=31).contains(&day) || !(1..=12).contains(&month) || year < 1980 {
        return 0;
    }
    let hour = i64::from((time >> 11) & 0x1F);
    let minute = i64::from((time >> 5) & 0x3F);
    let second = i64::from(time & 0x1F) * 2;
    let days = days_from_civil(year, month, day);
    days * 86_400 + hour * 3_600 + minute * 60 + second
}

/// Convert Unix seconds into a DOS `(date, time)` pair clamped to 1980..2107.
pub(crate) fn unix_to_dos(seconds: i64) -> (u16, u16) {
    let min = days_from_civil(1980, 1, 1) * 86_400;
    let max = days_from_civil(2107, 12, 31) * 86_400 + 23 * 3_600 + 59 * 60 + 58;
    let clamped = seconds.clamp(min, max);
    let days = clamped.div_euclid(86_400);
    let within = clamped.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = within / 3_600;
    let minute = (within % 3_600) / 60;
    let second = (within % 60) & !1;
    let year_bits = u16::try_from(year - 1980).unwrap_or(0) & 0x7F;
    let month_bits = u16::try_from(month).unwrap_or(1) & 0x0F;
    let day_bits = u16::try_from(day).unwrap_or(1) & 0x1F;
    let date = (year_bits << 9) | (month_bits << 5) | day_bits;
    let time = ((u16::try_from(hour).unwrap_or(0) & 0x1F) << 11)
        | ((u16::try_from(minute).unwrap_or(0) & 0x3F) << 5)
        | (u16::try_from(second / 2).unwrap_or(0) & 0x1F);
    (date, time)
}
