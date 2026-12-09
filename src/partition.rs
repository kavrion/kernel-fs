//! MBR and GPT primary partition tables.
//!
//! The parser reads through [`BlockDevice`] and returns a small descriptor per
//! partition. Only primary MBR entries and the primary GPT header are read:
//! extended MBR partitions return [`KernelError::NotSupported`] instead of
//! walking EBRs. A protective MBR (type `0xEE` in the first slot) switches the
//! parser to GPT.
//!
//! [`BlockDevice`] does not expose a capacity, so [`read_partitions`] can only
//! detect arithmetic overflow. Callers that know the medium size should use
//! [`read_partitions_with_capacity`], which also rejects entries that end past
//! the device.
//!
//! GPT entry arrays are capped at 256 entries of at most 4096 bytes each; the
//! primary header is read from LBA 1 and the entries from the header-provided
//! LBA. Logical block sizes must be a multiple of [`SECTOR_SIZE`] and at least
//! one sector.

use alloc::vec;
use alloc::vec::Vec;

use kernel_core::{KernelError, KernelResult};

use crate::block::{BlockDevice, SECTOR_SIZE, crc32_ieee, read_sectors};

/// Partition scheme and type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartitionKind {
    /// MBR partition with its 8-bit type code.
    Mbr(u8),
    /// GPT partition.
    Gpt,
}

/// One primary partition entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Partition {
    /// One-based partition index; GPT keeps the original entry slot.
    pub index: u32,
    /// First 512-byte sector.
    pub start_lba: u64,
    /// Number of 512-byte sectors.
    pub sectors: u64,
    /// Scheme and type of the entry.
    pub kind: PartitionKind,
}

/// Read the primary partition table.
///
/// An empty or unrecognized table returns an empty vector. A corrupt MBR/GPT
/// returns [`KernelError::Corrupted`], and device errors are propagated. Since
/// [`BlockDevice`] has no capacity method, only arithmetic overflow is checked;
/// use [`read_partitions_with_capacity`] when the medium size is known.
pub fn read_partitions(device: &dyn BlockDevice) -> KernelResult<Vec<Partition>> {
    read_partitions_with_capacity(device, None)
}

/// Read the primary partition table and validate ranges against a capacity.
///
/// `capacity_sectors` is expressed in 512-byte sectors, like the fields stored
/// in MBR and GPT. A partition whose end is past the capacity is reported as
/// [`KernelError::Corrupted`].
pub fn read_partitions_with_capacity(
    device: &dyn BlockDevice,
    capacity_sectors: Option<u64>,
) -> KernelResult<Vec<Partition>> {
    read_mbr(device, capacity_sectors)
}

const MBR_ENTRY_OFFSET: usize = 446;
const MBR_ENTRY_SIZE: usize = 16;
const MBR_ENTRIES: usize = 4;
const MBR_SIGNATURE_OFFSET: usize = 510;
const MBR_TYPE_OFFSET: usize = 4;
const MBR_TYPE_PROTECTIVE: u8 = 0xEE;
const MBR_TYPE_EXTENDED_CHS: u8 = 0x05;
const MBR_TYPE_EXTENDED_LBA: u8 = 0x0F;
const MBR_TYPE_LINUX_EXTENDED: u8 = 0x85;

fn read_mbr(device: &dyn BlockDevice, capacity: Option<u64>) -> KernelResult<Vec<Partition>> {
    let mut sector = [0u8; SECTOR_SIZE as usize];
    read_sectors(device, 0, &mut sector)?;
    if sector[MBR_SIGNATURE_OFFSET] != 0x55 || sector[MBR_SIGNATURE_OFFSET + 1] != 0xAA {
        return Ok(Vec::new());
    }
    if sector[MBR_ENTRY_OFFSET + MBR_TYPE_OFFSET] == MBR_TYPE_PROTECTIVE {
        return read_gpt(device, capacity);
    }

    let mut partitions = Vec::new();
    for index in 0..MBR_ENTRIES {
        let base = MBR_ENTRY_OFFSET + index * MBR_ENTRY_SIZE;
        let kind = sector[base + MBR_TYPE_OFFSET];
        let start = u64::from(le_u32(&sector, base + 8));
        let sectors = u64::from(le_u32(&sector, base + 12));
        if kind == 0 || start == 0 || sectors == 0 {
            continue;
        }
        if matches!(
            kind,
            MBR_TYPE_EXTENDED_CHS | MBR_TYPE_EXTENDED_LBA | MBR_TYPE_LINUX_EXTENDED
        ) {
            return Err(KernelError::NotSupported);
        }
        validate_range(start, sectors, capacity)?;
        partitions.push(Partition {
            index: index as u32 + 1,
            start_lba: start,
            sectors,
            kind: PartitionKind::Mbr(kind),
        });
    }
    Ok(partitions)
}

const GPT_HEADER_LBA: u64 = 1;
const GPT_HEADER_SIZE_MIN: usize = 92;
const GPT_HEADER_SIZE_MAX: usize = 512;
const GPT_MAX_ENTRIES: u32 = 256;
const GPT_ENTRY_SIZE_MIN: usize = 128;
const GPT_ENTRY_SIZE_MAX: usize = 4096;
const GPT_ENTRY_ALIGN: usize = 8;

fn read_gpt(device: &dyn BlockDevice, capacity: Option<u64>) -> KernelResult<Vec<Partition>> {
    let mut header = [0u8; SECTOR_SIZE as usize];
    read_sectors(device, GPT_HEADER_LBA, &mut header)?;
    if &header[..8] != b"EFI PART" {
        return Err(KernelError::Corrupted);
    }

    let header_size = le_u32(&header, 12) as usize;
    if !(GPT_HEADER_SIZE_MIN..=GPT_HEADER_SIZE_MAX).contains(&header_size) {
        return Err(KernelError::Corrupted);
    }
    let stored_header_crc = le_u32(&header, 16);
    let mut crc_header = header;
    crc_header[16..20].fill(0);
    if crc32_ieee(&crc_header[..header_size]) != stored_header_crc {
        return Err(KernelError::Corrupted);
    }
    if le_u64(&header, 24) != GPT_HEADER_LBA {
        return Err(KernelError::Corrupted);
    }

    let entries_lba = le_u64(&header, 72);
    let entry_count = le_u32(&header, 80);
    if entry_count > GPT_MAX_ENTRIES {
        return Err(KernelError::Corrupted);
    }
    let entry_size = le_u32(&header, 84) as usize;
    if entry_size < GPT_ENTRY_SIZE_MIN
        || !entry_size.is_multiple_of(GPT_ENTRY_ALIGN)
        || entry_size > GPT_ENTRY_SIZE_MAX
    {
        return Err(KernelError::Corrupted);
    }
    let stored_entries_crc = le_u32(&header, 88);

    let total = (entry_count as usize)
        .checked_mul(entry_size)
        .ok_or(KernelError::Corrupted)?;
    if entry_count == 0 {
        return if stored_entries_crc == crc32_ieee(&[]) {
            Ok(Vec::new())
        } else {
            Err(KernelError::Corrupted)
        };
    }

    let table_sectors = total.div_ceil(SECTOR_SIZE as usize);
    let table_bytes = table_sectors
        .checked_mul(SECTOR_SIZE as usize)
        .ok_or(KernelError::Corrupted)?;
    if let Some(capacity) = capacity {
        let end = entries_lba
            .checked_add(table_sectors as u64)
            .ok_or(KernelError::Corrupted)?;
        if end > capacity {
            return Err(KernelError::Corrupted);
        }
    }

    let mut table = vec![0u8; table_bytes];
    read_sectors(device, entries_lba, &mut table)?;
    if crc32_ieee(&table[..total]) != stored_entries_crc {
        return Err(KernelError::Corrupted);
    }

    let mut partitions = Vec::new();
    for (slot, entry) in table[..total].chunks_exact(entry_size).enumerate() {
        if entry[..16].iter().all(|byte| *byte == 0) {
            continue;
        }
        let first_lba = le_u64(entry, 32);
        let last_lba = le_u64(entry, 40);
        if first_lba == 0 {
            return Err(KernelError::Corrupted);
        }
        let sectors = last_lba
            .checked_sub(first_lba)
            .and_then(|span| span.checked_add(1))
            .ok_or(KernelError::Corrupted)?;
        validate_range(first_lba, sectors, capacity)?;
        partitions.push(Partition {
            index: slot as u32 + 1,
            start_lba: first_lba,
            sectors,
            kind: PartitionKind::Gpt,
        });
    }
    Ok(partitions)
}

fn validate_range(start: u64, sectors: u64, capacity: Option<u64>) -> KernelResult<()> {
    if sectors == 0 {
        return Err(KernelError::Corrupted);
    }
    let end = start.checked_add(sectors).ok_or(KernelError::Corrupted)?;
    if capacity.is_some_and(|limit| end > limit) {
        return Err(KernelError::Corrupted);
    }
    Ok(())
}

fn le_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn le_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use kernel_core::KernelError;

    use super::*;
    use crate::block::test_support::VecBlockDevice;

    const CAPACITY: u64 = 256;

    fn mbr_image(entries: &[(usize, u8, u32, u32)]) -> Vec<u8> {
        let mut image = vec![0u8; CAPACITY as usize * SECTOR_SIZE as usize];
        image[MBR_SIGNATURE_OFFSET] = 0x55;
        image[MBR_SIGNATURE_OFFSET + 1] = 0xAA;
        for &(slot, kind, start, sectors) in entries {
            let base = MBR_ENTRY_OFFSET + slot * MBR_ENTRY_SIZE;
            image[base + MBR_TYPE_OFFSET] = kind;
            image[base + 8..base + 12].copy_from_slice(&start.to_le_bytes());
            image[base + 12..base + 16].copy_from_slice(&sectors.to_le_bytes());
        }
        image
    }

    fn device(image: Vec<u8>) -> VecBlockDevice {
        VecBlockDevice::from_bytes(SECTOR_SIZE as u32, image)
    }

    #[test]
    fn mbr_reads_one_and_two_partitions() {
        let one = device(mbr_image(&[(0, 0x83, 64, 8)]));
        assert_eq!(
            read_partitions(&one),
            Ok(vec![Partition {
                index: 1,
                start_lba: 64,
                sectors: 8,
                kind: PartitionKind::Mbr(0x83),
            }])
        );

        let two = device(mbr_image(&[(0, 0x83, 64, 8), (2, 0x07, 80, 16)]));
        assert_eq!(
            read_partitions(&two),
            Ok(vec![
                Partition {
                    index: 1,
                    start_lba: 64,
                    sectors: 8,
                    kind: PartitionKind::Mbr(0x83),
                },
                Partition {
                    index: 3,
                    start_lba: 80,
                    sectors: 16,
                    kind: PartitionKind::Mbr(0x07),
                },
            ])
        );
    }

    #[test]
    fn mbr_ignores_empty_entries() {
        let image = mbr_image(&[
            (0, 0x83, 64, 8),
            (1, 0, 100, 4),
            (2, 0x83, 0, 4),
            (3, 0x83, 100, 0),
        ]);
        let partitions = read_partitions(&device(image)).unwrap();
        assert_eq!(partitions.len(), 1);
        assert_eq!(partitions[0].index, 1);
    }

    #[test]
    fn mbr_without_signature_is_empty() {
        let image = vec![0u8; CAPACITY as usize * SECTOR_SIZE as usize];
        assert_eq!(read_partitions(&device(image)), Ok(Vec::new()));
    }

    #[test]
    fn mbr_rejects_extended_entries() {
        let image = mbr_image(&[(0, 0x83, 64, 8), (1, 0x05, 100, 16)]);
        assert_eq!(
            read_partitions(&device(image)),
            Err(KernelError::NotSupported)
        );
    }

    #[test]
    fn mbr_checks_capacity() {
        let image = mbr_image(&[(0, 0x83, 250, 16)]);
        let device = device(image);
        assert_eq!(
            read_partitions_with_capacity(&device, Some(CAPACITY)),
            Err(KernelError::Corrupted)
        );
    }

    #[test]
    fn device_smaller_than_one_sector_is_io() {
        let empty = VecBlockDevice::from_bytes(SECTOR_SIZE as u32, Vec::new());
        assert_eq!(read_partitions(&empty), Err(KernelError::Io));
    }

    #[derive(Clone, Copy)]
    struct GptEntry {
        kind: u8,
        first: u64,
        last: u64,
    }

    fn gpt_image(entries: [GptEntry; 4], capacity: u64) -> Vec<u8> {
        let mut image = vec![0u8; capacity as usize * SECTOR_SIZE as usize];
        image[MBR_ENTRY_OFFSET + MBR_TYPE_OFFSET] = MBR_TYPE_PROTECTIVE;
        image[MBR_ENTRY_OFFSET + 8..MBR_ENTRY_OFFSET + 12].copy_from_slice(&1u32.to_le_bytes());
        image[MBR_ENTRY_OFFSET + 12..MBR_ENTRY_OFFSET + 16]
            .copy_from_slice(&((capacity - 1) as u32).to_le_bytes());
        image[MBR_SIGNATURE_OFFSET] = 0x55;
        image[MBR_SIGNATURE_OFFSET + 1] = 0xAA;

        let mut table = [0u8; 512];
        for (slot, entry) in entries.iter().enumerate() {
            if entry.kind == 0 {
                continue;
            }
            let base = slot * 128;
            table[base..base + 16].fill(0xA0 | entry.kind);
            table[base + 16..base + 32].fill(slot as u8 + 1);
            table[base + 32..base + 40].copy_from_slice(&entry.first.to_le_bytes());
            table[base + 40..base + 48].copy_from_slice(&entry.last.to_le_bytes());
        }
        let entries_crc = crc32_ieee(&table);
        let entries_offset = 2 * SECTOR_SIZE as usize;
        image[entries_offset..entries_offset + table.len()].copy_from_slice(&table);

        let header = SECTOR_SIZE as usize;
        image[header..header + 8].copy_from_slice(b"EFI PART");
        image[header + 8..header + 12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        image[header + 12..header + 16].copy_from_slice(&92u32.to_le_bytes());
        image[header + 24..header + 32].copy_from_slice(&1u64.to_le_bytes());
        image[header + 32..header + 40].copy_from_slice(&(capacity - 1).to_le_bytes());
        image[header + 40..header + 48].copy_from_slice(&34u64.to_le_bytes());
        image[header + 48..header + 56].copy_from_slice(&(capacity - 2).to_le_bytes());
        image[header + 56..header + 72].fill(0x11);
        image[header + 72..header + 80].copy_from_slice(&2u64.to_le_bytes());
        image[header + 80..header + 84].copy_from_slice(&4u32.to_le_bytes());
        image[header + 84..header + 88].copy_from_slice(&128u32.to_le_bytes());
        image[header + 88..header + 92].copy_from_slice(&entries_crc.to_le_bytes());
        fix_header_crc(&mut image);
        image
    }

    fn fix_header_crc(image: &mut [u8]) {
        let header = SECTOR_SIZE as usize;
        image[header + 16..header + 20].fill(0);
        let crc = crc32_ieee(&image[header..header + 92]);
        image[header + 16..header + 20].copy_from_slice(&crc.to_le_bytes());
    }

    fn valid_gpt() -> [GptEntry; 4] {
        [
            GptEntry {
                kind: 0x83,
                first: 40,
                last: 49,
            },
            GptEntry {
                kind: 0,
                first: 0,
                last: 0,
            },
            GptEntry {
                kind: 0x07,
                first: 20,
                last: 29,
            },
            GptEntry {
                kind: 0,
                first: 0,
                last: 0,
            },
        ]
    }

    #[test]
    fn gpt_reads_entries_and_skips_free_slots() {
        let image = gpt_image(valid_gpt(), CAPACITY);
        assert_eq!(
            read_partitions(&device(image)),
            Ok(vec![
                Partition {
                    index: 1,
                    start_lba: 40,
                    sectors: 10,
                    kind: PartitionKind::Gpt,
                },
                Partition {
                    index: 3,
                    start_lba: 20,
                    sectors: 10,
                    kind: PartitionKind::Gpt,
                },
            ])
        );
    }

    #[test]
    fn gpt_rejects_bad_header_crc() {
        let mut image = gpt_image(valid_gpt(), CAPACITY);
        image[SECTOR_SIZE as usize + 56] ^= 0xFF;
        assert_eq!(read_partitions(&device(image)), Err(KernelError::Corrupted));
    }

    #[test]
    fn gpt_rejects_bad_entries_crc() {
        let mut image = gpt_image(valid_gpt(), CAPACITY);
        image[2 * SECTOR_SIZE as usize + 32] ^= 0xFF;
        assert_eq!(read_partitions(&device(image)), Err(KernelError::Corrupted));
    }

    #[test]
    fn gpt_rejects_invalid_header_fields() {
        let mut image = gpt_image(valid_gpt(), CAPACITY);
        image[SECTOR_SIZE as usize + 12..SECTOR_SIZE as usize + 16]
            .copy_from_slice(&120u32.to_le_bytes());
        fix_header_crc(&mut image);
        assert_eq!(
            read_partitions(&device(image.clone())),
            Err(KernelError::Corrupted)
        );

        let mut image = gpt_image(valid_gpt(), CAPACITY);
        image[SECTOR_SIZE as usize + 80..SECTOR_SIZE as usize + 84]
            .copy_from_slice(&257u32.to_le_bytes());
        fix_header_crc(&mut image);
        assert_eq!(read_partitions(&device(image)), Err(KernelError::Corrupted));

        let mut image = gpt_image(valid_gpt(), CAPACITY);
        image[SECTOR_SIZE as usize + 24..SECTOR_SIZE as usize + 32]
            .copy_from_slice(&2u64.to_le_bytes());
        fix_header_crc(&mut image);
        assert_eq!(read_partitions(&device(image)), Err(KernelError::Corrupted));

        let mut image = gpt_image(valid_gpt(), CAPACITY);
        image[SECTOR_SIZE as usize + 12..SECTOR_SIZE as usize + 16]
            .copy_from_slice(&91u32.to_le_bytes());
        fix_header_crc(&mut image);
        assert_eq!(read_partitions(&device(image)), Err(KernelError::Corrupted));
    }

    #[test]
    fn gpt_rejects_invalid_entry_size() {
        for entry_size in [120u32, 132u32, 8192u32] {
            let mut image = gpt_image(valid_gpt(), CAPACITY);
            image[SECTOR_SIZE as usize + 84..SECTOR_SIZE as usize + 88]
                .copy_from_slice(&entry_size.to_le_bytes());
            fix_header_crc(&mut image);
            assert_eq!(read_partitions(&device(image)), Err(KernelError::Corrupted));
        }
    }

    #[test]
    fn gpt_checks_capacity_and_overflow() {
        let beyond = [
            GptEntry {
                kind: 0x83,
                first: 60,
                last: 64,
            },
            GptEntry {
                kind: 0,
                first: 0,
                last: 0,
            },
            GptEntry {
                kind: 0,
                first: 0,
                last: 0,
            },
            GptEntry {
                kind: 0,
                first: 0,
                last: 0,
            },
        ];
        let beyond_device = device(gpt_image(beyond, 64));
        assert_eq!(
            read_partitions_with_capacity(&beyond_device, Some(64)),
            Err(KernelError::Corrupted)
        );

        let huge = [
            GptEntry {
                kind: 0x83,
                first: u64::MAX - 2,
                last: u64::MAX,
            },
            GptEntry {
                kind: 0,
                first: 0,
                last: 0,
            },
            GptEntry {
                kind: 0,
                first: 0,
                last: 0,
            },
            GptEntry {
                kind: 0,
                first: 0,
                last: 0,
            },
        ];
        let huge_device = device(gpt_image(huge, CAPACITY));
        assert_eq!(read_partitions(&huge_device), Err(KernelError::Corrupted));
    }

    #[test]
    fn gpt_without_signature_is_corrupt() {
        let mut image = gpt_image(valid_gpt(), CAPACITY);
        image[SECTOR_SIZE as usize] = b'X';
        assert_eq!(read_partitions(&device(image)), Err(KernelError::Corrupted));
    }
}
