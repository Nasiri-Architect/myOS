// xtask/src/pkgstore.rs
//! Pure-Rust builder for GPT Partition 3 (`MyOS Packages`, `MYOSPKGS` format).

use myos_abi::{
    PKGSTORE_ENTRY_SIZE, PKGSTORE_HEADER_SIZE, PKGSTORE_MAGIC, PKGSTORE_MAX_ENTRIES,
    PKGSTORE_NAME_LEN, PKGSTORE_VERSION,
};

fn align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

pub fn build_pkgstore_image(size_mib: u64, files: &[(&str, Vec<u8>)]) -> Result<Vec<u8>, String> {
    if files.len() > PKGSTORE_MAX_ENTRIES {
        return Err(format!(
            "Too many packages ({}) for pkgstore max ({PKGSTORE_MAX_ENTRIES})",
            files.len()
        ));
    }
    let total_bytes = (size_mib as usize)
        .checked_mul(1024 * 1024)
        .ok_or("pkgstore size overflow")?;
    let table_end = PKGSTORE_HEADER_SIZE + files.len() * PKGSTORE_ENTRY_SIZE;
    let mut cursor = align_up(table_end, 512);
    let mut offsets = Vec::with_capacity(files.len());

    for (name, bytes) in files {
        if name.is_empty() || name.len() > PKGSTORE_NAME_LEN {
            return Err(format!("Invalid pkgstore filename length: '{name}'"));
        }
        if name.contains('/') || name.contains('\\') || *name == "." || *name == ".." {
            return Err(format!("Invalid pkgstore filename characters: '{name}'"));
        }
        offsets.push((cursor, bytes.len()));
        cursor = align_up(cursor + bytes.len(), 512);
    }
    if cursor > total_bytes {
        return Err(format!(
            "pkgstore payload ({cursor} bytes) exceeds partition size ({total_bytes} bytes)"
        ));
    }

    let mut out = vec![0u8; total_bytes];
    out[0..8].copy_from_slice(&PKGSTORE_MAGIC);
    out[8..12].copy_from_slice(&PKGSTORE_VERSION.to_le_bytes());
    out[12..16].copy_from_slice(&(files.len() as u32).to_le_bytes());

    for (i, ((name, bytes), &(off, size))) in files.iter().zip(offsets.iter()).enumerate() {
        let e_off = PKGSTORE_HEADER_SIZE + i * PKGSTORE_ENTRY_SIZE;
        let nb = name.as_bytes();
        out[e_off..e_off + nb.len()].copy_from_slice(nb);
        out[e_off + PKGSTORE_NAME_LEN..e_off + PKGSTORE_NAME_LEN + 8]
            .copy_from_slice(&(off as u64).to_le_bytes());
        out[e_off + PKGSTORE_NAME_LEN + 8..e_off + PKGSTORE_ENTRY_SIZE]
            .copy_from_slice(&(size as u64).to_le_bytes());
        out[off..off + size].copy_from_slice(bytes);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_pkgstore_image() {
        let files = [
            ("music.pkg", b"MYOSPKG1-music".to_vec()),
            ("editor.pkg", b"MYOSPKG1-editor".to_vec()),
        ];
        let img = build_pkgstore_image(1, &files).unwrap();
        assert_eq!(img.len(), 1024 * 1024);
        assert_eq!(&img[0..8], b"MYOSPKGS");
        assert_eq!(u32::from_le_bytes(img[8..12].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(img[12..16].try_into().unwrap()), 2);
        assert_eq!(&img[16..25], b"music.pkg");
    }
}
