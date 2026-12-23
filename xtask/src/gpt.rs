// xtask/src/gpt.rs
//! Pure-Rust triple-partition GPT disk builder:
//!   Partition 1: FAT32 EFI System Partition (ESP, 38 MiB)
//!   Partition 2: `cowfs` user-data volume partition (16 MiB, starts at LBA 79872)
//!   Partition 3: `pkgstore` read-only `.pkg` package area (4 MiB)
//! All 446 boot-code bytes at LBA 0..446 remain strictly zero (no BIOS/legacy code).

use myos_abi::{COWFS_PART_TYPE_GUID, PKGSTORE_PART_TYPE_GUID};

const SECTOR_SIZE: usize = 512;
const ALIGN_SECTORS: u64 = 2048; // 1 MiB alignment.
const GPT_ENTRIES_COUNT: u32 = 128;
const GPT_ENTRY_SIZE: u32 = 128;
const GPT_ENTRIES_SECTORS: u64 = ((GPT_ENTRIES_COUNT * GPT_ENTRY_SIZE) as u64) / (SECTOR_SIZE as u64);

const ESP_TYPE_GUID: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];

const DISK_GUID: [u8; 16] = [
    0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x47, 0x70, 0x80, 0x90, 0xA0, 0xB0, 0xC0, 0xD0, 0xE0, 0xF1,
];
const ESP_PART_GUID: [u8; 16] = [
    0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x47, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xF2,
];
const DATA_PART_GUID: [u8; 16] = [
    0x21, 0x22, 0x33, 0x44, 0x55, 0x66, 0x47, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xF3,
];
const PKGS_PART_GUID: [u8; 16] = [
    0x31, 0x22, 0x33, 0x44, 0x55, 0x66, 0x47, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xF4,
];

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn put_u16_le(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

fn put_u32_le(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

fn put_u64_le(buf: &mut [u8], off: usize, val: u64) {
    buf[off..off + 8].copy_from_slice(&val.to_le_bytes());
}

fn write_gpt_entry(
    entries: &mut [u8],
    slot: usize,
    type_guid: &[u8; 16],
    part_guid: &[u8; 16],
    first_lba: u64,
    last_lba: u64,
    name: &str,
) {
    let o = slot * (GPT_ENTRY_SIZE as usize);
    entries[o..o + 16].copy_from_slice(type_guid);
    entries[o + 16..o + 32].copy_from_slice(part_guid);
    put_u64_le(entries, o + 32, first_lba);
    put_u64_le(entries, o + 40, last_lba);
    for (i, unit) in name.encode_utf16().enumerate() {
        put_u16_le(entries, o + 56 + i * 2, unit);
    }
}

fn build_gpt_header(
    my_lba: u64,
    alternate_lba: u64,
    first_usable_lba: u64,
    last_usable_lba: u64,
    entries_lba: u64,
    entries_crc: u32,
) -> [u8; SECTOR_SIZE] {
    let mut hdr = [0u8; SECTOR_SIZE];
    hdr[0..8].copy_from_slice(b"EFI PART");
    put_u32_le(&mut hdr, 8, 0x0001_0000);
    put_u32_le(&mut hdr, 12, 92);
    put_u64_le(&mut hdr, 24, my_lba);
    put_u64_le(&mut hdr, 32, alternate_lba);
    put_u64_le(&mut hdr, 40, first_usable_lba);
    put_u64_le(&mut hdr, 48, last_usable_lba);
    hdr[56..72].copy_from_slice(&DISK_GUID);
    put_u64_le(&mut hdr, 72, entries_lba);
    put_u32_le(&mut hdr, 80, GPT_ENTRIES_COUNT);
    put_u32_le(&mut hdr, 84, GPT_ENTRY_SIZE);
    put_u32_le(&mut hdr, 88, entries_crc);
    let header_crc = crc32(&hdr[..92]);
    put_u32_le(&mut hdr, 16, header_crc);
    hdr
}

pub fn wrap_partitions_in_gpt(
    esp_fat32: &[u8],
    cowfs_img: &[u8],
    pkgstore_img: &[u8],
) -> Result<Vec<u8>, String> {
    if esp_fat32.is_empty() || !esp_fat32.len().is_multiple_of(SECTOR_SIZE) {
        return Err("ESP image must be non-empty and 512-byte sector aligned".to_string());
    }
    if cowfs_img.is_empty() || !cowfs_img.len().is_multiple_of(4096) {
        return Err("cowfs image must be non-empty and 4096-byte block aligned".to_string());
    }
    if pkgstore_img.is_empty() || !pkgstore_img.len().is_multiple_of(SECTOR_SIZE) {
        return Err("pkgstore image must be non-empty and 512-byte sector aligned".to_string());
    }

    let esp_sectors = (esp_fat32.len() / SECTOR_SIZE) as u64;
    let cowfs_sectors = (cowfs_img.len() / SECTOR_SIZE) as u64;
    let pkgs_sectors = (pkgstore_img.len() / SECTOR_SIZE) as u64;

    let first_usable_lba = ALIGN_SECTORS;
    let esp_first_lba = first_usable_lba;
    let esp_last_lba = esp_first_lba + esp_sectors - 1;

    let data_first_lba = (esp_last_lba + 1).div_ceil(ALIGN_SECTORS) * ALIGN_SECTORS;
    let data_last_lba = data_first_lba + cowfs_sectors - 1;

    let pkgs_first_lba = (data_last_lba + 1).div_ceil(ALIGN_SECTORS) * ALIGN_SECTORS;
    let pkgs_last_lba = pkgs_first_lba + pkgs_sectors - 1;

    let total_sectors = (pkgs_last_lba + 1).div_ceil(ALIGN_SECTORS) * ALIGN_SECTORS + ALIGN_SECTORS;
    let backup_header_lba = total_sectors - 1;
    let backup_entries_lba = backup_header_lba - GPT_ENTRIES_SECTORS;
    let last_usable_lba = backup_entries_lba - 1;

    let mut disk = vec![0u8; (total_sectors as usize) * SECTOR_SIZE];

    // Protective GPT descriptor at LBA 0 (bytes 0..446 strictly zero).
    let p_off = 446;
    disk[p_off + 2] = 0x02;
    disk[p_off + 4] = 0xEE;
    disk[p_off + 5] = 0xFF;
    disk[p_off + 6] = 0xFF;
    disk[p_off + 7] = 0xFF;
    put_u32_le(&mut disk, p_off + 8, 1);
    put_u32_le(&mut disk, p_off + 12, (total_sectors - 1).min(u32::MAX as u64) as u32);
    disk[510] = 0x55;
    disk[511] = 0xAA;

    let mut entries = vec![0u8; (GPT_ENTRIES_SECTORS as usize) * SECTOR_SIZE];
    write_gpt_entry(
        &mut entries,
        0,
        &ESP_TYPE_GUID,
        &ESP_PART_GUID,
        esp_first_lba,
        esp_last_lba,
        "MyOS ESP",
    );
    write_gpt_entry(
        &mut entries,
        1,
        &COWFS_PART_TYPE_GUID,
        &DATA_PART_GUID,
        data_first_lba,
        data_last_lba,
        "MyOS Data",
    );
    write_gpt_entry(
        &mut entries,
        2,
        &PKGSTORE_PART_TYPE_GUID,
        &PKGS_PART_GUID,
        pkgs_first_lba,
        pkgs_last_lba,
        "MyOS Packages",
    );
    let entries_crc = crc32(&entries);

    let primary_hdr = build_gpt_header(1, backup_header_lba, first_usable_lba, last_usable_lba, 2, entries_crc);
    let backup_hdr = build_gpt_header(backup_header_lba, 1, first_usable_lba, last_usable_lba, backup_entries_lba, entries_crc);

    disk[SECTOR_SIZE..SECTOR_SIZE * 2].copy_from_slice(&primary_hdr);
    disk[SECTOR_SIZE * 2..SECTOR_SIZE * 2 + entries.len()].copy_from_slice(&entries);

    let esp_off = (esp_first_lba as usize) * SECTOR_SIZE;
    disk[esp_off..esp_off + esp_fat32.len()].copy_from_slice(esp_fat32);

    let data_off = (data_first_lba as usize) * SECTOR_SIZE;
    disk[data_off..data_off + cowfs_img.len()].copy_from_slice(cowfs_img);

    let pkgs_off = (pkgs_first_lba as usize) * SECTOR_SIZE;
    disk[pkgs_off..pkgs_off + pkgstore_img.len()].copy_from_slice(pkgstore_img);

    let b_entries_off = (backup_entries_lba as usize) * SECTOR_SIZE;
    disk[b_entries_off..b_entries_off + entries.len()].copy_from_slice(&entries);
    let b_hdr_off = (backup_header_lba as usize) * SECTOR_SIZE;
    disk[b_hdr_off..b_hdr_off + SECTOR_SIZE].copy_from_slice(&backup_hdr);

    Ok(disk)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpt_has_three_partitions_preserves_cowfs_lba_and_zero_boot_code() {
        let esp = vec![0u8; 38 * 1024 * 1024];
        let data = vec![0u8; 16 * 1024 * 1024];
        let pkgs = vec![0u8; 4096];
        let disk = wrap_partitions_in_gpt(&esp, &data, &pkgs).unwrap();
        assert!(disk[..446].iter().all(|&b| b == 0));
        assert_eq!(disk[446 + 4], 0xEE);
        assert_eq!(&disk[512..520], b"EFI PART");
        assert_eq!(&disk[1024..1040], &ESP_TYPE_GUID);
        assert_eq!(&disk[1024 + 128..1024 + 144], &COWFS_PART_TYPE_GUID);
        assert_eq!(u64::from_le_bytes(disk[1024 + 128 + 32..1024 + 128 + 40].try_into().unwrap()), 79872);
        assert_eq!(&disk[1024 + 256..1024 + 272], &PKGSTORE_PART_TYPE_GUID);
    }
}
