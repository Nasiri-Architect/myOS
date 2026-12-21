// xtask/src/initramfs.rs
//! Deterministic pure-Rust `MYOSINIT` archive packer for Phase 2 user services.

use std::mem::size_of;

const MAGIC: &[u8; 8] = b"MYOSINIT";
const NAME_LEN: usize = 32;
const HEADER_SIZE: usize = 16;
const ENTRY_SIZE: usize = NAME_LEN + 16;

fn align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

pub fn build_initramfs(modules: &[(&str, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let table_end = HEADER_SIZE + modules.len() * ENTRY_SIZE;
    let mut cursor = align_up(table_end, 8);
    let mut offsets = Vec::with_capacity(modules.len());

    for (name, bytes) in modules {
        if name.is_empty() || name.len() > NAME_LEN {
            return Err(format!("Invalid initramfs module name length: '{name}'"));
        }
        offsets.push((cursor, bytes.len()));
        cursor = align_up(cursor + bytes.len(), 8);
    }

    let mut out = vec![0u8; cursor];
    out[0..8].copy_from_slice(MAGIC);
    out[8..12].copy_from_slice(&(modules.len() as u32).to_le_bytes());

    for (i, ((name, bytes), &(off, size))) in modules.iter().zip(offsets.iter()).enumerate() {
        let e_off = HEADER_SIZE + i * ENTRY_SIZE;
        let name_bytes = name.as_bytes();
        out[e_off..e_off + name_bytes.len()].copy_from_slice(name_bytes);
        out[e_off + NAME_LEN..e_off + NAME_LEN + 8].copy_from_slice(&(off as u64).to_le_bytes());
        out[e_off + NAME_LEN + 8..e_off + ENTRY_SIZE].copy_from_slice(&(size as u64).to_le_bytes());
        out[off..off + size].copy_from_slice(bytes);
    }

    debug_assert_eq!(HEADER_SIZE, 16);
    debug_assert_eq!(ENTRY_SIZE, size_of::<[u8; 32]>() + size_of::<u64>() * 2);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_myosinit_archive() {
        let mods = [
            ("init", b"\x7fELF1".to_vec()),
            ("server", b"\x7fELF22".to_vec()),
        ];
        let img = build_initramfs(&mods).unwrap();
        assert_eq!(&img[0..8], b"MYOSINIT");
        assert_eq!(u32::from_le_bytes(img[8..12].try_into().unwrap()), 2);
        assert_eq!(&img[16..20], b"init");
    }
}
