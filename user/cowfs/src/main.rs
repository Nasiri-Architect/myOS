// user/cowfs/src/main.rs
#![no_std]
#![no_main]

//! User-space `cowfs` filesystem service (P0-5 + P1-8 + P1-11):
//! - Private per-volume SHM buffers bound to unforgeable endpoint badges.
//! - Chunked/offset file read/write (`LABEL_VOL_WRITE_AT`, `LABEL_VOL_READ_AT`, `LABEL_VOL_FILE_SIZE`)
//!   allowing files larger than the 64 KiB SHM window.
//! - Refuses to auto-format on ANY mount error unless the entire partition is
//!   verifiably blank (all zero bytes). Otherwise enters read-only safe mode and
//!   rejects all mutating operations until an explicit admin format command.
//! - Serves GPT Partition 3 (`MyOS Packages`) read-only via `fs::BADGE_PKGSTORE`
//!   even when the `cowfs` partition is corrupt or in safe mode.

mod gpt;

use core::cell::UnsafeCell;
use core::ptr;
use core::str;

use cowfs_core::{BLOCK_SIZE, BlockDevice, CowFs, FsError};
use myos_abi::{
    PKGSTORE_ENTRY_SIZE, PKGSTORE_HEADER_SIZE, PKGSTORE_MAGIC, PKGSTORE_MAX_ENTRIES,
    PKGSTORE_NAME_LEN, PKGSTORE_VERSION,
};
use userlib::{
    CAP_NONE, blk, cap_derive, cap_drop, cap_revoke, fs, ipc_call, ipc_recv, ipc_reply, mem_create,
    mem_map, mem_unmap, rights, uprintln, user_entry,
};

struct FsCell(UnsafeCell<CowFs>);
unsafe impl Sync for FsCell {}

struct FsDataCell(UnsafeCell<[u8; fs::MAX_DATA_LEN]>);
unsafe impl Sync for FsDataCell {}

static FS_STATE: FsCell = FsCell(UnsafeCell::new(CowFs::empty()));
static DATA_BUF: FsDataCell = FsDataCell(UnsafeCell::new([0u8; fs::MAX_DATA_LEN]));

#[derive(Copy, Clone)]
struct VolShmSlot {
    active: bool,
    token: u64,
    vol_id: u64,
    shm_cap_slot: u32,
    va: u64,
}

impl VolShmSlot {
    const fn empty(idx: usize) -> Self {
        Self {
            active: false,
            token: 0,
            vol_id: 0,
            shm_cap_slot: fs::SLOT_VOL_SHM_BASE + idx as u32,
            va: fs::CLIENT_SHM_BASE + (idx as u64) * fs::CLIENT_SHM_STRIDE,
        }
    }
}

fn release_vol_shm_slot(slot: &mut VolShmSlot) {
    if !slot.active {
        return;
    }
    unsafe {
        ptr::write_bytes(slot.va as *mut u8, 0, fs::SHM_BYTES as usize);
    }
    let _ = cap_revoke(slot.shm_cap_slot);
    let _ = mem_unmap(fs::SLOT_SELF, slot.va);
    let _ = cap_drop(slot.shm_cap_slot);
    slot.active = false;
    slot.token = 0;
    slot.vol_id = 0;
}

fn ensure_vol_shm(slots: &mut [VolShmSlot; fs::MAX_OPEN_VOLS], token: u64, vol_id: u64) -> Option<(u32, u64)> {
    if let Some(existing) = slots.iter().find(|s| s.active && s.token == token) {
        return Some((existing.shm_cap_slot, existing.va));
    }
    let free = slots.iter_mut().find(|s| !s.active)?;
    if mem_create(fs::SHM_PAGES, free.shm_cap_slot) != 0 {
        return None;
    }
    if mem_map(fs::SLOT_SELF, free.shm_cap_slot, free.va, rights::READ | rights::WRITE) != 0 {
        let _ = cap_drop(free.shm_cap_slot);
        return None;
    }
    unsafe {
        ptr::write_bytes(free.va as *mut u8, 0, fs::SHM_BYTES as usize);
    }
    free.active = true;
    free.token = token;
    free.vol_id = vol_id;
    Some((free.shm_cap_slot, free.va))
}

struct BlkIpcDevice {
    part_start_lba: u64,
}

impl gpt::RawSectorReader for BlkIpcDevice {
    fn read_sector(&mut self, lba: u64, out: &mut [u8; 512]) -> Result<(), FsError> {
        let r = ipc_call(fs::SLOT_BLK_EP, blk::LABEL_BLK_READ, lba, 1, 0, CAP_NONE, CAP_NONE)
            .map_err(|_| FsError::Io)?;
        if r.label != 0 {
            return Err(FsError::Io);
        }
        unsafe {
            ptr::copy_nonoverlapping(fs::BLK_SHM_VA as *const u8, out.as_mut_ptr(), 512);
        }
        Ok(())
    }
}

impl BlockDevice for BlkIpcDevice {
    fn read_block(&mut self, block_id: u64, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), FsError> {
        let lba = self.part_start_lba + block_id * 8;
        let r = ipc_call(fs::SLOT_BLK_EP, blk::LABEL_BLK_READ, lba, 8, 0, CAP_NONE, CAP_NONE)
            .map_err(|_| FsError::Io)?;
        if r.label != 0 {
            return Err(FsError::Io);
        }
        unsafe {
            ptr::copy_nonoverlapping(fs::BLK_SHM_VA as *const u8, buf.as_mut_ptr(), BLOCK_SIZE);
        }
        Ok(())
    }

    fn write_block(&mut self, block_id: u64, buf: &[u8; BLOCK_SIZE]) -> Result<(), FsError> {
        let lba = self.part_start_lba + block_id * 8;
        unsafe {
            ptr::copy_nonoverlapping(buf.as_ptr(), fs::BLK_SHM_VA as *mut u8, BLOCK_SIZE);
        }
        let r = ipc_call(fs::SLOT_BLK_EP, blk::LABEL_BLK_WRITE, lba, 8, 0, CAP_NONE, CAP_NONE)
            .map_err(|_| FsError::Io)?;
        if r.label != 0 {
            return Err(FsError::Io);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), FsError> {
        let r = ipc_call(fs::SLOT_BLK_EP, blk::LABEL_BLK_FLUSH, 0, 0, 0, CAP_NONE, CAP_NONE)
            .map_err(|_| FsError::Io)?;
        if r.label == 0 { Ok(()) } else { Err(FsError::Io) }
    }
}

/// Reads arbitrary byte range strictly within `[part_start_lba, part_start_lba + part_sectors)`.
fn read_part_bytes(
    part_start_lba: u64,
    part_sectors: u64,
    byte_offset: u64,
    out: &mut [u8],
) -> Result<(), FsError> {
    let part_bytes = part_sectors.saturating_mul(512);
    let end = byte_offset.checked_add(out.len() as u64).ok_or(FsError::InvalidPath)?;
    if end > part_bytes {
        return Err(FsError::InvalidPath);
    }
    let max_sectors = blk::SHM_PAGES * 8;
    let mut cur = byte_offset;
    let mut copied = 0usize;
    while copied < out.len() {
        let rem = out.len() - copied;
        let lba = part_start_lba + cur / 512;
        let in_sec = (cur % 512) as usize;
        let sectors = ((in_sec + rem).div_ceil(512) as u64).min(max_sectors);
        let r = ipc_call(fs::SLOT_BLK_EP, blk::LABEL_BLK_READ, lba, sectors, 0, CAP_NONE, CAP_NONE)
            .map_err(|_| FsError::Io)?;
        if r.label != 0 {
            return Err(FsError::Io);
        }
        let avail = (sectors as usize) * 512 - in_sec;
        let chunk = rem.min(avail);
        unsafe {
            ptr::copy_nonoverlapping(
                (fs::BLK_SHM_VA as *const u8).add(in_sec),
                out.as_mut_ptr().add(copied),
                chunk,
            );
        }
        cur += chunk as u64;
        copied += chunk;
    }
    Ok(())
}

struct PkgStoreEntry {
    name: [u8; PKGSTORE_NAME_LEN],
    offset: u64,
    size: u64,
}

fn read_pkgstore_count(start_lba: u64, sectors: u64) -> Result<usize, FsError> {
    let mut hdr = [0u8; PKGSTORE_HEADER_SIZE];
    read_part_bytes(start_lba, sectors, 0, &mut hdr)?;
    if hdr[0..8] != PKGSTORE_MAGIC {
        return Err(FsError::Corrupt);
    }
    let ver = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
    let count = u32::from_le_bytes(hdr[12..16].try_into().unwrap()) as usize;
    if ver != PKGSTORE_VERSION || count > PKGSTORE_MAX_ENTRIES {
        return Err(FsError::Corrupt);
    }
    let table_end = (PKGSTORE_HEADER_SIZE as u64)
        .checked_add((count as u64).saturating_mul(PKGSTORE_ENTRY_SIZE as u64))
        .ok_or(FsError::Corrupt)?;
    if table_end > sectors.saturating_mul(512) {
        return Err(FsError::Corrupt);
    }
    Ok(count)
}

fn read_pkgstore_entry(start_lba: u64, sectors: u64, idx: usize) -> Result<PkgStoreEntry, FsError> {
    let off = (PKGSTORE_HEADER_SIZE as u64) + (idx as u64) * (PKGSTORE_ENTRY_SIZE as u64);
    let mut raw = [0u8; PKGSTORE_ENTRY_SIZE];
    read_part_bytes(start_lba, sectors, off, &mut raw)?;
    let mut name = [0u8; PKGSTORE_NAME_LEN];
    name.copy_from_slice(&raw[0..PKGSTORE_NAME_LEN]);
    let offset = u64::from_le_bytes(raw[32..40].try_into().unwrap());
    let size = u64::from_le_bytes(raw[40..48].try_into().unwrap());
    let part_bytes = sectors.saturating_mul(512);
    let end = offset.checked_add(size).ok_or(FsError::Corrupt)?;
    if end > part_bytes {
        return Err(FsError::Corrupt);
    }
    Ok(PkgStoreEntry { name, offset, size })
}

fn ensure_pkgstore_shm(ready: &mut bool) -> bool {
    if *ready {
        return true;
    }
    if mem_create(fs::SHM_PAGES, fs::SLOT_PKGSTORE_SHM) != 0 {
        return false;
    }
    if mem_map(
        fs::SLOT_SELF,
        fs::SLOT_PKGSTORE_SHM,
        fs::PKGSTORE_SHM_VA,
        rights::READ | rights::WRITE,
    ) != 0
    {
        let _ = cap_drop(fs::SLOT_PKGSTORE_SHM);
        return false;
    }
    unsafe {
        ptr::write_bytes(fs::PKGSTORE_SHM_VA as *mut u8, 0, fs::SHM_BYTES as usize);
    }
    *ready = true;
    true
}

/// Scans every single byte of the partition in 64 KiB batches (16 blocks / 128 sectors).
/// Returns `Ok(true)` only when the entire partition is verifiably all zeros.
fn is_partition_blank_fast(start_lba: u64, total_blocks: u64) -> Result<bool, FsError> {
    if total_blocks < 32 || total_blocks as usize > cowfs_core::MAX_BLOCKS {
        return Ok(false);
    }
    let chunk_blocks = blk::SHM_PAGES;
    let mut off = 0u64;
    while off < total_blocks {
        let n_blocks = (total_blocks - off).min(chunk_blocks);
        let lba = start_lba + off * 8;
        let sectors = n_blocks * 8;
        let r = ipc_call(fs::SLOT_BLK_EP, blk::LABEL_BLK_READ, lba, sectors, 0, CAP_NONE, CAP_NONE)
            .map_err(|_| FsError::Io)?;
        if r.label != 0 {
            return Err(FsError::Io);
        }
        let words = ((n_blocks as usize) * BLOCK_SIZE) / 8;
        let slice = unsafe { core::slice::from_raw_parts(fs::BLK_SHM_VA as *const u64, words) };
        if slice.iter().any(|&w| w != 0) {
            return Ok(false);
        }
        off += n_blocks;
    }
    Ok(true)
}

fn map_err(err: FsError) -> u64 {
    match err {
        FsError::NotFound => fs::FS_ERR_NOT_FOUND,
        FsError::QuotaExceeded => fs::FS_ERR_QUOTA,
        FsError::InvalidPath => fs::FS_ERR_INVALID_PATH,
        FsError::NoSpace => fs::FS_ERR_NO_SPACE,
        FsError::NoSnapshot => fs::FS_ERR_NO_SNAPSHOT,
        FsError::Corrupt => fs::FS_ERR_CORRUPT,
        FsError::TableFull => fs::FS_ERR_FULL,
        FsError::Io | FsError::Unsupported => fs::FS_ERR_IO,
    }
}

fn read_shm_name(shm_va: u64, len: usize) -> Result<&'static str, u64> {
    if len == 0 || len > fs::MAX_NAME_LEN {
        return Err(fs::FS_ERR_INVALID_PATH);
    }
    let bytes = unsafe { core::slice::from_raw_parts((shm_va as *const u8).add(fs::NAME_OFF), len) };
    str::from_utf8(bytes).map_err(|_| fs::FS_ERR_INVALID_PATH)
}

fn cowfs_main(_arg0: u64) -> i64 {
    assert_eq!(
        mem_map(fs::SLOT_SELF, fs::SLOT_BLK_SHM, fs::BLK_SHM_VA, rights::READ | rights::WRITE),
        0
    );

    let mut raw_dev = BlkIpcDevice { part_start_lba: 0 };
    let (start_lba, sectors) = match gpt::find_cowfs_partition(&mut raw_dev) {
        Ok(p) => p,
        Err(e) => {
            uprintln!("[cowfs] ERROR: GPT cowfs partition lookup failed: {e:?}");
            return -1;
        }
    };
    let pkgstore_part = gpt::find_pkgstore_partition(&mut raw_dev).ok();
    if let Some((plba, psec)) = pkgstore_part {
        let pcount = read_pkgstore_count(plba, psec).unwrap_or(0);
        uprintln!("[cowfs] Found read-only pkgstore GPT LBA={plba} ({psec} sectors, {pcount} pkgs)");
    } else {
        uprintln!("[cowfs] No pkgstore partition found on disk");
    }

    let total_blocks = sectors / 8;
    let mut dev = BlkIpcDevice { part_start_lba: start_lba };

    let cowfs = unsafe { &mut *FS_STATE.0.get() };
    let data_buf = unsafe { &mut *DATA_BUF.0.get() };

    let mut mount_mode = fs::MOUNT_RW;
    let mut last_err = 0u64;

    match cowfs.mount_in_place(&mut dev) {
        Ok(()) => {
            let st = cowfs.stats();
            uprintln!(
                "[cowfs] Mounted GPT LBA={start_lba} ({} blocks, gen={}, vols={}, used_blks={}) [private per-vol SHM]",
                st.total_blocks,
                st.generation,
                st.volume_count,
                st.allocated_blocks
            );
        }
        Err(FsError::Io) => {
            mount_mode = fs::MOUNT_RO_IO;
            last_err = fs::FS_ERR_IO;
            uprintln!(
                "[cowfs] ERROR: mount failed (Io) on GPT LBA={start_lba}; refusing to format (read-only safe mode)"
            );
        }
        Err(e) => match is_partition_blank_fast(start_lba, total_blocks) {
            Ok(true) => {
                uprintln!(
                    "[cowfs] Partition is verifiably blank (all zero bytes); formatting fresh cowfs..."
                );
                match cowfs.format_in_place(&mut dev, total_blocks) {
                    Ok(()) => {
                        let st = cowfs.stats();
                        uprintln!(
                            "[cowfs] Mounted GPT LBA={start_lba} ({} blocks, gen={}, vols={}, used_blks={}) [private per-vol SHM]",
                            st.total_blocks,
                            st.generation,
                            st.volume_count,
                            st.allocated_blocks
                        );
                    }
                    Err(fe) => {
                        mount_mode = fs::MOUNT_RO_IO;
                        last_err = map_err(fe);
                        uprintln!(
                            "[cowfs] ERROR: blank-partition format failed ({fe:?}); entering read-only safe mode"
                        );
                    }
                }
            }
            Ok(false) => {
                mount_mode = fs::MOUNT_RO_CORRUPT;
                last_err = map_err(e);
                uprintln!(
                    "[cowfs] ERROR: mount failed ({e:?}) on non-blank partition; refusing to format (read-only safe mode)"
                );
            }
            Err(be) => {
                mount_mode = fs::MOUNT_RO_IO;
                last_err = map_err(be);
                uprintln!(
                    "[cowfs] ERROR: blank-check I/O failed ({be:?}); refusing to format (read-only safe mode)"
                );
            }
        },
    }

    let mut vol_shms = [const { VolShmSlot::empty(0) }; fs::MAX_OPEN_VOLS];
    for (i, s) in vol_shms.iter_mut().enumerate() {
        *s = VolShmSlot::empty(i);
    }
    let mut pkgstore_shm_ready = false;

    loop {
        let Ok(msg) = ipc_recv(fs::SLOT_ADMIN_EP, CAP_NONE) else {
            return -1;
        };

        // Read-only package area (`MyOS Packages`, GPT Partition 3).
        if msg.badge == fs::BADGE_PKGSTORE {
            match msg.label {
                fs::LABEL_PKGSTORE_GET_SHM => {
                    if !ensure_pkgstore_shm(&mut pkgstore_shm_ready) {
                        let _ = ipc_reply(fs::FS_ERR_IO, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    let _ = cap_drop(fs::SLOT_VOL_DERIVE_TMP);
                    if cap_derive(
                        fs::SLOT_PKGSTORE_SHM,
                        rights::READ | rights::MAP | rights::GRANT,
                        0,
                        fs::SLOT_VOL_DERIVE_TMP,
                    ) == 0
                    {
                        let _ = ipc_reply(fs::FS_OK, fs::SHM_BYTES, 0, 0, fs::SLOT_VOL_DERIVE_TMP);
                        let _ = cap_drop(fs::SLOT_VOL_DERIVE_TMP);
                    } else {
                        let _ = ipc_reply(fs::FS_ERR_IO, 0, 0, 0, CAP_NONE);
                    }
                }
                fs::LABEL_PKGSTORE_LIST => {
                    let Some((plba, psec)) = pkgstore_part else {
                        let _ = ipc_reply(fs::FS_OK, 0, 0, 0, CAP_NONE);
                        continue;
                    };
                    if !ensure_pkgstore_shm(&mut pkgstore_shm_ready) {
                        let _ = ipc_reply(fs::FS_ERR_IO, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    let count = match read_pkgstore_count(plba, psec) {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE);
                            continue;
                        }
                    };
                    let max_fit = (fs::SHM_BYTES as usize) / fs::PKGSTORE_LIST_ENTRY_SIZE;
                    let emit = count.min(max_fit);
                    let shm = fs::PKGSTORE_SHM_VA as *mut u8;
                    unsafe {
                        ptr::write_bytes(shm, 0, emit * fs::PKGSTORE_LIST_ENTRY_SIZE);
                    }
                    let mut failed = false;
                    for i in 0..emit {
                        match read_pkgstore_entry(plba, psec, i) {
                            Ok(entry) => unsafe {
                                let dst = shm.add(i * fs::PKGSTORE_LIST_ENTRY_SIZE);
                                ptr::copy_nonoverlapping(entry.name.as_ptr(), dst, PKGSTORE_NAME_LEN);
                                ptr::copy_nonoverlapping(entry.size.to_le_bytes().as_ptr(), dst.add(32), 8);
                            },
                            Err(e) => {
                                let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE);
                                failed = true;
                                break;
                            }
                        }
                    }
                    if !failed {
                        let _ = ipc_reply(fs::FS_OK, emit as u64, 0, 0, CAP_NONE);
                    }
                }
                fs::LABEL_PKGSTORE_READ => {
                    let Some((plba, psec)) = pkgstore_part else {
                        let _ = ipc_reply(fs::FS_ERR_NOT_FOUND, 0, 0, 0, CAP_NONE);
                        continue;
                    };
                    if !ensure_pkgstore_shm(&mut pkgstore_shm_ready) {
                        let _ = ipc_reply(fs::FS_ERR_IO, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    let count = match read_pkgstore_count(plba, psec) {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE);
                            continue;
                        }
                    };
                    let idx = msg.w0 as usize;
                    if idx >= count {
                        let _ = ipc_reply(fs::FS_ERR_NOT_FOUND, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    let entry = match read_pkgstore_entry(plba, psec, idx) {
                        Ok(e) => e,
                        Err(e) => {
                            let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE);
                            continue;
                        }
                    };
                    let off = msg.w1;
                    if off > entry.size {
                        let _ = ipc_reply(fs::FS_ERR_INVALID_PATH, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    let avail = entry.size - off;
                    let req = msg.w2.min(fs::SHM_BYTES).min(avail) as usize;
                    if req > 0 {
                        let dst = unsafe {
                            core::slice::from_raw_parts_mut(fs::PKGSTORE_SHM_VA as *mut u8, req)
                        };
                        if let Err(e) = read_part_bytes(plba, psec, entry.offset + off, dst) {
                            let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE);
                            continue;
                        }
                    }
                    let _ = ipc_reply(fs::FS_OK, req as u64, entry.size, 0, CAP_NONE);
                }
                _ => {
                    let _ = ipc_reply(fs::FS_ERR_INVALID_PATH, 0, 0, 0, CAP_NONE);
                }
            }
            continue;
        }

        if msg.badge == 0 {
            if msg.label == fs::LABEL_MOUNT_STATUS {
                let _ = ipc_reply(fs::FS_OK, mount_mode, last_err, 0, CAP_NONE);
                continue;
            }
            if msg.label == fs::LABEL_FORMAT_EXPLICIT {
                if msg.w0 != fs::FORMAT_CONFIRM_MAGIC {
                    let _ = ipc_reply(fs::FS_ERR_INVALID_PATH, 0, 0, 0, CAP_NONE);
                    continue;
                }
                uprintln!("[cowfs] Explicit user format requested; formatting partition...");
                for s in vol_shms.iter_mut() {
                    release_vol_shm_slot(s);
                }
                match cowfs.format_in_place(&mut dev, total_blocks) {
                    Ok(()) => {
                        mount_mode = fs::MOUNT_RW;
                        last_err = 0;
                        let st = cowfs.stats();
                        let _ = ipc_reply(fs::FS_OK, st.total_blocks, st.generation, 0, CAP_NONE);
                    }
                    Err(e) => {
                        last_err = map_err(e);
                        let _ = ipc_reply(last_err, 0, 0, 0, CAP_NONE);
                    }
                }
                continue;
            }
            if msg.label == fs::LABEL_SHUTDOWN {
                if mount_mode == fs::MOUNT_RW {
                    let _ = dev.flush();
                }
                let _ = ipc_reply(fs::FS_OK, 0, 0, 0, CAP_NONE);
                return 0;
            }
            if mount_mode != fs::MOUNT_RW {
                let _ = ipc_reply(fs::FS_ERR_READ_ONLY, mount_mode, last_err, 0, CAP_NONE);
                continue;
            }

            match msg.label {
                fs::LABEL_CREATE_VOL => match cowfs.create_volume(&mut dev, msg.w0) {
                    Ok(vid) => { let _ = ipc_reply(fs::FS_OK, vid, 0, 0, CAP_NONE); }
                    Err(e) => { let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE); }
                },
                fs::LABEL_OPEN_VOL => match cowfs.open_volume_token(msg.w0) {
                    Ok(token) => {
                        if ensure_vol_shm(&mut vol_shms, token, msg.w0).is_none() {
                            let _ = ipc_reply(fs::FS_ERR_FULL, 0, 0, 0, CAP_NONE);
                            continue;
                        }
                        let _ = cap_drop(fs::SLOT_VOL_DERIVE_TMP);
                        let rc = cap_derive(
                            fs::SLOT_VOL_EP,
                            rights::SEND | rights::DERIVE | rights::GRANT,
                            token,
                            fs::SLOT_VOL_DERIVE_TMP,
                        );
                        if rc == 0 {
                            let rep = ipc_reply(fs::FS_OK, msg.w0, 0, 0, fs::SLOT_VOL_DERIVE_TMP);
                            let _ = cap_drop(fs::SLOT_VOL_DERIVE_TMP);
                            if rep < 0 {
                                uprintln!("[cowfs] ERROR: open_volume cap transfer failed rc={rep}");
                                let _ = ipc_reply(fs::FS_ERR_IO, 0, 0, 0, CAP_NONE);
                            }
                        } else {
                            let _ = ipc_reply(fs::FS_ERR_IO, 0, 0, 0, CAP_NONE);
                        }
                    }
                    Err(e) => { let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE); }
                },
                fs::LABEL_DELETE_VOL => {
                    for s in vol_shms.iter_mut() {
                        if s.active && s.vol_id == msg.w0 {
                            release_vol_shm_slot(s);
                        }
                    }
                    match cowfs.delete_volume(&mut dev, msg.w0) {
                        Ok(()) => { let _ = ipc_reply(fs::FS_OK, 0, 0, 0, CAP_NONE); }
                        Err(e) => { let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE); }
                    }
                }
                fs::LABEL_SCAN_STATS => {
                    let s = cowfs.stats();
                    let packed = (s.volume_count & 0xFFFF_FFFF) | (s.total_blocks << 32);
                    let _ = ipc_reply(fs::FS_OK, s.allocated_blocks, s.hash_entries, packed, CAP_NONE);
                }
                _ => { let _ = ipc_reply(fs::FS_ERR_INVALID_PATH, 0, 0, 0, CAP_NONE); }
            }
        } else {
            let token = msg.badge;
            if msg.label == fs::LABEL_VOL_CLOSE {
                for s in vol_shms.iter_mut() {
                    if s.active && s.token == token {
                        release_vol_shm_slot(s);
                    }
                }
                let _ = ipc_reply(fs::FS_OK, 0, 0, 0, CAP_NONE);
                continue;
            }
            if mount_mode != fs::MOUNT_RW {
                let _ = ipc_reply(fs::FS_ERR_READ_ONLY, 0, 0, 0, CAP_NONE);
                continue;
            }
            if msg.label == fs::LABEL_VOL_GET_SHM {
                let Some(s) = vol_shms.iter().find(|s| s.active && s.token == token) else {
                    let _ = ipc_reply(fs::FS_ERR_NOT_FOUND, 0, 0, 0, CAP_NONE);
                    continue;
                };
                let _ = ipc_reply(fs::FS_OK, fs::SHM_BYTES, 0, 0, s.shm_cap_slot);
                continue;
            }

            let Some(shm_va) = vol_shms.iter().find(|s| s.active && s.token == token).map(|s| s.va) else {
                let _ = ipc_reply(fs::FS_ERR_NOT_FOUND, 0, 0, 0, CAP_NONE);
                continue;
            };

            match msg.label {
                fs::LABEL_VOL_WRITE => {
                    let name = match read_shm_name(shm_va, msg.w0 as usize) {
                        Ok(n) => n,
                        Err(e) => { let _ = ipc_reply(e, 0, 0, 0, CAP_NONE); continue; }
                    };
                    let data_len = msg.w1 as usize;
                    if data_len > fs::MAX_DATA_LEN {
                        let _ = ipc_reply(fs::FS_ERR_QUOTA, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    if data_len > 0 {
                        unsafe {
                            ptr::copy_nonoverlapping(
                                (shm_va as *const u8).add(fs::DATA_OFF),
                                data_buf.as_mut_ptr(),
                                data_len,
                            );
                        }
                    }
                    let rc = match cowfs.write_file(&mut dev, token, name, &data_buf[..data_len]) {
                        Ok(()) => fs::FS_OK,
                        Err(e) => map_err(e),
                    };
                    let _ = ipc_reply(rc, 0, 0, 0, CAP_NONE);
                }
                fs::LABEL_VOL_READ => {
                    let name = match read_shm_name(shm_va, msg.w0 as usize) {
                        Ok(n) => n,
                        Err(e) => { let _ = ipc_reply(e, 0, 0, 0, CAP_NONE); continue; }
                    };
                    let max_len = (msg.w1 as usize).min(fs::MAX_DATA_LEN);
                    match cowfs.read_file(&mut dev, token, name, &mut data_buf[..max_len]) {
                        Ok(got) => {
                            if got > 0 {
                                unsafe {
                                    ptr::copy_nonoverlapping(
                                        data_buf.as_ptr(),
                                        (shm_va as *mut u8).add(fs::DATA_OFF),
                                        got,
                                    );
                                }
                            }
                            let _ = ipc_reply(fs::FS_OK, got as u64, 0, 0, CAP_NONE);
                        }
                        Err(e) => { let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE); }
                    }
                }
                fs::LABEL_VOL_WRITE_AT => {
                    let name_len = (msg.w0 & 0xFFFF_FFFF) as usize;
                    let truncate_after = ((msg.w0 >> 32) & fs::WRITE_FLAG_TRUNCATE) != 0;
                    let name = match read_shm_name(shm_va, name_len) {
                        Ok(n) => n,
                        Err(e) => { let _ = ipc_reply(e, 0, 0, 0, CAP_NONE); continue; }
                    };
                    let data_len = msg.w1 as usize;
                    let offset = msg.w2;
                    if data_len > fs::MAX_DATA_LEN {
                        let _ = ipc_reply(fs::FS_ERR_QUOTA, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    if data_len > 0 {
                        unsafe {
                            ptr::copy_nonoverlapping(
                                (shm_va as *const u8).add(fs::DATA_OFF),
                                data_buf.as_mut_ptr(),
                                data_len,
                            );
                        }
                    }
                    match cowfs.write_file_at(
                        &mut dev,
                        token,
                        name,
                        offset,
                        &data_buf[..data_len],
                        truncate_after,
                    ) {
                        Ok(new_size) => { let _ = ipc_reply(fs::FS_OK, new_size, 0, 0, CAP_NONE); }
                        Err(e) => { let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE); }
                    }
                }
                fs::LABEL_VOL_READ_AT => {
                    let name_len = (msg.w0 & 0xFFFF_FFFF) as usize;
                    let name = match read_shm_name(shm_va, name_len) {
                        Ok(n) => n,
                        Err(e) => { let _ = ipc_reply(e, 0, 0, 0, CAP_NONE); continue; }
                    };
                    let max_len = (msg.w1 as usize).min(fs::MAX_DATA_LEN);
                    let offset = msg.w2;
                    match cowfs.read_file_at(&mut dev, token, name, offset, &mut data_buf[..max_len])
                    {
                        Ok((got, total_size)) => {
                            if got > 0 {
                                unsafe {
                                    ptr::copy_nonoverlapping(
                                        data_buf.as_ptr(),
                                        (shm_va as *mut u8).add(fs::DATA_OFF),
                                        got,
                                    );
                                }
                            }
                            let _ = ipc_reply(fs::FS_OK, got as u64, total_size, 0, CAP_NONE);
                        }
                        Err(e) => { let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE); }
                    }
                }
                fs::LABEL_VOL_FILE_SIZE => {
                    let name_len = (msg.w0 & 0xFFFF_FFFF) as usize;
                    let name = match read_shm_name(shm_va, name_len) {
                        Ok(n) => n,
                        Err(e) => { let _ = ipc_reply(e, 0, 0, 0, CAP_NONE); continue; }
                    };
                    match cowfs.file_size(&mut dev, token, name) {
                        Ok(size) => { let _ = ipc_reply(fs::FS_OK, size, 0, 0, CAP_NONE); }
                        Err(e) => { let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE); }
                    }
                }
                fs::LABEL_VOL_DELETE_FILE => {
                    let name = match read_shm_name(shm_va, msg.w0 as usize) {
                        Ok(n) => n,
                        Err(e) => { let _ = ipc_reply(e, 0, 0, 0, CAP_NONE); continue; }
                    };
                    let rc = match cowfs.delete_file(&mut dev, token, name) {
                        Ok(()) => fs::FS_OK,
                        Err(e) => map_err(e),
                    };
                    let _ = ipc_reply(rc, 0, 0, 0, CAP_NONE);
                }
                fs::LABEL_VOL_SNAPSHOT => {
                    let rc = match cowfs.snapshot(&mut dev, token) {
                        Ok(()) => fs::FS_OK,
                        Err(e) => map_err(e),
                    };
                    let _ = ipc_reply(rc, 0, 0, 0, CAP_NONE);
                }
                fs::LABEL_VOL_ROLLBACK => {
                    let rc = match cowfs.rollback(&mut dev, token) {
                        Ok(()) => fs::FS_OK,
                        Err(e) => map_err(e),
                    };
                    let _ = ipc_reply(rc, 0, 0, 0, CAP_NONE);
                }
                fs::LABEL_VOL_USAGE => match cowfs.volume_usage(&mut dev, token) {
                    Ok(u) => {
                        let _ = ipc_reply(fs::FS_OK, u.used_bytes, u.quota_bytes, u64::from(u.file_count), CAP_NONE);
                    }
                    Err(e) => { let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE); }
                },
                _ => { let _ = ipc_reply(fs::FS_ERR_INVALID_PATH, 0, 0, 0, CAP_NONE); }
            }
        }
    }
}

user_entry!(cowfs_main);
