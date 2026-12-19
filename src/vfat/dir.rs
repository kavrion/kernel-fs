//! FAT directory parsing, entry encoding and free-slot management.

use alloc::string::String;
use alloc::vec::Vec;

use kernel_abi::Errno;
use kernel_core::{KernelError, KernelResult};

use super::name::{
    ATTR_DIRECTORY, ATTR_LFN, ATTR_LFN_MASK, ATTR_VOLUME_ID, DirEntryBytes, decode_utf16,
    dos_to_unix, encode_lfn, lfn_entry_chars, short_name_checksum, short_name_display, unix_to_dos,
};
use super::{Geometry, VFatState};

/// Timestamps decoded from a short directory entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EntryTimes {
    pub(crate) atime: i64,
    pub(crate) mtime: i64,
    pub(crate) ctime: i64,
}

impl EntryTimes {
    pub(crate) fn from_now(now: i64) -> Self {
        Self {
            atime: now,
            mtime: now,
            ctime: now,
        }
    }
}

/// Decoded directory entry with its position inside the directory.
#[derive(Clone, Debug)]
pub(crate) struct DirEntryInfo {
    pub(crate) name: String,
    pub(crate) short_name: [u8; 11],
    pub(crate) attr: u8,
    pub(crate) first_cluster: u32,
    pub(crate) size: u32,
    pub(crate) entry_linear: u64,
    pub(crate) lfn_start_linear: u64,
    pub(crate) lfn_count: u8,
    pub(crate) times: EntryTimes,
}

impl DirEntryInfo {
    pub(crate) fn is_dir(&self) -> bool {
        self.attr & ATTR_DIRECTORY != 0
    }

    pub(crate) fn is_dot(&self) -> bool {
        self.name == "." || self.name == ".."
    }
}

/// Snapshot of one directory: cluster chain plus raw directory bytes.
pub(crate) struct DirView {
    pub(crate) chain: Vec<u32>,
    pub(crate) raw: Vec<u8>,
    pub(crate) fixed_slots: Option<u32>,
    pub(crate) dir_cluster: u32,
}

impl DirView {
    /// Number of 32-byte slots present in the directory image.
    pub(crate) fn slot_count(&self) -> usize {
        match self.fixed_slots {
            Some(slots) => slots as usize,
            None => self.raw.len() / 32,
        }
    }
}

/// Read a directory into memory.
pub(crate) fn read_dir_view(state: &VFatState, dir_cluster: u32) -> KernelResult<DirView> {
    let geom = state.geom;
    if dir_cluster == 0 {
        if !geom.fixed_root() {
            return Err(KernelError::Corrupted);
        }
        let bytes = usize::try_from(geom.root_dir_sectors)
            .ok()
            .and_then(|sectors| sectors.checked_mul(512))
            .ok_or(KernelError::Corrupted)?;
        let mut raw = Vec::new();
        if raw.try_reserve_exact(bytes).is_err() {
            return Err(KernelError::NoMemory);
        }
        raw.resize(bytes, 0);
        for index in 0..geom.root_dir_sectors {
            let sector = geom.first_root_sector + index;
            let start = (index as usize) * 512;
            let slice = raw
                .get_mut(start..start + 512)
                .ok_or(KernelError::Corrupted)?;
            let mut buffer = [0u8; 512];
            state.read_bytes(u64::from(sector) * 512, &mut buffer)?;
            slice.copy_from_slice(&buffer);
        }
        return Ok(DirView {
            chain: Vec::new(),
            raw,
            fixed_slots: Some(geom.fixed_root_slots()),
            dir_cluster,
        });
    }
    let chain = state.cluster_chain(dir_cluster)?;
    if chain.is_empty() {
        return Err(KernelError::Corrupted);
    }
    let cluster_bytes =
        usize::try_from(geom.cluster_bytes()).map_err(|_| KernelError::Corrupted)?;
    let total = chain
        .len()
        .checked_mul(cluster_bytes)
        .ok_or(KernelError::NoMemory)?;
    let mut raw = Vec::new();
    if raw.try_reserve_exact(total).is_err() {
        return Err(KernelError::NoMemory);
    }
    raw.resize(total, 0);
    for (index, cluster) in chain.iter().enumerate() {
        let sector = geom.cluster_sector(*cluster)?;
        let base = index * cluster_bytes;
        for offset in 0..geom.sectors_per_cluster {
            let mut buffer = [0u8; 512];
            state.read_bytes(u64::from(sector + offset) * 512, &mut buffer)?;
            let start = base + (offset as usize) * 512;
            let slice = raw
                .get_mut(start..start + 512)
                .ok_or(KernelError::Corrupted)?;
            slice.copy_from_slice(&buffer);
        }
    }
    Ok(DirView {
        chain,
        raw,
        fixed_slots: None,
        dir_cluster,
    })
}

/// Translate a linear directory offset into an absolute volume byte offset.
pub(crate) fn slot_abs(
    geom: &Geometry,
    dir_cluster: u32,
    chain: &[u32],
    linear: u64,
) -> KernelResult<u64> {
    if dir_cluster == 0 {
        return u64::from(geom.first_root_sector)
            .checked_mul(512)
            .and_then(|base| base.checked_add(linear))
            .ok_or(KernelError::Corrupted);
    }
    let cluster_bytes = u64::from(geom.cluster_bytes());
    if cluster_bytes == 0 {
        return Err(KernelError::Corrupted);
    }
    let index = usize::try_from(linear / cluster_bytes).map_err(|_| KernelError::Corrupted)?;
    let within = linear % cluster_bytes;
    let cluster = *chain.get(index).ok_or(KernelError::Corrupted)?;
    let sector = geom.cluster_sector(cluster)?;
    u64::from(sector)
        .checked_mul(512)
        .and_then(|base| base.checked_add(within))
        .ok_or(KernelError::Corrupted)
}

fn parse_short_cluster(slot: &[u8], fat_bits: u8) -> u32 {
    if slot.len() < 32 {
        return 0;
    }
    let low = u32::from(u16::from_le_bytes([slot[26], slot[27]]));
    if fat_bits == 32 {
        let high = u32::from(u16::from_le_bytes([slot[20], slot[21]]));
        ((high << 16) | low) & 0x0FFF_FFFF
    } else {
        low
    }
}

fn decode_lfn_name(pending: &[(u8, [u16; 13])], short: &[u8; 11], checksum: u8) -> Option<String> {
    if checksum != short_name_checksum(short) || pending.is_empty() {
        return None;
    }
    let count = pending.len();
    if count > 20 {
        return None;
    }
    let mut units: Vec<u16> = Vec::new();
    for ordinal in 1..=count {
        let (_, chars) = pending
            .iter()
            .find(|(stored, _)| usize::from(*stored) == ordinal)?;
        if units.try_reserve(chars.len()).is_err() {
            return None;
        }
        units.extend_from_slice(chars);
    }
    while units.last() == Some(&0xFFFF) {
        units.pop();
    }
    if let Some(position) = units.iter().position(|unit| *unit == 0) {
        units.truncate(position);
    }
    if units.is_empty() {
        return None;
    }
    decode_utf16(&units).ok()
}

/// Parse every live entry of a directory view.
pub(crate) fn parse_entries(state: &VFatState, view: &DirView) -> KernelResult<Vec<DirEntryInfo>> {
    let geom = state.geom;
    let mut entries = Vec::new();
    let mut pending: Vec<(u8, [u16; 13])> = Vec::new();
    let mut pending_start = 0u64;
    let mut pending_count = 0u8;
    let slots = view.slot_count();
    for index in 0..slots {
        let linear = (index as u64) * 32;
        let offset = index * 32;
        let slot = view
            .raw
            .get(offset..offset + 32)
            .ok_or(KernelError::Corrupted)?;
        let first = slot[0];
        if first == 0x00 {
            break;
        }
        if first == 0xE5 {
            pending.clear();
            pending_count = 0;
            continue;
        }
        let attr = slot[11];
        if attr & ATTR_LFN_MASK == ATTR_LFN {
            let raw_ordinal = slot[0];
            let ordinal = raw_ordinal & 0x1F;
            let is_last = raw_ordinal & 0x40 != 0;
            let checksum = slot[13];
            let Some(chars) = lfn_entry_chars(slot) else {
                pending.clear();
                pending_count = 0;
                continue;
            };
            if ordinal == 0 || ordinal > 20 || slot[12] != 0 {
                pending.clear();
                pending_count = 0;
                continue;
            }
            if is_last || pending.is_empty() {
                pending.clear();
                pending_start = linear;
                pending_count = 0;
            }
            if pending.try_reserve(1).is_err() {
                return Err(KernelError::NoMemory);
            }
            pending.push((ordinal, chars));
            pending_count = pending_count.saturating_add(1);
            // Stash checksum in the high bit of the ordinal storage is not
            // needed; verify against each short entry's checksum below by
            // keeping it in a side channel.
            if is_last {
                // Store checksum in the top bits of a sentinel entry is too
                // hacky; instead validate by checking every LFN entry when the
                // short entry arrives.
            }
            let _ = checksum;
            continue;
        }
        if attr & ATTR_VOLUME_ID != 0 {
            pending.clear();
            pending_count = 0;
            continue;
        }
        let mut short = [b' '; 11];
        short.copy_from_slice(slot.get(..11).ok_or(KernelError::Corrupted)?);
        let ntres = slot[12];
        let short_display = short_name_display(&short, ntres);
        let lfn_checksum = {
            // The checksum byte lives in the first LFN entry of the run; any
            // entry in the run carries the same value.
            let mut checksum = None;
            for back in 1..=usize::from(pending_count) {
                let prev_linear = linear.checked_sub((back as u64) * 32);
                let prev_index = prev_linear
                    .and_then(|value| usize::try_from(value / 32).ok())
                    .and_then(|slot_index| slot_index.checked_mul(32));
                if let Some(prev_index) = prev_index
                    && let Some(prev) = view.raw.get(prev_index..prev_index + 32)
                    && prev[11] & ATTR_LFN_MASK == ATTR_LFN
                {
                    checksum = Some(prev[13]);
                    break;
                }
            }
            checksum
        };
        let name = match lfn_checksum {
            Some(checksum) => decode_lfn_name(&pending, &short, checksum).unwrap_or(short_display),
            None => short_display,
        };
        let first_cluster = parse_short_cluster(slot, geom.fat_bits);
        let size = u32::from_le_bytes([slot[28], slot[29], slot[30], slot[31]]);
        let crt_time = u16::from_le_bytes([slot[14], slot[15]]);
        let crt_date = u16::from_le_bytes([slot[16], slot[17]]);
        let acc_date = u16::from_le_bytes([slot[18], slot[19]]);
        let wrt_time = u16::from_le_bytes([slot[22], slot[23]]);
        let wrt_date = u16::from_le_bytes([slot[24], slot[25]]);
        let times = EntryTimes {
            atime: dos_to_unix(acc_date, 0),
            mtime: dos_to_unix(wrt_date, wrt_time),
            ctime: dos_to_unix(crt_date, crt_time),
        };
        entries.push(DirEntryInfo {
            name,
            short_name: short,
            attr,
            first_cluster,
            size,
            entry_linear: linear,
            lfn_start_linear: if pending_count > 0 {
                pending_start
            } else {
                linear
            },
            lfn_count: pending_count,
            times,
        });
        pending.clear();
        pending_count = 0;
    }
    Ok(entries)
}

/// Look up one entry by name (case-insensitive).
pub(crate) fn find_entry(
    state: &VFatState,
    view: &DirView,
    name: &str,
) -> KernelResult<Option<DirEntryInfo>> {
    let entries = parse_entries(state, view)?;
    Ok(entries
        .into_iter()
        .find(|entry| super::name::names_equal(&entry.name, name)))
}

/// Collect the short names of all entries for collision-free generation.
pub(crate) fn existing_short_names(
    state: &VFatState,
    view: &DirView,
) -> KernelResult<Vec<[u8; 11]>> {
    let entries = parse_entries(state, view)?;
    let mut names = Vec::new();
    for entry in entries {
        if names.try_reserve(1).is_err() {
            return Err(KernelError::NoMemory);
        }
        names.push(entry.short_name);
    }
    Ok(names)
}

/// Build a short directory entry image.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_short_entry(
    short: &[u8; 11],
    attr: u8,
    first_cluster: u32,
    size: u32,
    times: EntryTimes,
) -> DirEntryBytes {
    let mut slot = [0u8; 32];
    slot[..11].copy_from_slice(short);
    slot[11] = attr;
    slot[12] = 0;
    slot[13] = 0;
    let (crt_date, crt_time) = unix_to_dos(times.ctime);
    slot[14..16].copy_from_slice(&crt_time.to_le_bytes());
    slot[16..18].copy_from_slice(&crt_date.to_le_bytes());
    let (acc_date, _) = unix_to_dos(times.atime);
    slot[18..20].copy_from_slice(&acc_date.to_le_bytes());
    let high = ((first_cluster >> 16) as u16).to_le_bytes();
    slot[20..22].copy_from_slice(&high);
    let (wrt_date, wrt_time) = unix_to_dos(times.mtime);
    slot[22..24].copy_from_slice(&wrt_time.to_le_bytes());
    slot[24..26].copy_from_slice(&wrt_date.to_le_bytes());
    let low = (first_cluster as u16).to_le_bytes();
    slot[26..28].copy_from_slice(&low);
    slot[28..32].copy_from_slice(&size.to_le_bytes());
    slot
}

fn write_slot(
    state: &VFatState,
    geom: &Geometry,
    dir_cluster: u32,
    chain: &[u32],
    linear: u64,
    slot: &[u8; 32],
) -> KernelResult<()> {
    let offset = slot_abs(geom, dir_cluster, chain, linear)?;
    state.write_bytes(offset, slot)
}

/// Append zeroed clusters to a subdirectory until `slots_needed` free slots
/// are available and return the linear offset of the new run.
pub(crate) fn ensure_free_run(
    state: &mut VFatState,
    view: &mut DirView,
    slots_needed: usize,
) -> KernelResult<u64> {
    let geom = state.geom;
    let slots = view.slot_count();
    let mut run = 0usize;
    for index in 0..slots {
        let offset = index * 32;
        let first = *view.raw.get(offset).ok_or(KernelError::Corrupted)?;
        if first == 0x00 || first == 0xE5 {
            run += 1;
            if run >= slots_needed {
                return Ok(((index + 1 - slots_needed) as u64) * 32);
            }
        } else {
            run = 0;
        }
    }
    if view.dir_cluster == 0 {
        return Err(KernelError::Abi(Errno::ENOSPC));
    }
    let cluster_bytes =
        usize::try_from(geom.cluster_bytes()).map_err(|_| KernelError::Corrupted)?;
    let slots_per_cluster = cluster_bytes / 32;
    if slots_per_cluster == 0 {
        return Err(KernelError::Corrupted);
    }
    let clusters_needed = slots_needed.div_ceil(slots_per_cluster).max(1);
    let linear_start = view.raw.len() as u64;
    for _ in 0..clusters_needed {
        let cluster = state.allocate_cluster()?;
        state.zero_cluster(cluster)?;
        if let Some(last) = view.chain.last().copied() {
            state.write_fat_entry(last, cluster)?;
        } else if view.dir_cluster != 0 {
            return Err(KernelError::Corrupted);
        }
        if view.chain.try_reserve(1).is_err() {
            return Err(KernelError::NoMemory);
        }
        view.chain.push(cluster);
        let old_len = view.raw.len();
        let new_len = old_len
            .checked_add(cluster_bytes)
            .ok_or(KernelError::NoMemory)?;
        if view.raw.try_reserve(cluster_bytes).is_err() {
            return Err(KernelError::NoMemory);
        }
        view.raw.resize(new_len, 0);
    }
    Ok(linear_start)
}

/// Write an LFN sequence plus short entry at `linear`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_entry_slots(
    state: &mut VFatState,
    view: &mut DirView,
    linear: u64,
    name: &str,
    short: &[u8; 11],
    attr: u8,
    first_cluster: u32,
    size: u32,
    times: EntryTimes,
) -> KernelResult<()> {
    let geom = state.geom;
    let lfn = encode_lfn(name, short)?;
    let short_slot = build_short_entry(short, attr, first_cluster, size, times);
    let mut cursor = linear;
    for slot in &lfn {
        write_slot(state, &geom, view.dir_cluster, &view.chain, cursor, slot)?;
        cursor = cursor.checked_add(32).ok_or(KernelError::Corrupted)?;
    }
    write_slot(
        state,
        &geom,
        view.dir_cluster,
        &view.chain,
        cursor,
        &short_slot,
    )?;
    Ok(())
}

/// Create a new entry in `view`, growing the directory when required.
#[allow(clippy::too_many_arguments)]
pub(crate) fn create_entry(
    state: &mut VFatState,
    view: &mut DirView,
    name: &str,
    attr: u8,
    first_cluster: u32,
    size: u32,
    times: EntryTimes,
) -> KernelResult<(DirEntryInfo, [u8; 11])> {
    let existing = existing_short_names(state, view)?;
    let short = super::name::make_short_name(name, &existing)?;
    let lfn = encode_lfn(name, &short)?;
    let slots_needed = lfn.len() + 1;
    let linear = ensure_free_run(state, view, slots_needed)?;
    write_entry_slots(
        state,
        view,
        linear,
        name,
        &short,
        attr,
        first_cluster,
        size,
        times,
    )?;
    let lfn_count = u8::try_from(lfn.len()).map_err(|_| KernelError::Corrupted)?;
    let entry_linear = linear + (lfn.len() as u64) * 32;
    let info = DirEntryInfo {
        name: String::from(name),
        short_name: short,
        attr,
        first_cluster,
        size,
        entry_linear,
        lfn_start_linear: linear,
        lfn_count,
        times,
    };
    Ok((info, short))
}

/// Mark the LFN entries and short slot of an entry as deleted.
pub(crate) fn mark_deleted(
    state: &mut VFatState,
    view: &DirView,
    entry: &DirEntryInfo,
) -> KernelResult<()> {
    let geom = state.geom;
    let count = u64::from(entry.lfn_count) + 1;
    for index in 0..count {
        let linear = entry
            .lfn_start_linear
            .checked_add(index * 32)
            .ok_or(KernelError::Corrupted)?;
        let offset = slot_abs(&geom, view.dir_cluster, &view.chain, linear)?;
        state.write_bytes(offset, &[0xE5])?;
    }
    Ok(())
}

/// Read the 32-byte short entry at an absolute volume offset.
pub(crate) fn read_slot(state: &VFatState, absolute: u64) -> KernelResult<DirEntryBytes> {
    let mut slot = [0u8; 32];
    state.read_bytes(absolute, &mut slot)?;
    Ok(slot)
}

/// Write the 32-byte short entry at an absolute volume offset.
pub(crate) fn write_slot_abs(
    state: &VFatState,
    absolute: u64,
    slot: &DirEntryBytes,
) -> KernelResult<()> {
    state.write_bytes(absolute, slot)
}

/// Update the content fields of an existing short entry.
pub(crate) fn update_short_entry(
    state: &VFatState,
    absolute: u64,
    attr: Option<u8>,
    first_cluster: Option<u32>,
    size: Option<u32>,
    times: Option<EntryTimes>,
) -> KernelResult<()> {
    let mut slot = read_slot(state, absolute)?;
    if let Some(attr) = attr {
        slot[11] = attr;
    }
    if let Some(cluster) = first_cluster {
        let high = ((cluster >> 16) as u16).to_le_bytes();
        slot[20..22].copy_from_slice(&high);
        let low = (cluster as u16).to_le_bytes();
        slot[26..28].copy_from_slice(&low);
    }
    if let Some(size) = size {
        slot[28..32].copy_from_slice(&size.to_le_bytes());
    }
    if let Some(times) = times {
        let (acc_date, _) = unix_to_dos(times.atime);
        slot[18..20].copy_from_slice(&acc_date.to_le_bytes());
        let (wrt_date, wrt_time) = unix_to_dos(times.mtime);
        slot[22..24].copy_from_slice(&wrt_time.to_le_bytes());
        slot[24..26].copy_from_slice(&wrt_date.to_le_bytes());
    }
    write_slot_abs(state, absolute, &slot)
}

/// Compute the absolute byte offset of an entry inside its parent directory.
pub(crate) fn entry_abs(
    state: &VFatState,
    parent_cluster: u32,
    entry_linear: u64,
) -> KernelResult<u64> {
    if parent_cluster == 0 {
        return slot_abs(&state.geom, 0, &[], entry_linear);
    }
    let chain = state.cluster_chain(parent_cluster)?;
    slot_abs(&state.geom, parent_cluster, &chain, entry_linear)
}

/// Whether a directory has no entries besides `.` and `..`.
pub(crate) fn dir_is_empty(state: &VFatState, dir_cluster: u32) -> KernelResult<bool> {
    let view = read_dir_view(state, dir_cluster)?;
    let entries = parse_entries(state, &view)?;
    Ok(entries.iter().all(|entry| entry.is_dot()))
}

/// Update the `..` entry inside `dir_cluster` to point at `parent_cluster`.
pub(crate) fn update_dotdot(
    state: &mut VFatState,
    dir_cluster: u32,
    parent_cluster: u32,
) -> KernelResult<()> {
    let view = read_dir_view(state, dir_cluster)?;
    let entries = parse_entries(state, &view)?;
    let Some(entry) = entries.into_iter().find(|entry| entry.name == "..") else {
        return Err(KernelError::Corrupted);
    };
    let offset = slot_abs(
        &state.geom,
        view.dir_cluster,
        &view.chain,
        entry.entry_linear,
    )?;
    update_short_entry(state, offset, None, Some(parent_cluster), None, None)
}

/// Decode the first-cluster field of a raw short entry.
pub(crate) fn short_entry_cluster(slot: &[u8], fat_bits: u8) -> u32 {
    parse_short_cluster(slot, fat_bits)
}

/// Whether a raw short entry has the directory attribute.
pub(crate) fn short_entry_is_dir(slot: &[u8]) -> bool {
    slot.len() >= 32 && slot[11] & ATTR_DIRECTORY != 0
}
