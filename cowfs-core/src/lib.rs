// cowfs-core/src/lib.rs
#![no_std]

//! `cowfs` v1: deterministic, copy-on-write, content-addressed, per-app volume filesystem.
//!
//! Zero heap allocation, zero unbounded caches, zero journal. All bulk metadata resets
//! operate strictly in place so user-space services stay well within a 32 KiB stack.

pub mod blake2b;

use blake2b::blake2b_256;

pub const BLOCK_SIZE: usize = 4096;
pub const SUPERBLOCK_MAGIC: [u8; 8] = *b"MYOSCFS1";
pub const VOL_ROOT_MAGIC: [u8; 8] = *b"CVOLROOT";
pub const COWFS_VERSION: u32 = 1;

pub const MAX_BLOCKS: usize = 32_768;
pub const BITMAP_BYTES: usize = MAX_BLOCKS / 8;
pub const MAX_VOLUMES: usize = 64;
pub const HASH_INDEX_BLOCKS: usize = 8;
pub const HASH_ENTRIES_PER_BLOCK: usize = BLOCK_SIZE / HASH_ENTRY_SIZE;
pub const HASH_ENTRY_SIZE: usize = 48;
pub const HASH_CAPACITY: usize = HASH_INDEX_BLOCKS * HASH_ENTRIES_PER_BLOCK;
pub const MAX_FILES_PER_VOL: usize = 63;
pub const MAX_BLOCKS_PER_FILE: usize = 512;
pub const MAX_NAME_LEN: usize = 32;

const ZERO_BLOCK: [u8; BLOCK_SIZE] = [0u8; BLOCK_SIZE];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FsError {
    Io,
    Corrupt,
    NotFound,
    QuotaExceeded,
    NoSpace,
    InvalidPath,
    NoSnapshot,
    TableFull,
    Unsupported,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FsStats {
    pub total_blocks: u64,
    pub allocated_blocks: u64,
    pub hash_entries: u64,
    pub volume_count: u64,
    pub generation: u64,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct VolumeUsage {
    pub used_bytes: u64,
    pub quota_bytes: u64,
    pub file_count: u32,
}

pub trait BlockDevice {
    fn read_block(&mut self, block_id: u64, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), FsError>;
    fn write_block(&mut self, block_id: u64, buf: &[u8; BLOCK_SIZE]) -> Result<(), FsError>;
    fn flush(&mut self) -> Result<(), FsError>;
}

#[derive(Copy, Clone)]
struct Superblock {
    generation: u64,
    total_blocks: u64,
    alloc_bitmap_block: u64,
    vol_table_block: u64,
    hash_index_blocks: [u64; HASH_INDEX_BLOCKS],
    next_vol_id: u64,
    next_token: u64,
}

impl Superblock {
    const fn empty() -> Self {
        Self {
            generation: 0,
            total_blocks: 0,
            alloc_bitmap_block: 0,
            vol_table_block: 0,
            hash_index_blocks: [0; HASH_INDEX_BLOCKS],
            next_vol_id: 1,
            next_token: 0x1000,
        }
    }
}

#[derive(Copy, Clone, Default)]
struct VolumeEntry {
    vol_id: u64,
    quota_bytes: u64,
    used_bytes: u64,
    active_root_block: u64,
    snapshot_root_block: u64,
    token: u64,
    _reserved: [u64; 2],
}

#[derive(Copy, Clone, Default)]
struct FileEntry {
    name: [u8; MAX_NAME_LEN],
    size: u64,
    map_block: u64,
    block_count: u32,
    _pad: u32,
}

#[derive(Copy, Clone)]
struct HashEntry {
    hash: [u8; 32],
    block_id: u64,
    refcount: u32,
    flags: u32,
}

impl HashEntry {
    const fn empty() -> Self {
        Self {
            hash: [0; 32],
            block_id: 0,
            refcount: 0,
            flags: 0,
        }
    }
}

fn read_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn read_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

fn write_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn write_u64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn encode_superblock_into(sb: &Superblock, buf: &mut [u8; BLOCK_SIZE]) {
    buf.fill(0);
    buf[0..8].copy_from_slice(&SUPERBLOCK_MAGIC);
    write_u32(buf, 8, COWFS_VERSION);
    write_u32(buf, 12, BLOCK_SIZE as u32);
    write_u64(buf, 16, sb.generation);
    write_u64(buf, 24, sb.total_blocks);
    write_u64(buf, 32, sb.alloc_bitmap_block);
    write_u64(buf, 40, sb.vol_table_block);
    write_u64(buf, 48, sb.next_vol_id);
    write_u64(buf, 56, sb.next_token);
    for (i, &blk) in sb.hash_index_blocks.iter().enumerate() {
        write_u64(buf, 64 + i * 8, blk);
    }
    let csum = blake2b_256(&buf[..BLOCK_SIZE - 32]);
    buf[BLOCK_SIZE - 32..].copy_from_slice(&csum);
}

fn decode_superblock(buf: &[u8; BLOCK_SIZE]) -> Option<Superblock> {
    if buf[0..8] != SUPERBLOCK_MAGIC {
        return None;
    }
    if read_u32(buf, 8) != COWFS_VERSION || read_u32(buf, 12) != BLOCK_SIZE as u32 {
        return None;
    }
    let expected = blake2b_256(&buf[..BLOCK_SIZE - 32]);
    if buf[BLOCK_SIZE - 32..] != expected {
        return None;
    }
    let total_blocks = read_u64(buf, 24);
    if total_blocks < 16 || total_blocks as usize > MAX_BLOCKS {
        return None;
    }
    let mut hash_index_blocks = [0u64; HASH_INDEX_BLOCKS];
    for (i, slot) in hash_index_blocks.iter_mut().enumerate() {
        *slot = read_u64(buf, 64 + i * 8);
    }
    Some(Superblock {
        generation: read_u64(buf, 16),
        total_blocks,
        alloc_bitmap_block: read_u64(buf, 32),
        vol_table_block: read_u64(buf, 40),
        hash_index_blocks,
        next_vol_id: read_u64(buf, 48),
        next_token: read_u64(buf, 56),
    })
}

pub fn validate_name(name: &str) -> Result<[u8; MAX_NAME_LEN], FsError> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(FsError::InvalidPath);
    }
    if name == "." || name == ".." {
        return Err(FsError::InvalidPath);
    }
    for &b in name.as_bytes() {
        if b == 0 || b == b'/' || b == b'\\' || b < 0x20 || b == 0x7F {
            return Err(FsError::InvalidPath);
        }
    }
    let mut out = [0u8; MAX_NAME_LEN];
    out[..name.len()].copy_from_slice(name.as_bytes());
    Ok(out)
}

fn decode_vol_table_into(buf: &[u8; BLOCK_SIZE], out: &mut [VolumeEntry; MAX_VOLUMES]) {
    for (i, v) in out.iter_mut().enumerate() {
        let o = i * 64;
        v.vol_id = read_u64(buf, o);
        v.quota_bytes = read_u64(buf, o + 8);
        v.used_bytes = read_u64(buf, o + 16);
        v.active_root_block = read_u64(buf, o + 24);
        v.snapshot_root_block = read_u64(buf, o + 32);
        v.token = read_u64(buf, o + 40);
    }
}

fn encode_vol_table(vols: &[VolumeEntry; MAX_VOLUMES], buf: &mut [u8; BLOCK_SIZE]) {
    buf.fill(0);
    for (i, v) in vols.iter().enumerate() {
        if v.vol_id == 0 {
            continue;
        }
        let o = i * 64;
        write_u64(buf, o, v.vol_id);
        write_u64(buf, o + 8, v.quota_bytes);
        write_u64(buf, o + 16, v.used_bytes);
        write_u64(buf, o + 24, v.active_root_block);
        write_u64(buf, o + 32, v.snapshot_root_block);
        write_u64(buf, o + 40, v.token);
    }
}

fn decode_vol_root_into(
    buf: &[u8; BLOCK_SIZE],
    files: &mut [FileEntry; MAX_FILES_PER_VOL],
) -> Result<(u64, u32), FsError> {
    if buf[0..8] != VOL_ROOT_MAGIC {
        return Err(FsError::Corrupt);
    }
    let vol_id = read_u64(buf, 8);
    let file_count = read_u32(buf, 16);
    if file_count as usize > MAX_FILES_PER_VOL {
        return Err(FsError::Corrupt);
    }
    for (i, f) in files.iter_mut().enumerate() {
        let o = 64 + i * 64;
        f.name.copy_from_slice(&buf[o..o + MAX_NAME_LEN]);
        f.size = read_u64(buf, o + 32);
        f.map_block = read_u64(buf, o + 40);
        f.block_count = read_u32(buf, o + 48);
        f._pad = 0;
    }
    Ok((vol_id, file_count))
}

fn encode_vol_root(vol_id: u64, files: &[FileEntry; MAX_FILES_PER_VOL], buf: &mut [u8; BLOCK_SIZE]) {
    buf.fill(0);
    buf[0..8].copy_from_slice(&VOL_ROOT_MAGIC);
    write_u64(buf, 8, vol_id);
    let count = files.iter().filter(|f| f.name[0] != 0).count() as u32;
    write_u32(buf, 16, count);
    for (i, f) in files.iter().enumerate() {
        if f.name[0] == 0 {
            continue;
        }
        let o = 64 + i * 64;
        buf[o..o + MAX_NAME_LEN].copy_from_slice(&f.name);
        write_u64(buf, o + 32, f.size);
        write_u64(buf, o + 40, f.map_block);
        write_u32(buf, o + 48, f.block_count);
    }
}

/// Bounded fixed-memory CoW filesystem instance (kept in `.bss` or `Box`).
pub struct CowFs {
    sb: Superblock,
    alloc_bitmap: [u8; BITMAP_BYTES],
    prev_live_bitmap: [u8; BITMAP_BYTES],
    volumes: [VolumeEntry; MAX_VOLUMES],
    hash_table: [HashEntry; HASH_CAPACITY],
    files_scratch: [FileEntry; MAX_FILES_PER_VOL],
    scratch_a: [u8; BLOCK_SIZE],
    scratch_b: [u8; BLOCK_SIZE],
    scratch_c: [u8; BLOCK_SIZE],
}

impl CowFs {
    pub const fn empty() -> Self {
        Self {
            sb: Superblock::empty(),
            alloc_bitmap: [0; BITMAP_BYTES],
            prev_live_bitmap: [0; BITMAP_BYTES],
            volumes: [VolumeEntry {
                vol_id: 0,
                quota_bytes: 0,
                used_bytes: 0,
                active_root_block: 0,
                snapshot_root_block: 0,
                token: 0,
                _reserved: [0; 2],
            }; MAX_VOLUMES],
            hash_table: [HashEntry::empty(); HASH_CAPACITY],
            files_scratch: [FileEntry {
                name: [0; MAX_NAME_LEN],
                size: 0,
                map_block: 0,
                block_count: 0,
                _pad: 0,
            }; MAX_FILES_PER_VOL],
            scratch_a: [0; BLOCK_SIZE],
            scratch_b: [0; BLOCK_SIZE],
            scratch_c: [0; BLOCK_SIZE],
        }
    }

    #[inline]
    fn bit_get(bm: &[u8; BITMAP_BYTES], idx: u64) -> bool {
        (bm[(idx / 8) as usize] & (1 << (idx % 8))) != 0
    }

    #[inline]
    fn bit_set(bm: &mut [u8; BITMAP_BYTES], idx: u64, val: bool) {
        let byte = &mut bm[(idx / 8) as usize];
        let mask = 1u8 << (idx % 8);
        if val {
            *byte |= mask;
        } else {
            *byte &= !mask;
        }
    }

    fn alloc_block(&mut self) -> Result<u64, FsError> {
        for blk in 2..self.sb.total_blocks {
            if !Self::bit_get(&self.alloc_bitmap, blk) && !Self::bit_get(&self.prev_live_bitmap, blk)
            {
                Self::bit_set(&mut self.alloc_bitmap, blk, true);
                return Ok(blk);
            }
        }
        Err(FsError::NoSpace)
    }

    fn free_block(&mut self, blk: u64) {
        if blk >= 2 && blk < self.sb.total_blocks {
            Self::bit_set(&mut self.alloc_bitmap, blk, false);
        }
    }

    fn hash_home(hash: &[u8; 32]) -> usize {
        let word = u64::from_le_bytes(hash[0..8].try_into().unwrap());
        (word as usize) % HASH_CAPACITY
    }

    fn hash_find(&self, hash: &[u8; 32]) -> Option<usize> {
        let home = Self::hash_home(hash);
        for step in 0..HASH_CAPACITY {
            let idx = (home + step) % HASH_CAPACITY;
            let e = &self.hash_table[idx];
            if e.flags == 0 {
                return None;
            }
            if e.hash == *hash {
                return Some(idx);
            }
        }
        None
    }

    fn hash_find_by_block(&self, block_id: u64) -> Option<usize> {
        for (idx, e) in self.hash_table.iter().enumerate() {
            if e.flags != 0 && e.block_id == block_id {
                return Some(idx);
            }
        }
        None
    }

    fn hash_insert(&mut self, hash: [u8; 32], block_id: u64) -> Result<(), FsError> {
        let home = Self::hash_home(&hash);
        for step in 0..HASH_CAPACITY {
            let idx = (home + step) % HASH_CAPACITY;
            if self.hash_table[idx].flags == 0 {
                self.hash_table[idx] = HashEntry {
                    hash,
                    block_id,
                    refcount: 1,
                    flags: 1,
                };
                return Ok(());
            }
        }
        Err(FsError::TableFull)
    }

    fn hash_remove_at(&mut self, remove_idx: usize) {
        let mut hole = remove_idx;
        let mut cur = (hole + 1) % HASH_CAPACITY;
        loop {
            if self.hash_table[cur].flags == 0 {
                self.hash_table[hole] = HashEntry::empty();
                return;
            }
            let home = Self::hash_home(&self.hash_table[cur].hash);
            let dist_cur = (cur + HASH_CAPACITY - home) % HASH_CAPACITY;
            let dist_hole = (hole + HASH_CAPACITY - home) % HASH_CAPACITY;
            if dist_hole < dist_cur {
                self.hash_table[hole] = self.hash_table[cur];
                hole = cur;
            }
            cur = (cur + 1) % HASH_CAPACITY;
        }
    }

    fn put_data_block_from_scratch_b(
        &mut self,
        dev: &mut impl BlockDevice,
    ) -> Result<u64, FsError> {
        let hash = blake2b_256(&self.scratch_b);
        if let Some(idx) = self.hash_find(&hash) {
            let candidate_blk = self.hash_table[idx].block_id;
            dev.read_block(candidate_blk, &mut self.scratch_c)?;
            if self.scratch_c == self.scratch_b {
                self.hash_table[idx].refcount = self.hash_table[idx].refcount.saturating_add(1);
                return Ok(candidate_blk);
            }
        }
        let blk = self.alloc_block()?;
        dev.write_block(blk, &self.scratch_b)?;
        if let Err(e) = self.hash_insert(hash, blk) {
            self.free_block(blk);
            return Err(e);
        }
        Ok(blk)
    }

    fn inc_data_ref(&mut self, block_id: u64) {
        if let Some(idx) = self.hash_find_by_block(block_id) {
            self.hash_table[idx].refcount = self.hash_table[idx].refcount.saturating_add(1);
        }
    }

    fn dec_data_ref(
        &mut self,
        dev: &mut impl BlockDevice,
        block_id: u64,
        secure_zero: bool,
    ) -> Result<(), FsError> {
        if let Some(idx) = self.hash_find_by_block(block_id) {
            if self.hash_table[idx].refcount > 1 {
                self.hash_table[idx].refcount -= 1;
                return Ok(());
            }
            self.hash_remove_at(idx);
            if secure_zero {
                dev.write_block(block_id, &ZERO_BLOCK)?;
            }
            self.free_block(block_id);
        }
        Ok(())
    }

    #[inline(never)]
    pub fn format_in_place(
        &mut self,
        dev: &mut impl BlockDevice,
        total_blocks: u64,
    ) -> Result<(), FsError> {
        if total_blocks < 32 || total_blocks as usize > MAX_BLOCKS {
            return Err(FsError::Unsupported);
        }
        // Reset strictly in place to avoid materializing a ~60 KiB `CowFs` temporary on stack.
        self.sb = Superblock::empty();
        self.alloc_bitmap.fill(0);
        self.prev_live_bitmap.fill(0);
        self.volumes.fill(VolumeEntry::default());
        self.hash_table.fill(HashEntry::empty());
        self.files_scratch.fill(FileEntry::default());
        self.scratch_a.fill(0);
        self.scratch_b.fill(0);
        self.scratch_c.fill(0);

        self.sb.total_blocks = total_blocks;
        Self::bit_set(&mut self.alloc_bitmap, 0, true);
        Self::bit_set(&mut self.alloc_bitmap, 1, true);

        dev.write_block(0, &ZERO_BLOCK)?;
        dev.write_block(1, &ZERO_BLOCK)?;
        self.commit(dev)
    }

    #[inline(never)]
    pub fn mount_in_place(&mut self, dev: &mut impl BlockDevice) -> Result<(), FsError> {
        dev.read_block(0, &mut self.scratch_a)?;
        dev.read_block(1, &mut self.scratch_b)?;

        let chosen = match (
            decode_superblock(&self.scratch_a),
            decode_superblock(&self.scratch_b),
        ) {
            (Some(a), Some(b)) => {
                if b.generation > a.generation {
                    b
                } else {
                    a
                }
            }
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return Err(FsError::Corrupt),
        };

        self.sb = chosen;
        dev.read_block(chosen.alloc_bitmap_block, &mut self.scratch_a)?;
        self.alloc_bitmap.copy_from_slice(&self.scratch_a);
        self.prev_live_bitmap.copy_from_slice(&self.scratch_a);

        dev.read_block(chosen.vol_table_block, &mut self.scratch_a)?;
        decode_vol_table_into(&self.scratch_a, &mut self.volumes);

        // Clear in place to avoid placing a 32 KiB array temporary on the user stack.
        self.hash_table.fill(HashEntry::empty());
        for (bi, &blk) in chosen.hash_index_blocks.iter().enumerate() {
            dev.read_block(blk, &mut self.scratch_a)?;
            for ei in 0..HASH_ENTRIES_PER_BLOCK {
                let o = ei * HASH_ENTRY_SIZE;
                let idx = bi * HASH_ENTRIES_PER_BLOCK + ei;
                let flags = read_u32(&self.scratch_a, o + 44);
                if flags != 0 {
                    let mut hash = [0u8; 32];
                    hash.copy_from_slice(&self.scratch_a[o..o + 32]);
                    self.hash_table[idx] = HashEntry {
                        hash,
                        block_id: read_u64(&self.scratch_a, o + 32),
                        refcount: read_u32(&self.scratch_a, o + 40),
                        flags,
                    };
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn commit(&mut self, dev: &mut impl BlockDevice) -> Result<(), FsError> {
        let old_vol_blk = self.sb.vol_table_block;
        let old_hash_blks = self.sb.hash_index_blocks;
        let old_bm_blk = self.sb.alloc_bitmap_block;

        let new_vol_blk = self.alloc_block()?;
        encode_vol_table(&self.volumes, &mut self.scratch_a);
        dev.write_block(new_vol_blk, &self.scratch_a)?;

        let mut new_hash_blks = [0u64; HASH_INDEX_BLOCKS];
        for (bi, slot) in new_hash_blks.iter_mut().enumerate() {
            let blk = self.alloc_block()?;
            self.scratch_a.fill(0);
            for ei in 0..HASH_ENTRIES_PER_BLOCK {
                let e = &self.hash_table[bi * HASH_ENTRIES_PER_BLOCK + ei];
                if e.flags != 0 {
                    let o = ei * HASH_ENTRY_SIZE;
                    self.scratch_a[o..o + 32].copy_from_slice(&e.hash);
                    write_u64(&mut self.scratch_a, o + 32, e.block_id);
                    write_u32(&mut self.scratch_a, o + 40, e.refcount);
                    write_u32(&mut self.scratch_a, o + 44, e.flags);
                }
            }
            dev.write_block(blk, &self.scratch_a)?;
            *slot = blk;
        }

        let new_bm_blk = self.alloc_block()?;
        self.free_block(old_vol_blk);
        for old_h in old_hash_blks {
            self.free_block(old_h);
        }
        self.free_block(old_bm_blk);

        Self::bit_set(&mut self.alloc_bitmap, 0, true);
        Self::bit_set(&mut self.alloc_bitmap, 1, true);
        dev.write_block(new_bm_blk, &self.alloc_bitmap)?;

        dev.flush()?;

        self.sb.generation = self.sb.generation.wrapping_add(1);
        self.sb.vol_table_block = new_vol_blk;
        self.sb.hash_index_blocks = new_hash_blks;
        self.sb.alloc_bitmap_block = new_bm_blk;

        let sb_slot = self.sb.generation & 1;
        encode_superblock_into(&self.sb, &mut self.scratch_a);
        dev.write_block(sb_slot, &self.scratch_a)?;

        dev.flush()?;
        self.prev_live_bitmap.copy_from_slice(&self.alloc_bitmap);
        Ok(())
    }

    pub fn stats(&self) -> FsStats {
        let mut allocated = 0u64;
        for blk in 0..self.sb.total_blocks {
            if Self::bit_get(&self.alloc_bitmap, blk) {
                allocated += 1;
            }
        }
        let hash_entries = self.hash_table.iter().filter(|e| e.flags != 0).count() as u64;
        let volume_count = self.volumes.iter().filter(|v| v.vol_id != 0).count() as u64;
        FsStats {
            total_blocks: self.sb.total_blocks,
            allocated_blocks: allocated,
            hash_entries,
            volume_count,
            generation: self.sb.generation,
        }
    }

    #[inline(never)]
    pub fn create_volume(
        &mut self,
        dev: &mut impl BlockDevice,
        quota_bytes: u64,
    ) -> Result<u64, FsError> {
        let slot_idx = self
            .volumes
            .iter()
            .position(|v| v.vol_id == 0)
            .ok_or(FsError::TableFull)?;
        let vol_id = self.sb.next_vol_id;
        let token = self.sb.next_token;
        self.sb.next_vol_id = vol_id + 1;
        self.sb.next_token = token.wrapping_add(0x9E37_79B9_7F4A_7C15) | 1;

        let root_blk = self.alloc_block()?;
        self.files_scratch.fill(FileEntry::default());
        encode_vol_root(vol_id, &self.files_scratch, &mut self.scratch_a);
        dev.write_block(root_blk, &self.scratch_a)?;

        self.volumes[slot_idx] = VolumeEntry {
            vol_id,
            quota_bytes,
            used_bytes: 0,
            active_root_block: root_blk,
            snapshot_root_block: 0,
            token,
            _reserved: [0; 2],
        };
        self.commit(dev)?;
        Ok(vol_id)
    }

    pub fn open_volume_token(&self, vol_id: u64) -> Result<u64, FsError> {
        let v = self
            .volumes
            .iter()
            .find(|v| v.vol_id == vol_id && vol_id != 0)
            .ok_or(FsError::NotFound)?;
        Ok(v.token)
    }

    fn find_vol_idx_by_token(&self, token: u64) -> Result<usize, FsError> {
        if token == 0 {
            return Err(FsError::NotFound);
        }
        self.volumes
            .iter()
            .position(|v| v.vol_id != 0 && v.token == token)
            .ok_or(FsError::NotFound)
    }

    #[inline(never)]
    fn free_tree(
        &mut self,
        dev: &mut impl BlockDevice,
        root_blk: u64,
        secure_zero: bool,
    ) -> Result<(), FsError> {
        if root_blk == 0 {
            return Ok(());
        }
        dev.read_block(root_blk, &mut self.scratch_a)?;
        decode_vol_root_into(&self.scratch_a, &mut self.files_scratch)?;

        for i in 0..MAX_FILES_PER_VOL {
            let f = self.files_scratch[i];
            if f.name[0] == 0 {
                continue;
            }
            if f.map_block != 0 {
                dev.read_block(f.map_block, &mut self.scratch_a)?;
                for bi in 0..(f.block_count as usize) {
                    let data_blk = read_u64(&self.scratch_a, bi * 8);
                    self.dec_data_ref(dev, data_blk, secure_zero)?;
                }
                if secure_zero {
                    dev.write_block(f.map_block, &ZERO_BLOCK)?;
                }
                self.free_block(f.map_block);
            }
        }
        if secure_zero {
            dev.write_block(root_blk, &ZERO_BLOCK)?;
        }
        self.free_block(root_blk);
        Ok(())
    }

    #[inline(never)]
    pub fn delete_volume(&mut self, dev: &mut impl BlockDevice, vol_id: u64) -> Result<(), FsError> {
        let idx = self
            .volumes
            .iter()
            .position(|v| v.vol_id == vol_id && vol_id != 0)
            .ok_or(FsError::NotFound)?;
        let active_root = self.volumes[idx].active_root_block;
        let snap_root = self.volumes[idx].snapshot_root_block;

        self.free_tree(dev, active_root, true)?;
        self.free_tree(dev, snap_root, true)?;
        self.volumes[idx] = VolumeEntry::default();
        self.commit(dev)
    }

    fn compute_tree_bytes(
        &mut self,
        dev: &mut impl BlockDevice,
        root_blk: u64,
    ) -> Result<u64, FsError> {
        if root_blk == 0 {
            return Ok(0);
        }
        dev.read_block(root_blk, &mut self.scratch_a)?;
        decode_vol_root_into(&self.scratch_a, &mut self.files_scratch)?;
        let mut total = 0u64;
        for f in &self.files_scratch {
            if f.name[0] != 0 {
                total = total.saturating_add(f.size);
            }
        }
        Ok(total)
    }

    pub fn volume_usage(
        &mut self,
        dev: &mut impl BlockDevice,
        token: u64,
    ) -> Result<VolumeUsage, FsError> {
        let idx = self.find_vol_idx_by_token(token)?;
        let v = self.volumes[idx];
        dev.read_block(v.active_root_block, &mut self.scratch_a)?;
        let (_, count) = decode_vol_root_into(&self.scratch_a, &mut self.files_scratch)?;
        Ok(VolumeUsage {
            used_bytes: v.used_bytes,
            quota_bytes: v.quota_bytes,
            file_count: count,
        })
    }

    #[inline(never)]
    pub fn write_file(
        &mut self,
        dev: &mut impl BlockDevice,
        token: u64,
        name: &str,
        data: &[u8],
    ) -> Result<(), FsError> {
        let norm_name = validate_name(name)?;
        let blocks_needed = data.len().div_ceil(BLOCK_SIZE);
        if blocks_needed > MAX_BLOCKS_PER_FILE {
            return Err(FsError::QuotaExceeded);
        }
        let idx = self.find_vol_idx_by_token(token)?;
        let v = self.volumes[idx];

        dev.read_block(v.active_root_block, &mut self.scratch_a)?;
        let (vol_id, _) = decode_vol_root_into(&self.scratch_a, &mut self.files_scratch)?;

        let existing_pos = self.files_scratch.iter().position(|f| f.name == norm_name);
        let old_size = existing_pos.map(|p| self.files_scratch[p].size).unwrap_or(0);
        let new_used = v
            .used_bytes
            .saturating_sub(old_size)
            .saturating_add(data.len() as u64);
        if new_used > v.quota_bytes {
            return Err(FsError::QuotaExceeded);
        }

        let target_pos = match existing_pos {
            Some(p) => p,
            None => self
                .files_scratch
                .iter()
                .position(|f| f.name[0] == 0)
                .ok_or(FsError::TableFull)?,
        };

        if let Some(p) = existing_pos {
            let old_map = self.files_scratch[p].map_block;
            let old_cnt = self.files_scratch[p].block_count as usize;
            if old_map != 0 {
                dev.read_block(old_map, &mut self.scratch_a)?;
                for bi in 0..old_cnt {
                    let data_blk = read_u64(&self.scratch_a, bi * 8);
                    self.dec_data_ref(dev, data_blk, false)?;
                }
                self.free_block(old_map);
            }
        }

        self.scratch_a.fill(0);
        for bi in 0..blocks_needed {
            let start = bi * BLOCK_SIZE;
            let end = (start + BLOCK_SIZE).min(data.len());
            self.scratch_b.fill(0);
            self.scratch_b[..end - start].copy_from_slice(&data[start..end]);
            let data_blk = self.put_data_block_from_scratch_b(dev)?;
            write_u64(&mut self.scratch_a, bi * 8, data_blk);
        }
        let new_map_blk = if blocks_needed > 0 {
            let blk = self.alloc_block()?;
            dev.write_block(blk, &self.scratch_a)?;
            blk
        } else {
            0
        };

        self.files_scratch[target_pos] = FileEntry {
            name: norm_name,
            size: data.len() as u64,
            map_block: new_map_blk,
            block_count: blocks_needed as u32,
            _pad: 0,
        };

        let new_root_blk = self.alloc_block()?;
        encode_vol_root(vol_id, &self.files_scratch, &mut self.scratch_a);
        dev.write_block(new_root_blk, &self.scratch_a)?;
        self.free_block(v.active_root_block);

        self.volumes[idx].active_root_block = new_root_blk;
        self.volumes[idx].used_bytes = new_used;
        self.commit(dev)
    }

    #[inline(never)]
    pub fn read_file(
        &mut self,
        dev: &mut impl BlockDevice,
        token: u64,
        name: &str,
        out: &mut [u8],
    ) -> Result<usize, FsError> {
        let norm_name = validate_name(name)?;
        let idx = self.find_vol_idx_by_token(token)?;
        let active_root = self.volumes[idx].active_root_block;

        dev.read_block(active_root, &mut self.scratch_a)?;
        decode_vol_root_into(&self.scratch_a, &mut self.files_scratch)?;
        let f = *self
            .files_scratch
            .iter()
            .find(|f| f.name == norm_name)
            .ok_or(FsError::NotFound)?;

        let total_len = f.size as usize;
        let to_read = total_len.min(out.len());
        if to_read == 0 || f.map_block == 0 {
            return Ok(0);
        }

        dev.read_block(f.map_block, &mut self.scratch_b)?;
        let mut copied = 0usize;
        let mut bi = 0usize;
        while copied < to_read && bi < f.block_count as usize {
            let blk = read_u64(&self.scratch_b, bi * 8);
            dev.read_block(blk, &mut self.scratch_a)?;
            let chunk = (to_read - copied).min(BLOCK_SIZE);
            out[copied..copied + chunk].copy_from_slice(&self.scratch_a[..chunk]);
            copied += chunk;
            bi += 1;
        }
        Ok(copied)
    }

    #[inline(never)]
    pub fn delete_file(
        &mut self,
        dev: &mut impl BlockDevice,
        token: u64,
        name: &str,
    ) -> Result<(), FsError> {
        let norm_name = validate_name(name)?;
        let idx = self.find_vol_idx_by_token(token)?;
        let v = self.volumes[idx];

        dev.read_block(v.active_root_block, &mut self.scratch_a)?;
        let (vol_id, _) = decode_vol_root_into(&self.scratch_a, &mut self.files_scratch)?;
        let pos = self
            .files_scratch
            .iter()
            .position(|f| f.name == norm_name)
            .ok_or(FsError::NotFound)?;

        let old_file = self.files_scratch[pos];
        if old_file.map_block != 0 {
            dev.read_block(old_file.map_block, &mut self.scratch_a)?;
            for bi in 0..(old_file.block_count as usize) {
                let data_blk = read_u64(&self.scratch_a, bi * 8);
                self.dec_data_ref(dev, data_blk, false)?;
            }
            self.free_block(old_file.map_block);
        }
        self.files_scratch[pos] = FileEntry::default();

        let new_root_blk = self.alloc_block()?;
        encode_vol_root(vol_id, &self.files_scratch, &mut self.scratch_a);
        dev.write_block(new_root_blk, &self.scratch_a)?;
        self.free_block(v.active_root_block);

        self.volumes[idx].active_root_block = new_root_blk;
        self.volumes[idx].used_bytes = v.used_bytes.saturating_sub(old_file.size);
        self.commit(dev)
    }

    #[inline(never)]
    pub fn snapshot(&mut self, dev: &mut impl BlockDevice, token: u64) -> Result<(), FsError> {
        let idx = self.find_vol_idx_by_token(token)?;
        let v = self.volumes[idx];

        let active_bytes = self.compute_tree_bytes(dev, v.active_root_block)?;
        let snap_bytes_old = self.compute_tree_bytes(dev, v.snapshot_root_block)?;
        let new_used = v
            .used_bytes
            .saturating_sub(snap_bytes_old)
            .saturating_add(active_bytes);
        if new_used > v.quota_bytes {
            return Err(FsError::QuotaExceeded);
        }

        if v.snapshot_root_block != 0 {
            self.free_tree(dev, v.snapshot_root_block, false)?;
        }

        dev.read_block(v.active_root_block, &mut self.scratch_a)?;
        let (vol_id, _) = decode_vol_root_into(&self.scratch_a, &mut self.files_scratch)?;

        for i in 0..MAX_FILES_PER_VOL {
            let map_blk = self.files_scratch[i].map_block;
            let block_count = self.files_scratch[i].block_count as usize;
            if self.files_scratch[i].name[0] == 0 || map_blk == 0 {
                continue;
            }
            dev.read_block(map_blk, &mut self.scratch_b)?;
            for bi in 0..block_count {
                let data_blk = read_u64(&self.scratch_b, bi * 8);
                self.inc_data_ref(data_blk);
            }
            let snap_map_blk = self.alloc_block()?;
            dev.write_block(snap_map_blk, &self.scratch_b)?;
            self.files_scratch[i].map_block = snap_map_blk;
        }

        let snap_root_blk = self.alloc_block()?;
        encode_vol_root(vol_id, &self.files_scratch, &mut self.scratch_a);
        dev.write_block(snap_root_blk, &self.scratch_a)?;

        self.volumes[idx].snapshot_root_block = snap_root_blk;
        self.volumes[idx].used_bytes = new_used;
        self.commit(dev)
    }

    #[inline(never)]
    pub fn rollback(&mut self, dev: &mut impl BlockDevice, token: u64) -> Result<(), FsError> {
        let idx = self.find_vol_idx_by_token(token)?;
        let v = self.volumes[idx];
        if v.snapshot_root_block == 0 {
            return Err(FsError::NoSnapshot);
        }

        self.free_tree(dev, v.active_root_block, false)?;
        let restored_bytes = self.compute_tree_bytes(dev, v.snapshot_root_block)?;

        self.volumes[idx].active_root_block = v.snapshot_root_block;
        self.volumes[idx].snapshot_root_block = 0;
        self.volumes[idx].used_bytes = restored_bytes;
        self.commit(dev)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::boxed::Box;
    use std::vec;
    use std::vec::Vec;

    struct MemDisk {
        blocks: Vec<[u8; BLOCK_SIZE]>,
        fail_after_writes: Option<usize>,
        writes_done: usize,
    }

    impl MemDisk {
        fn new(count: usize) -> Self {
            Self {
                blocks: vec![[0u8; BLOCK_SIZE]; count],
                fail_after_writes: None,
                writes_done: 0,
            }
        }
    }

    impl BlockDevice for MemDisk {
        fn read_block(&mut self, block_id: u64, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), FsError> {
            let b = self.blocks.get(block_id as usize).ok_or(FsError::Io)?;
            buf.copy_from_slice(b);
            Ok(())
        }
        fn write_block(&mut self, block_id: u64, buf: &[u8; BLOCK_SIZE]) -> Result<(), FsError> {
            if let Some(limit) = self.fail_after_writes {
                if self.writes_done >= limit {
                    return Err(FsError::Io);
                }
            }
            let b = self.blocks.get_mut(block_id as usize).ok_or(FsError::Io)?;
            b.copy_from_slice(buf);
            self.writes_done += 1;
            Ok(())
        }
        fn flush(&mut self) -> Result<(), FsError> {
            Ok(())
        }
    }

    #[test]
    fn volume_lifecycle_quota_snapshot_zero_leak_delete() {
        let mut disk = MemDisk::new(256);
        let mut fs = Box::new(CowFs::empty());
        fs.format_in_place(&mut disk, 256).unwrap();

        let v1 = fs.create_volume(&mut disk, 16384).unwrap();
        let t1 = fs.open_volume_token(v1).unwrap();
        fs.write_file(&mut disk, t1, "keep.txt", b"persist-me").unwrap();
        let baseline = fs.stats();

        let v2 = fs.create_volume(&mut disk, 16384).unwrap();
        let t2 = fs.open_volume_token(v2).unwrap();
        fs.write_file(&mut disk, t2, "temp.txt", b"version-1").unwrap();
        fs.snapshot(&mut disk, t2).unwrap();
        fs.write_file(&mut disk, t2, "temp.txt", b"version-2").unwrap();

        let mut buf = [0u8; 64];
        let n = fs.read_file(&mut disk, t2, "temp.txt", &mut buf).unwrap();
        assert_eq!(&buf[..n], b"version-2");

        let big = vec![0xAAu8; 17000];
        assert_eq!(fs.write_file(&mut disk, t2, "big.bin", &big), Err(FsError::QuotaExceeded));

        assert_eq!(fs.read_file(&mut disk, t1, "../keep.txt", &mut buf), Err(FsError::InvalidPath));
        assert_eq!(fs.read_file(&mut disk, t1, "temp.txt", &mut buf), Err(FsError::NotFound));

        fs.rollback(&mut disk, t2).unwrap();
        let n2 = fs.read_file(&mut disk, t2, "temp.txt", &mut buf).unwrap();
        assert_eq!(&buf[..n2], b"version-1");

        fs.delete_volume(&mut disk, v2).unwrap();
        let after = fs.stats();
        assert_eq!(after.volume_count, baseline.volume_count);
        assert_eq!(after.allocated_blocks, baseline.allocated_blocks);
        assert_eq!(after.hash_entries, baseline.hash_entries);
        assert_eq!(fs.open_volume_token(v2), Err(FsError::NotFound));

        let mut fs2 = Box::new(CowFs::empty());
        fs2.mount_in_place(&mut disk).unwrap();
        let n3 = fs2.read_file(&mut disk, t1, "keep.txt", &mut buf).unwrap();
        assert_eq!(&buf[..n3], b"persist-me");
    }

    #[test]
    fn power_loss_mid_commit_mounts_previous_consistent_state() {
        let mut disk = MemDisk::new(256);
        let mut fs = Box::new(CowFs::empty());
        fs.format_in_place(&mut disk, 256).unwrap();
        let v1 = fs.create_volume(&mut disk, 16384).unwrap();
        let t1 = fs.open_volume_token(v1).unwrap();
        fs.write_file(&mut disk, t1, "safe.txt", b"committed").unwrap();

        disk.writes_done = 0;
        disk.fail_after_writes = Some(3);
        assert_eq!(fs.write_file(&mut disk, t1, "safe.txt", b"torn-write"), Err(FsError::Io));

        disk.fail_after_writes = None;
        let mut recovered = Box::new(CowFs::empty());
        recovered.mount_in_place(&mut disk).unwrap();
        let mut buf = [0u8; 32];
        let n = recovered.read_file(&mut disk, t1, "safe.txt", &mut buf).unwrap();
        assert_eq!(&buf[..n], b"committed");
    }
}
