// user/cowfs/src/gpt.rs
//! Minimal GPT partition locator for `cowfs` data and read-only `pkgstore` partitions.

use cowfs_core::FsError;
use myos_abi::{COWFS_PART_TYPE_GUID, PKGSTORE_PART_TYPE_GUID};

pub trait RawSectorReader {
    fn read_sector(&mut self, lba: u64, out: &mut [u8; 512]) -> Result<(), FsError>;
}

pub fn find_partition_by_guid(
    reader: &mut impl RawSectorReader,
    target_guid: &[u8; 16],
) -> Result<(u64, u64), FsError> {
    let mut hdr = [0u8; 512];
    reader.read_sector(1, &mut hdr)?;
    if &hdr[0..8] != b"EFI PART" {
        return Err(FsError::Corrupt);
    }
    let entries_lba = u64::from_le_bytes(hdr[72..80].try_into().unwrap());
    let count = u32::from_le_bytes(hdr[80..84].try_into().unwrap());
    let entry_size = u32::from_le_bytes(hdr[84..88].try_into().unwrap()) as usize;
    if entry_size < 128 || count == 0 {
        return Err(FsError::Corrupt);
    }

    let entries_per_sector = 512 / entry_size;
    let mut sec = [0u8; 512];
    for idx in 0..(count as usize) {
        let s_idx = idx / entries_per_sector;
        let in_sec = (idx % entries_per_sector) * entry_size;
        if idx % entries_per_sector == 0 {
            reader.read_sector(entries_lba + s_idx as u64, &mut sec)?;
        }
        if &sec[in_sec..in_sec + 16] == target_guid {
            let first_lba = u64::from_le_bytes(sec[in_sec + 32..in_sec + 40].try_into().unwrap());
            let last_lba = u64::from_le_bytes(sec[in_sec + 40..in_sec + 48].try_into().unwrap());
            if last_lba >= first_lba {
                return Ok((first_lba, last_lba - first_lba + 1));
            }
        }
    }
    Err(FsError::NotFound)
}

pub fn find_cowfs_partition(reader: &mut impl RawSectorReader) -> Result<(u64, u64), FsError> {
    find_partition_by_guid(reader, &COWFS_PART_TYPE_GUID)
}

pub fn find_pkgstore_partition(reader: &mut impl RawSectorReader) -> Result<(u64, u64), FsError> {
    find_partition_by_guid(reader, &PKGSTORE_PART_TYPE_GUID)
}
