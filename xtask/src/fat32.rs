// xtask/src/fat32.rs
//! Minimal pure-Rust FAT32 formatter for the UEFI System Partition (ESP).
//!
//! Creates:
//!   \EFI\BOOT\BOOTX64.EFI
//!   \EFI\myos\kernel.elf
//!   \EFI\myos\initramfs.img

const SECTOR_SIZE: usize = 512;
const RESERVED_SECTORS: u32 = 32;
const NUM_FATS: u32 = 2;
const SECTORS_PER_CLUSTER: u32 = 1;
const FSINFO_SECTOR: u32 = 1;
const BACKUP_BOOT_SECTOR: u32 = 6;
const FAT32_EOC: u32 = 0x0FFF_FFFF;

const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LFN: u8 = 0x0F;
const DIR_ENTRY_SIZE: usize = 32;

struct Allocator {
    next_cluster: u32,
    max_cluster: u32,
    fat: Vec<u32>,
}

impl Allocator {
    fn new(cluster_count: u32) -> Self {
        let len = (cluster_count + 2) as usize;
        let mut fat = vec![0u32; len];
        fat[0] = 0x0FFF_FFF8;
        fat[1] = FAT32_EOC;
        Self {
            next_cluster: 2,
            max_cluster: cluster_count + 1,
            fat,
        }
    }

    fn alloc_chain(&mut self, clusters_needed: u32) -> Result<u32, String> {
        let count = clusters_needed.max(1);
        let first = self.next_cluster;
        let last = first
            .checked_add(count - 1)
            .ok_or("FAT32 cluster counter overflow")?;
        if last > self.max_cluster {
            return Err("ESP FAT32 image is too small for boot payload".to_string());
        }
        for c in first..last {
            self.fat[c as usize] = c + 1;
        }
        self.fat[last as usize] = FAT32_EOC;
        self.next_cluster = last + 1;
        Ok(first)
    }

    fn free_clusters(&self) -> u32 {
        (self.max_cluster + 1).saturating_sub(self.next_cluster)
    }
}

fn put_u16_le(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

fn put_u32_le(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

fn lfn_checksum(short_name: &[u8; 11]) -> u8 {
    let mut sum = 0u8;
    for &b in short_name {
        sum = sum.rotate_right(1).wrapping_add(b);
    }
    sum
}

fn make_lfn_entry(chars: &[u16], seq: u8, checksum: u8) -> [u8; DIR_ENTRY_SIZE] {
    let mut entry = [0xFFu8; DIR_ENTRY_SIZE];
    entry[0] = seq;
    entry[11] = ATTR_LFN;
    // EDK2 FatDxe rejects LFN entries unless LDIR_Type and LDIR_FstClusLO are strictly zero.
    entry[12] = 0x00;
    entry[13] = checksum;
    entry[26] = 0x00;
    entry[27] = 0x00;

    let mut padded = [0xFFFFu16; 13];
    for (i, &c) in chars.iter().take(13).enumerate() {
        padded[i] = c;
    }
    if chars.len() < 13 {
        padded[chars.len()] = 0x0000;
    }

    for i in 0..5 {
        put_u16_le(&mut entry, 1 + i * 2, padded[i]);
    }
    for i in 0..6 {
        put_u16_le(&mut entry, 14 + i * 2, padded[5 + i]);
    }
    for i in 0..2 {
        put_u16_le(&mut entry, 28 + i * 2, padded[11 + i]);
    }
    entry
}

fn make_short_entry(
    short_name: &[u8; 11],
    attr: u8,
    first_cluster: u32,
    file_size: u32,
) -> [u8; DIR_ENTRY_SIZE] {
    let mut entry = [0u8; DIR_ENTRY_SIZE];
    entry[0..11].copy_from_slice(short_name);
    entry[11] = attr;
    let date: u16 = ((2026 - 1980) << 9) | (1 << 5) | 1;
    put_u16_le(&mut entry, 16, date);
    put_u16_le(&mut entry, 18, date);
    put_u16_le(&mut entry, 20, (first_cluster >> 16) as u16);
    put_u16_le(&mut entry, 24, date);
    put_u16_le(&mut entry, 26, (first_cluster & 0xFFFF) as u16);
    put_u32_le(&mut entry, 28, file_size);
    entry
}

fn push_named_entry(
    dir_bytes: &mut Vec<u8>,
    long_name: Option<&str>,
    short_name: [u8; 11],
    attr: u8,
    first_cluster: u32,
    file_size: u32,
) {
    if let Some(name) = long_name {
        let utf16: Vec<u16> = name.encode_utf16().collect();
        let checksum = lfn_checksum(&short_name);
        let chunks: Vec<&[u16]> = utf16.chunks(13).collect();
        for (rev_idx, chunk) in chunks.iter().enumerate().rev() {
            let mut seq = (rev_idx + 1) as u8;
            if rev_idx + 1 == chunks.len() {
                seq |= 0x40;
            }
            dir_bytes.extend_from_slice(&make_lfn_entry(chunk, seq, checksum));
        }
    }
    dir_bytes.extend_from_slice(&make_short_entry(&short_name, attr, first_cluster, file_size));
}

fn make_dot_entries(self_cluster: u32, parent_cluster: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(DIR_ENTRY_SIZE * 2);
    out.extend_from_slice(&make_short_entry(b".          ", ATTR_DIRECTORY, self_cluster, 0));
    out.extend_from_slice(&make_short_entry(
        b"..         ",
        ATTR_DIRECTORY,
        parent_cluster,
        0,
    ));
    out
}

fn write_cluster_data(image: &mut [u8], data_start_sector: u32, cluster: u32, bytes: &[u8]) {
    let start_sector = data_start_sector + (cluster - 2) * SECTORS_PER_CLUSTER;
    let start_off = (start_sector as usize) * SECTOR_SIZE;
    image[start_off..start_off + bytes.len()].copy_from_slice(bytes);
}

fn compute_fat_sectors(total_sectors: u32) -> u32 {
    let mut fat_sectors = 1u32;
    loop {
        let data_sectors = total_sectors - RESERVED_SECTORS - NUM_FATS * fat_sectors;
        let cluster_count = data_sectors / SECTORS_PER_CLUSTER;
        let needed_bytes = (cluster_count + 2) * 4;
        let needed_sectors = needed_bytes.div_ceil(SECTOR_SIZE as u32);
        if needed_sectors == fat_sectors {
            return fat_sectors;
        }
        fat_sectors = needed_sectors;
    }
}

pub fn build_esp_fat32(
    size_mib: u64,
    bootx64_efi: &[u8],
    kernel_elf: &[u8],
    initramfs_img: &[u8],
) -> Result<Vec<u8>, String> {
    let total_bytes = size_mib.checked_mul(1024 * 1024).ok_or("ESP size overflow")?;
    let total_sectors = u32::try_from(total_bytes / (SECTOR_SIZE as u64))
        .map_err(|_| "ESP sector count overflows u32")?;

    let fat_sectors = compute_fat_sectors(total_sectors);
    let data_start_sector = RESERVED_SECTORS + NUM_FATS * fat_sectors;
    let data_sectors = total_sectors - data_start_sector;
    let cluster_count = data_sectors / SECTORS_PER_CLUSTER;
    if cluster_count < 65_525 {
        return Err(format!("Cluster count {cluster_count} below FAT32 minimum"));
    }

    let cluster_size = (SECTORS_PER_CLUSTER as usize) * SECTOR_SIZE;
    let mut alloc = Allocator::new(cluster_count);

    let root_cluster = alloc.alloc_chain(1)?;
    let efi_cluster = alloc.alloc_chain(1)?;
    let boot_dir_cluster = alloc.alloc_chain(1)?;
    let myos_dir_cluster = alloc.alloc_chain(1)?;

    let boot_file_cluster =
        alloc.alloc_chain(bootx64_efi.len().div_ceil(cluster_size).max(1) as u32)?;
    let kernel_file_cluster =
        alloc.alloc_chain(kernel_elf.len().div_ceil(cluster_size).max(1) as u32)?;
    let initramfs_cluster =
        alloc.alloc_chain(initramfs_img.len().div_ceil(cluster_size).max(1) as u32)?;

    let mut image = vec![0u8; total_bytes as usize];

    let mut root_dir = Vec::new();
    push_named_entry(&mut root_dir, None, *b"EFI        ", ATTR_DIRECTORY, efi_cluster, 0);

    let mut efi_dir = make_dot_entries(efi_cluster, 0);
    push_named_entry(&mut efi_dir, None, *b"BOOT       ", ATTR_DIRECTORY, boot_dir_cluster, 0);
    push_named_entry(
        &mut efi_dir,
        Some("myos"),
        *b"MYOS       ",
        ATTR_DIRECTORY,
        myos_dir_cluster,
        0,
    );

    let mut boot_dir = make_dot_entries(boot_dir_cluster, efi_cluster);
    push_named_entry(
        &mut boot_dir,
        None,
        *b"BOOTX64 EFI",
        ATTR_ARCHIVE,
        boot_file_cluster,
        u32::try_from(bootx64_efi.len()).map_err(|_| "BOOTX64.EFI exceeds u32 size")?,
    );

    let mut myos_dir = make_dot_entries(myos_dir_cluster, efi_cluster);
    push_named_entry(
        &mut myos_dir,
        Some("kernel.elf"),
        *b"KERNEL  ELF",
        ATTR_ARCHIVE,
        kernel_file_cluster,
        u32::try_from(kernel_elf.len()).map_err(|_| "kernel.elf exceeds u32 size")?,
    );
    push_named_entry(
        &mut myos_dir,
        Some("initramfs.img"),
        *b"INITRA~1IMG",
        ATTR_ARCHIVE,
        initramfs_cluster,
        u32::try_from(initramfs_img.len()).map_err(|_| "initramfs.img exceeds u32 size")?,
    );

    if root_dir.len() > cluster_size
        || efi_dir.len() > cluster_size
        || boot_dir.len() > cluster_size
        || myos_dir.len() > cluster_size
    {
        return Err("Directory exceeded single FAT32 cluster".to_string());
    }

    let mut bpb = [0u8; SECTOR_SIZE];
    bpb[0] = 0xEB;
    bpb[1] = 0x58;
    bpb[2] = 0x90;
    bpb[3..11].copy_from_slice(b"MYOSFAT ");
    put_u16_le(&mut bpb, 11, SECTOR_SIZE as u16);
    bpb[13] = SECTORS_PER_CLUSTER as u8;
    put_u16_le(&mut bpb, 14, RESERVED_SECTORS as u16);
    bpb[16] = NUM_FATS as u8;
    bpb[21] = 0xF8;
    put_u16_le(&mut bpb, 24, 63);
    put_u16_le(&mut bpb, 26, 255);
    put_u32_le(&mut bpb, 32, total_sectors);
    put_u32_le(&mut bpb, 36, fat_sectors);
    put_u32_le(&mut bpb, 44, root_cluster);
    put_u16_le(&mut bpb, 48, FSINFO_SECTOR as u16);
    put_u16_le(&mut bpb, 50, BACKUP_BOOT_SECTOR as u16);
    bpb[64] = 0x80;
    bpb[66] = 0x29;
    put_u32_le(&mut bpb, 67, 0x4D59_4F53);
    bpb[71..82].copy_from_slice(b"MYOS-ESP   ");
    bpb[82..90].copy_from_slice(b"FAT32   ");
    bpb[510] = 0x55;
    bpb[511] = 0xAA;

    let mut fsinfo = [0u8; SECTOR_SIZE];
    put_u32_le(&mut fsinfo, 0, 0x4161_5252);
    put_u32_le(&mut fsinfo, 484, 0x6141_7272);
    put_u32_le(&mut fsinfo, 488, alloc.free_clusters());
    put_u32_le(&mut fsinfo, 492, alloc.next_cluster);
    put_u32_le(&mut fsinfo, 508, 0xAA55_0000);

    image[0..SECTOR_SIZE].copy_from_slice(&bpb);
    image[(FSINFO_SECTOR as usize) * SECTOR_SIZE..(FSINFO_SECTOR as usize + 1) * SECTOR_SIZE]
        .copy_from_slice(&fsinfo);
    image[(BACKUP_BOOT_SECTOR as usize) * SECTOR_SIZE
        ..(BACKUP_BOOT_SECTOR as usize + 1) * SECTOR_SIZE]
        .copy_from_slice(&bpb);

    for fat_idx in 0..NUM_FATS {
        let fat_off = ((RESERVED_SECTORS + fat_idx * fat_sectors) as usize) * SECTOR_SIZE;
        for (idx, &entry) in alloc.fat.iter().enumerate() {
            put_u32_le(&mut image, fat_off + idx * 4, entry);
        }
    }

    write_cluster_data(&mut image, data_start_sector, root_cluster, &root_dir);
    write_cluster_data(&mut image, data_start_sector, efi_cluster, &efi_dir);
    write_cluster_data(&mut image, data_start_sector, boot_dir_cluster, &boot_dir);
    write_cluster_data(&mut image, data_start_sector, myos_dir_cluster, &myos_dir);
    write_cluster_data(&mut image, data_start_sector, boot_file_cluster, bootx64_efi);
    write_cluster_data(&mut image, data_start_sector, kernel_file_cluster, kernel_elf);
    write_cluster_data(&mut image, data_start_sector, initramfs_cluster, initramfs_img);

    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfn_entry_zeroes_type_and_first_cluster() {
        let utf16: Vec<u16> = "initramfs.img".encode_utf16().collect();
        let entry = make_lfn_entry(&utf16, 0x41, lfn_checksum(b"INITRA~1IMG"));
        assert_eq!(entry[11], ATTR_LFN);
        assert_eq!(entry[12], 0x00);
        assert_eq!(entry[26], 0x00);
        assert_eq!(entry[27], 0x00);
    }

    #[test]
    fn builds_valid_fat32_esp() {
        let img =
            build_esp_fat32(38, b"MZ-FAKE-EFI", b"\x7fELF-FAKE-KERNEL", b"MYOSINIT").unwrap();
        assert_eq!(img.len(), 38 * 1024 * 1024);
        assert_eq!(&img[82..90], b"FAT32   ");
        assert_eq!(img[510], 0x55);
        assert_eq!(img[511], 0xAA);
    }
}
