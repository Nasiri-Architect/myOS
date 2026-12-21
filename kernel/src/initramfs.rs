// kernel/src/initramfs.rs
//! Trivial read-only initramfs archive parser (`MYOSINIT` format).

use core::str;

use myos_abi::{
    HHDM_OFFSET, INITRAMFS_MAGIC, INITRAMFS_NAME_LEN, InitramfsEntry, InitramfsHeader,
};

pub struct ArchiveEntry<'a> {
    pub name: &'a str,
    pub bytes: &'a [u8],
}

pub struct Initramfs<'a> {
    raw: &'a [u8],
    entry_count: usize,
}

impl<'a> Initramfs<'a> {
    /// Parses an initramfs archive living in HHDM physical memory.
    ///
    /// # Safety
    /// `[phys_base, phys_base + size)` must be valid immutable RAM mapped inside HHDM.
    pub unsafe fn from_phys(phys_base: u64, size: u64) -> Option<Self> {
        let header_size = core::mem::size_of::<InitramfsHeader>();
        if phys_base == 0 || size < header_size as u64 {
            return None;
        }
        let len = usize::try_from(size).ok()?;
        // SAFETY: Caller guarantees `[phys_base, phys_base + len)` is mapped immutable RAM.
        let raw =
            unsafe { core::slice::from_raw_parts((HHDM_OFFSET + phys_base) as *const u8, len) };

        if raw.get(0..8)? != INITRAMFS_MAGIC {
            return None;
        }
        let count = u32::from_le_bytes(raw.get(8..12)?.try_into().ok()?) as usize;
        let table_bytes = count.checked_mul(core::mem::size_of::<InitramfsEntry>())?;
        let table_end = header_size.checked_add(table_bytes)?;
        if table_end > raw.len() {
            return None;
        }
        Some(Self {
            raw,
            entry_count: count,
        })
    }

    pub fn len(&self) -> usize {
        self.entry_count
    }

    pub fn get(&self, index: usize) -> Option<ArchiveEntry<'a>> {
        if index >= self.entry_count {
            return None;
        }
        let entry_size = core::mem::size_of::<InitramfsEntry>();
        let off = core::mem::size_of::<InitramfsHeader>() + index * entry_size;
        let entry_bytes = self.raw.get(off..off + entry_size)?;

        let name_raw = &entry_bytes[..INITRAMFS_NAME_LEN];
        let name_end = name_raw
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(name_raw.len());
        let name = str::from_utf8(&name_raw[..name_end]).ok()?;

        let offset = u64::from_le_bytes(
            entry_bytes[INITRAMFS_NAME_LEN..INITRAMFS_NAME_LEN + 8]
                .try_into()
                .ok()?,
        );
        let size = u64::from_le_bytes(
            entry_bytes[INITRAMFS_NAME_LEN + 8..INITRAMFS_NAME_LEN + 16]
                .try_into()
                .ok()?,
        );
        let start = usize::try_from(offset).ok()?;
        let len = usize::try_from(size).ok()?;
        let end = start.checked_add(len)?;
        let bytes = self.raw.get(start..end)?;
        Some(ArchiveEntry { name, bytes })
    }

    pub fn find(&self, name: &str) -> Option<&'a [u8]> {
        for i in 0..self.entry_count {
            let e = self.get(i)?;
            if e.name == name {
                return Some(e.bytes);
            }
        }
        None
    }
}
