// cowfs-core/src/lib.rs
#![no_std]

//! `cowfs` v2: deterministic, copy-on-write, content-addressed, per-app volume filesystem.
//!
//! Zero heap allocation, zero unbounded caches, zero journal. Supports up to 256 isolated
//! volumes (enough for >= 64 apps with separate `data_vol` and `code_vol` volumes plus
//! system volumes) and offset/chunked file read/write up to `MAX_BLOCKS_PER_FILE * BLOCK_SIZE`
//! (2 MiB) while keeping bulk metadata strictly in `.bss`/heap.

pub mod blake2b;

use blake2b::blake2b_256;

pub const BLOCK_SIZE: usize = 4096;
pub const SUPERBLOCK_MAGIC: [u8; 8] = *b"MYOSCFS1";
pub const VOL_ROOT_MAGIC: [u8; 8] = *b"CVOLROOT";
pub const COWFS_VERSION: u32 = 2;

pub const MAX_BLOCKS: usize = 32_768;
pub const BITMAP_BYTES: usize = MAX_BLOCKS / 8;
pub const VOL_TABLE_BLOCKS: usize = 4;
pub const VOLS_PER_BLOCK: usize = BLOCK_SIZE / 64;
pub const MAX_VOLUMES: usize = VOL_TABLE_BLOCKS * VOLS_PER_BLOCK;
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
    vol_table_blocks: [u64; VOL_TABLE_BLOCKS],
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
            vol_table_blocks: [0; VOL_TABLE_BLOCKS],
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
    write_u64(buf, 40, sb.vol_table_blocks[0]);
    write_u64(buf, 48, sb.next_vol_id);
    write_u64(buf, 56, sb.next_token);
    for (i, &blk) in sb.hash_index_blocks.iter().enumerate() {
        write_u64(buf, 64 + i * 8, blk);
    }
    for (i, &blk) in sb.vol_table_blocks.iter().enumerate() {
        write_u64(buf, 128 + i * 8, blk);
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
    if total_blocks < 32 || total_blocks as usize > MAX_BLOCKS {
        return None;
    }
    let alloc_bitmap_block = read_u64(buf, 32);
    if alloc_bitmap_block < 2 || alloc_bitmap_block >= total_blocks {
        return None;
    }
    let mut vol_table_blocks = [0u64; VOL_TABLE_BLOCKS];
    for (i, slot) in vol_table_blocks.iter_mut().enumerate() {
        let blk = read_u64(buf, 128 + i * 8);
        if blk < 2 || blk >= total_blocks {
            return None;
        }
        *slot = blk;
    }
    let mut hash_index_blocks = [0u64; HASH_INDEX_BLOCKS];
    for (i, slot) in hash_index_blocks.iter_mut().enumerate() {
        let blk = read_u64(buf, 64 + i * 8);
        if blk < 2 || blk >= total_blocks {
            return None;
        }
        *slot = blk;
    }
    Some(Superblock {
        generation: read_u64(buf, 16),
        total_blocks,
        alloc_bitmap_block,
        vol_table_blocks,
        hash_index_blocks,
        next_vol_id: read_u64(buf, 48),
        next_token: read_u64(buf, 56),
    })
}

/// Returns `Ok(true)` only if every single byte across `0..total_blocks` is strictly zero.
pub fn is_partition_blank(dev: &mut impl BlockDevice, total_blocks: u64) -> Result<bool, FsError> {
    if total_blocks < 32 || total_blocks as usize > MAX_BLOCKS {
        return Ok(false);
    }
    let mut buf = [0u8; BLOCK_SIZE];
    for blk in 0..total_blocks {
        dev.read_block(blk, &mut buf)?;
        if buf.iter().any(|&b| b != 0) {
            return Ok(false);
        }
    }
    Ok(true)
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

fn decode_vol_table_chunk_into(buf: &[u8; BLOCK_SIZE], out: &mut [VolumeEntry]) {
    for (i, v) in out.iter_mut().take(VOLS_PER_BLOCK).enumerate() {
        let o = i * 64;
        v.vol_id = read_u64(buf, o);
        v.quota_bytes = read_u64(buf, o + 8);
        v.used_bytes = read_u64(buf, o + 16);
        v.active_root_block = read_u64(buf, o + 24);
        v.snapshot_root_block = read_u64(buf, o + 32);
        v.token = read_u64(buf, o + 40);
    }
}

fn encode_vol_table_chunk(vols: &[VolumeEntry], buf: &mut [u8; BLOCK_SIZE]) {
    buf.fill(0);
    for (i, v) in vols.iter().take(VOLS_PER_BLOCK).enumerate() {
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
    map_scratch: [u8; BLOCK_SIZE],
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
            map_scratch: [0; BLOCK_SIZE],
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
        self.sb = Superblock::empty();
        self.alloc_bitmap.fill(0);
        self.prev_live_bitmap.fill(0);
        self.volumes.fill(VolumeEntry::default());
        self.hash_table.fill(HashEntry::empty());
        self.files_scratch.fill(FileEntry::default());
        self.map_scratch.fill(0);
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

        for (bi, &blk) in chosen.vol_table_blocks.iter().enumerate() {
            dev.read_block(blk, &mut self.scratch_a)?;
            let start = bi * VOLS_PER_BLOCK;
            decode_vol_table_chunk_into(
                &self.scratch_a,
                &mut self.volumes[start..start + VOLS_PER_BLOCK],
            );
        }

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
        let old_vol_blks = self.sb.vol_table_blocks;
        let old_hash_blks = self.sb.hash_index_blocks;
        let old_bm_blk = self.sb.alloc_bitmap_block;

        let mut new_vol_blks = [0u64; VOL_TABLE_BLOCKS];
        for (bi, slot) in new_vol_blks.iter_mut().enumerate() {
            let blk = self.alloc_block()?;
            let start = bi * VOLS_PER_BLOCK;
            encode_vol_table_chunk(
                &self.volumes[start..start + VOLS_PER_BLOCK],
                &mut self.scratch_a,
            );
            dev.write_block(blk, &self.scratch_a)?;
            *slot = blk;
        }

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
        for old_v in old_vol_blks {
            self.free_block(old_v);
        }
        for old_h in old_hash_blks {
            self.free_block(old_h);
        }
        self.free_block(old_bm_blk);

        Self::bit_set(&mut self.alloc_bitmap, 0, true);
        Self::bit_set(&mut self.alloc_bitmap, 1, true);
        dev.write_block(new_bm_blk, &self.alloc_bitmap)?;

        dev.flush()?;

        self.sb.generation = self.sb.generation.wrapping_add(1);
        self.sb.vol_table_blocks = new_vol_blks;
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
                    if data_blk != 0 {
                        self.dec_data_ref(dev, data_blk, secure_zero)?;
                    }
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
    pub fn file_size(
        &mut self,
        dev: &mut impl BlockDevice,
        token: u64,
        name: &str,
    ) -> Result<u64, FsError> {
        let norm_name = validate_name(name)?;
        let idx = self.find_vol_idx_by_token(token)?;
        let active_root = self.volumes[idx].active_root_block;

        dev.read_block(active_root, &mut self.scratch_a)?;
        decode_vol_root_into(&self.scratch_a, &mut self.files_scratch)?;
        let f = self
            .files_scratch
            .iter()
            .find(|f| f.name == norm_name)
            .ok_or(FsError::NotFound)?;
        Ok(f.size)
    }

    /// Writes `data` at arbitrary byte `offset` inside `name`, preserving untouched bytes.
    /// When `truncate_after` is `true`, the file size is set to `offset + data.len()`.
    /// When `false`, the file size becomes `old_size.max(offset + data.len())` and any gap
    /// past `old_size` is zero-filled using deduplicated zero blocks.
    #[inline(never)]
    pub fn write_file_at(
        &mut self,
        dev: &mut impl BlockDevice,
        token: u64,
        name: &str,
        offset: u64,
        data: &[u8],
        truncate_after: bool,
    ) -> Result<u64, FsError> {
        let norm_name = validate_name(name)?;
        let max_file_bytes = (MAX_BLOCKS_PER_FILE * BLOCK_SIZE) as u64;
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(FsError::QuotaExceeded)?;
        if end > max_file_bytes {
            return Err(FsError::QuotaExceeded);
        }

        let idx = self.find_vol_idx_by_token(token)?;
        let v = self.volumes[idx];

        dev.read_block(v.active_root_block, &mut self.scratch_a)?;
        let (vol_id, _) = decode_vol_root_into(&self.scratch_a, &mut self.files_scratch)?;

        let existing_pos = self.files_scratch.iter().position(|f| f.name == norm_name);
        let old_size = existing_pos.map(|p| self.files_scratch[p].size).unwrap_or(0);
        let old_map = existing_pos
            .map(|p| self.files_scratch[p].map_block)
            .unwrap_or(0);
        let old_cnt = existing_pos
            .map(|p| self.files_scratch[p].block_count as usize)
            .unwrap_or(0);

        let new_size = if truncate_after {
            end
        } else {
            old_size.max(end)
        };

        if existing_pos.is_some() && data.is_empty() && new_size == old_size {
            return Ok(old_size);
        }

        let new_used = v
            .used_bytes
            .saturating_sub(old_size)
            .saturating_add(new_size);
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

        // Keep original map untouched in `scratch_a` (never written by `put_data_block_from_scratch_b`)
        // while building the updated map in `map_scratch`.
        if old_map != 0 {
            dev.read_block(old_map, &mut self.scratch_a)?;
            self.map_scratch.copy_from_slice(&self.scratch_a);
        } else {
            self.map_scratch.fill(0);
        }

        let new_cnt = (new_size as usize).div_ceil(BLOCK_SIZE);
        let mut written_mask = [0u8; MAX_BLOCKS_PER_FILE / 8];
        let mut new_map_blk = 0u64;
        let mut new_root_blk = 0u64;

        let build_res = (|| -> Result<(), FsError> {
            let data_start_bi = (offset as usize) / BLOCK_SIZE;
            let data_end_bi = (end as usize).div_ceil(BLOCK_SIZE);

            // If extending past `old_size`, ensure any partial tail in the old last block is zeroed.
            if new_size > old_size && old_cnt > 0 {
                let tail_off = (old_size as usize) % BLOCK_SIZE;
                if tail_off != 0 {
                    let last_old_bi = old_cnt - 1;
                    if last_old_bi < data_start_bi {
                        let old_blk = read_u64(&self.scratch_a, last_old_bi * 8);
                        if old_blk != 0 {
                            dev.read_block(old_blk, &mut self.scratch_b)?;
                        } else {
                            self.scratch_b.fill(0);
                        }
                        self.scratch_b[tail_off..].fill(0);
                        let new_blk = self.put_data_block_from_scratch_b(dev)?;
                        write_u64(&mut self.map_scratch, last_old_bi * 8, new_blk);
                        written_mask[last_old_bi / 8] |= 1 << (last_old_bi % 8);
                    }
                }
            }

            // Fill sparse zero gap blocks between `old_cnt` and `data_start_bi` (or `new_cnt` when extending with empty data).
            if new_size > old_size {
                let gap_end = if !data.is_empty() {
                    data_start_bi.min(new_cnt)
                } else {
                    new_cnt
                };
                for bi in old_cnt..gap_end {
                    self.scratch_b.fill(0);
                    let new_blk = self.put_data_block_from_scratch_b(dev)?;
                    write_u64(&mut self.map_scratch, bi * 8, new_blk);
                    written_mask[bi / 8] |= 1 << (bi % 8);
                }
            }

            // Write every block covered by `[offset, end)`.
            if !data.is_empty() {
                for bi in data_start_bi..data_end_bi {
                    let blk_file_start = (bi * BLOCK_SIZE) as u64;
                    let blk_file_end = blk_file_start + (BLOCK_SIZE as u64);

                    let write_start = offset.max(blk_file_start);
                    let write_end = end.min(blk_file_end);
                    let in_blk_start = (write_start - blk_file_start) as usize;
                    let in_blk_end = (write_end - blk_file_start) as usize;
                    let src_start = (write_start - offset) as usize;
                    let src_end = (write_end - offset) as usize;

                    let is_full_overwrite = in_blk_start == 0 && in_blk_end == BLOCK_SIZE;
                    if !is_full_overwrite && bi < old_cnt {
                        let old_blk = read_u64(&self.scratch_a, bi * 8);
                        if old_blk != 0 {
                            dev.read_block(old_blk, &mut self.scratch_b)?;
                        } else {
                            self.scratch_b.fill(0);
                        }
                        if blk_file_end > old_size && old_size >= blk_file_start {
                            let old_tail = (old_size - blk_file_start) as usize;
                            self.scratch_b[old_tail..].fill(0);
                        }
                    } else if !is_full_overwrite {
                        self.scratch_b.fill(0);
                    }

                    self.scratch_b[in_blk_start..in_blk_end]
                        .copy_from_slice(&data[src_start..src_end]);

                    if truncate_after && blk_file_end > new_size && new_size >= blk_file_start {
                        let new_tail = (new_size - blk_file_start) as usize;
                        self.scratch_b[new_tail..].fill(0);
                    }

                    let new_blk = self.put_data_block_from_scratch_b(dev)?;
                    write_u64(&mut self.map_scratch, bi * 8, new_blk);
                    written_mask[bi / 8] |= 1 << (bi % 8);
                }
            }

            // If truncating to a smaller partial block that `data` did not touch, zero its tail.
            if truncate_after && new_cnt > 0 {
                let last_new_bi = new_cnt - 1;
                let new_tail = (new_size as usize) % BLOCK_SIZE;
                let already_written =
                    (written_mask[last_new_bi / 8] & (1 << (last_new_bi % 8))) != 0;
                if new_tail != 0
                    && new_size < old_size
                    && !already_written
                    && last_new_bi < old_cnt
                {
                    let old_blk = read_u64(&self.scratch_a, last_new_bi * 8);
                    if old_blk != 0 {
                        dev.read_block(old_blk, &mut self.scratch_b)?;
                    } else {
                        self.scratch_b.fill(0);
                    }
                    self.scratch_b[new_tail..].fill(0);
                    let new_blk = self.put_data_block_from_scratch_b(dev)?;
                    write_u64(&mut self.map_scratch, last_new_bi * 8, new_blk);
                    written_mask[last_new_bi / 8] |= 1 << (last_new_bi % 8);
                }
            }

            if new_cnt < old_cnt {
                for bi in new_cnt..old_cnt {
                    write_u64(&mut self.map_scratch, bi * 8, 0);
                }
            }

            new_map_blk = if new_cnt > 0 {
                let blk = self.alloc_block()?;
                dev.write_block(blk, &self.map_scratch)?;
                blk
            } else {
                0
            };

            self.files_scratch[target_pos] = FileEntry {
                name: norm_name,
                size: new_size,
                map_block: new_map_blk,
                block_count: new_cnt as u32,
                _pad: 0,
            };

            new_root_blk = self.alloc_block()?;
            encode_vol_root(vol_id, &self.files_scratch, &mut self.scratch_b);
            dev.write_block(new_root_blk, &self.scratch_b)?;
            Ok(())
        })();

        if let Err(e) = build_res {
            for bi in 0..MAX_BLOCKS_PER_FILE {
                if (written_mask[bi / 8] & (1 << (bi % 8))) != 0 {
                    let new_blk = read_u64(&self.map_scratch, bi * 8);
                    if new_blk != 0 {
                        let _ = self.dec_data_ref(dev, new_blk, false);
                    }
                }
            }
            if new_map_blk != 0 {
                self.free_block(new_map_blk);
            }
            if new_root_blk != 0 {
                self.free_block(new_root_blk);
            }
            return Err(e);
        }

        // Release refcounts for replaced blocks and any truncated tail blocks.
        for bi in 0..old_cnt {
            let was_replaced = (written_mask[bi / 8] & (1 << (bi % 8))) != 0;
            let was_truncated = bi >= new_cnt;
            if was_replaced || was_truncated {
                let old_blk = read_u64(&self.scratch_a, bi * 8);
                if old_blk != 0 {
                    self.dec_data_ref(dev, old_blk, false)?;
                }
            }
        }
        if old_map != 0 {
            self.free_block(old_map);
        }
        self.free_block(v.active_root_block);

        self.volumes[idx].active_root_block = new_root_blk;
        self.volumes[idx].used_bytes = new_used;
        self.commit(dev)?;
        Ok(new_size)
    }

    #[inline(never)]
    pub fn write_file(
        &mut self,
        dev: &mut impl BlockDevice,
        token: u64,
        name: &str,
        data: &[u8],
    ) -> Result<(), FsError> {
        self.write_file_at(dev, token, name, 0, data, true).map(|_| ())
    }

    /// Reads up to `out.len()` bytes starting at `offset`, returning `(bytes_read, total_file_size)`.
    #[inline(never)]
    pub fn read_file_at(
        &mut self,
        dev: &mut impl BlockDevice,
        token: u64,
        name: &str,
        offset: u64,
        out: &mut [u8],
    ) -> Result<(usize, u64), FsError> {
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

        if offset >= f.size || out.is_empty() {
            return Ok((0, f.size));
        }
        if f.map_block == 0 {
            return Err(FsError::Corrupt);
        }

        let to_read = ((f.size - offset) as usize).min(out.len());
        dev.read_block(f.map_block, &mut self.scratch_b)?;
        let mut copied = 0usize;
        let mut bi = (offset / (BLOCK_SIZE as u64)) as usize;
        let mut in_blk = (offset % (BLOCK_SIZE as u64)) as usize;
        while copied < to_read {
            if bi >= f.block_count as usize {
                return Err(FsError::Corrupt);
            }
            let blk = read_u64(&self.scratch_b, bi * 8);
            let chunk = (to_read - copied).min(BLOCK_SIZE - in_blk);
            if blk == 0 {
                out[copied..copied + chunk].fill(0);
            } else {
                dev.read_block(blk, &mut self.scratch_a)?;
                out[copied..copied + chunk].copy_from_slice(&self.scratch_a[in_blk..in_blk + chunk]);
            }
            copied += chunk;
            bi += 1;
            in_blk = 0;
        }
        Ok((copied, f.size))
    }

    #[inline(never)]
    pub fn read_file(
        &mut self,
        dev: &mut impl BlockDevice,
        token: u64,
        name: &str,
        out: &mut [u8],
    ) -> Result<usize, FsError> {
        self.read_file_at(dev, token, name, 0, out).map(|(n, _)| n)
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
                if data_blk != 0 {
                    self.dec_data_ref(dev, data_blk, false)?;
                }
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
                if data_blk != 0 {
                    self.inc_data_ref(data_blk);
                }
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

    #[test]
    fn blank_check_and_corrupt_superblock_rejected() {
        let mut blank = MemDisk::new(64);
        assert_eq!(is_partition_blank(&mut blank, 64), Ok(true));

        blank.blocks[63][BLOCK_SIZE - 1] = 1;
        assert_eq!(is_partition_blank(&mut blank, 64), Ok(false));

        let mut disk = MemDisk::new(64);
        let mut fs = Box::new(CowFs::empty());
        fs.format_in_place(&mut disk, 64).unwrap();
        disk.blocks[0][0] ^= 0xFF;
        disk.blocks[1][0] ^= 0xFF;
        assert_eq!(fs.mount_in_place(&mut disk), Err(FsError::Corrupt));
        assert_eq!(is_partition_blank(&mut disk, 64), Ok(false));

        let mut crafted = [0u8; BLOCK_SIZE];
        crafted[0..8].copy_from_slice(&SUPERBLOCK_MAGIC);
        write_u32(&mut crafted, 8, COWFS_VERSION);
        write_u32(&mut crafted, 12, BLOCK_SIZE as u32);
        write_u64(&mut crafted, 24, 64);
        write_u64(&mut crafted, 32, 2);
        for i in 0..VOL_TABLE_BLOCKS {
            write_u64(&mut crafted, 128 + i * 8, 999);
        }
        let csum = blake2b_256(&crafted[..BLOCK_SIZE - 32]);
        crafted[BLOCK_SIZE - 32..].copy_from_slice(&csum);
        assert!(decode_superblock(&crafted).is_none());
    }

    #[test]
    fn supports_over_128_volumes_zero_leak() {
        let mut disk = MemDisk::new(1024);
        let mut fs = Box::new(CowFs::empty());
        fs.format_in_place(&mut disk, 1024).unwrap();
        let baseline = fs.stats();

        let mut vids = Vec::new();
        for i in 0..130usize {
            let vid = fs.create_volume(&mut disk, 8192).unwrap();
            let tok = fs.open_volume_token(vid).unwrap();
            let mut payload = [0u8; 8];
            payload.copy_from_slice(&(i as u64).to_le_bytes());
            fs.write_file(&mut disk, tok, "id.bin", &payload).unwrap();
            vids.push(vid);
        }
        assert_eq!(fs.stats().volume_count, 130);

        let mut remounted = Box::new(CowFs::empty());
        remounted.mount_in_place(&mut disk).unwrap();
        assert_eq!(remounted.stats().volume_count, 130);
        let tok_last = remounted.open_volume_token(vids[129]).unwrap();
        let mut out = [0u8; 8];
        let got = remounted.read_file(&mut disk, tok_last, "id.bin", &mut out).unwrap();
        assert_eq!(got, 8);
        assert_eq!(u64::from_le_bytes(out), 129);

        for vid in vids {
            remounted.delete_volume(&mut disk, vid).unwrap();
        }
        let after = remounted.stats();
        assert_eq!(after.volume_count, baseline.volume_count);
        assert_eq!(after.allocated_blocks, baseline.allocated_blocks);
        assert_eq!(after.hash_entries, baseline.hash_entries);
    }

    #[test]
    fn chunked_offset_read_write_unaligned_sparse_and_truncate() {
        let mut disk = MemDisk::new(512);
        let mut fs = Box::new(CowFs::empty());
        fs.format_in_place(&mut disk, 512).unwrap();
        let baseline = fs.stats();

        let vid = fs.create_volume(&mut disk, 512 * 1024).unwrap();
        let tok = fs.open_volume_token(vid).unwrap();

        // 200 KiB written in unaligned 65,472-byte IPC-sized chunks.
        let total = 204_800usize;
        let expected: Vec<u8> = (0..total)
            .map(|i| ((i.wrapping_mul(31)) ^ (i >> 8)) as u8)
            .collect();
        let chunk = 65_472usize;
        let mut off = 0usize;
        while off < total {
            let end = (off + chunk).min(total);
            let is_last = end == total;
            let sz = fs
                .write_file_at(&mut disk, tok, "large.bin", off as u64, &expected[off..end], is_last)
                .unwrap();
            assert_eq!(sz, end as u64);
            off = end;
        }
        assert_eq!(fs.file_size(&mut disk, tok, "large.bin"), Ok(total as u64));

        // Snapshot, then patch across chunk boundary (65,472) and block boundary (65,536).
        fs.snapshot(&mut disk, tok).unwrap();
        let patch = [0xA5u8; 200];
        let patched_sz = fs
            .write_file_at(&mut disk, tok, "large.bin", 65_400, &patch, false)
            .unwrap();
        assert_eq!(patched_sz, total as u64);

        let mut read_back = vec![0u8; total];
        let (got, fsz) = fs.read_file_at(&mut disk, tok, "large.bin", 0, &mut read_back).unwrap();
        assert_eq!(got, total);
        assert_eq!(fsz, total as u64);
        assert_eq!(&read_back[..65_400], &expected[..65_400]);
        assert_eq!(&read_back[65_400..65_600], &patch);
        assert_eq!(&read_back[65_600..], &expected[65_600..]);

        // Unaligned read past EOF returns (0, total).
        let mut eof_buf = [0u8; 16];
        assert_eq!(
            fs.read_file_at(&mut disk, tok, "large.bin", 300_000, &mut eof_buf),
            Ok((0, total as u64))
        );

        // Quota enforcement rejects write beyond volume quota without mutating file.
        assert_eq!(
            fs.write_file_at(&mut disk, tok, "large.bin", 510 * 1024, &[1u8; 4096], false),
            Err(FsError::QuotaExceeded)
        );
        assert_eq!(fs.file_size(&mut disk, tok, "large.bin"), Ok(total as u64));

        // Sparse extension zero-fills intermediate bytes cleanly.
        fs.write_file_at(&mut disk, tok, "sparse.bin", 10, b"HI", false).unwrap();
        fs.write_file_at(&mut disk, tok, "sparse.bin", 10_000, b"END", false).unwrap();
        let mut sp = vec![0xEEu8; 10_003];
        let (sp_got, sp_sz) = fs.read_file_at(&mut disk, tok, "sparse.bin", 0, &mut sp).unwrap();
        assert_eq!(sp_got, 10_003);
        assert_eq!(sp_sz, 10_003);
        assert!(sp[..10].iter().all(|&b| b == 0));
        assert_eq!(&sp[10..12], b"HI");
        assert!(sp[12..10_000].iter().all(|&b| b == 0));
        assert_eq!(&sp[10_000..10_003], b"END");

        // Truncate `large.bin` to 70,000 bytes (partial block boundary).
        assert_eq!(fs.write_file_at(&mut disk, tok, "large.bin", 70_000, &[], true), Ok(70_000));
        let mut trunc_buf = vec![0u8; 70_000];
        let (tg, tsz) = fs.read_file_at(&mut disk, tok, "large.bin", 0, &mut trunc_buf).unwrap();
        assert_eq!(tg, 70_000);
        assert_eq!(tsz, 70_000);
        assert_eq!(&trunc_buf[65_400..65_600], &patch);
        assert_eq!(&trunc_buf[65_600..70_000], &expected[65_600..70_000]);

        // Rollback restores pre-patch 200 KiB file and removes `sparse.bin`.
        fs.rollback(&mut disk, tok).unwrap();
        assert_eq!(fs.file_size(&mut disk, tok, "sparse.bin"), Err(FsError::NotFound));
        let (rb_got, rb_sz) = fs.read_file_at(&mut disk, tok, "large.bin", 0, &mut read_back).unwrap();
        assert_eq!(rb_got, total);
        assert_eq!(rb_sz, total as u64);
        assert_eq!(read_back, expected);

        fs.delete_volume(&mut disk, vid).unwrap();
        let after = fs.stats();
        assert_eq!(after.volume_count, baseline.volume_count);
        assert_eq!(after.allocated_blocks, baseline.allocated_blocks);
        assert_eq!(after.hash_entries, baseline.hash_entries);
    }
}
