// fslib/src/lib.rs
#![no_std]

//! Tiny native client library for `cowfs` admin and per-volume capability endpoints.
//! Supports arbitrary-length chunked/offset reads and writes beyond the 64 KiB SHM buffer.

use myos_abi::fs;
use userlib::{CAP_NONE, ipc_call, mem_map, rights};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FsStatsMsg {
    pub allocated_blocks: u64,
    pub hash_entries: u64,
    pub volume_count: u64,
    pub total_blocks: u64,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct VolUsageMsg {
    pub used_bytes: u64,
    pub quota_bytes: u64,
    pub file_count: u64,
}

pub fn create_volume(admin_ep: u32, quota_bytes: u64) -> Result<u64, u64> {
    let r = ipc_call(admin_ep, fs::LABEL_CREATE_VOL, quota_bytes, 0, 0, CAP_NONE, CAP_NONE)
        .map_err(|_| fs::FS_ERR_IO)?;
    if r.label == fs::FS_OK {
        Ok(r.w0)
    } else {
        Err(r.label)
    }
}

pub fn open_volume(admin_ep: u32, vol_id: u64, dst_cap_slot: u32) -> Result<(), u64> {
    let r = ipc_call(admin_ep, fs::LABEL_OPEN_VOL, vol_id, 0, 0, CAP_NONE, dst_cap_slot)
        .map_err(|_| fs::FS_ERR_IO)?;
    if r.label == fs::FS_OK && r.cap_transferred {
        Ok(())
    } else if r.label == fs::FS_OK {
        Err(fs::FS_ERR_IO)
    } else {
        Err(r.label)
    }
}

/// Fetches the private per-volume SHM buffer owned strictly by `vol_ep` and maps it RW at `shm_va`.
pub fn bind_volume_shm(vol_ep: u32, dst_shm_slot: u32, shm_va: u64) -> Result<(), u64> {
    let r = ipc_call(vol_ep, fs::LABEL_VOL_GET_SHM, 0, 0, 0, CAP_NONE, dst_shm_slot)
        .map_err(|_| fs::FS_ERR_IO)?;
    if r.label != fs::FS_OK || !r.cap_transferred {
        return Err(if r.label == fs::FS_OK { fs::FS_ERR_IO } else { r.label });
    }
    if mem_map(0, dst_shm_slot, shm_va, rights::READ | rights::WRITE) != 0 {
        return Err(fs::FS_ERR_IO);
    }
    Ok(())
}

/// Tells `cowfs` to zero, unmap, and release the private SHM buffer bound to `vol_ep`.
pub fn close_volume(vol_ep: u32) -> Result<(), u64> {
    let r = ipc_call(vol_ep, fs::LABEL_VOL_CLOSE, 0, 0, 0, CAP_NONE, CAP_NONE)
        .map_err(|_| fs::FS_ERR_IO)?;
    if r.label == fs::FS_OK { Ok(()) } else { Err(r.label) }
}

pub fn delete_volume(admin_ep: u32, vol_id: u64) -> Result<(), u64> {
    let r = ipc_call(admin_ep, fs::LABEL_DELETE_VOL, vol_id, 0, 0, CAP_NONE, CAP_NONE)
        .map_err(|_| fs::FS_ERR_IO)?;
    if r.label == fs::FS_OK { Ok(()) } else { Err(r.label) }
}

pub fn scan_stats(admin_ep: u32) -> Result<FsStatsMsg, u64> {
    let r = ipc_call(admin_ep, fs::LABEL_SCAN_STATS, 0, 0, 0, CAP_NONE, CAP_NONE)
        .map_err(|_| fs::FS_ERR_IO)?;
    if r.label == fs::FS_OK {
        Ok(FsStatsMsg {
            allocated_blocks: r.w0,
            hash_entries: r.w1,
            volume_count: r.w2 & 0xFFFF_FFFF,
            total_blocks: r.w2 >> 32,
        })
    } else {
        Err(r.label)
    }
}

/// Queries the byte size of `name` inside the volume bound to `vol_ep`.
pub fn file_size(vol_ep: u32, shm_va: u64, name: &str) -> Result<u64, u64> {
    if name.is_empty() || name.len() > fs::MAX_NAME_LEN {
        return Err(fs::FS_ERR_INVALID_PATH);
    }
    unsafe {
        core::ptr::copy_nonoverlapping(
            name.as_ptr(),
            (shm_va as *mut u8).add(fs::NAME_OFF),
            name.len(),
        );
    }
    let r = ipc_call(
        vol_ep,
        fs::LABEL_VOL_FILE_SIZE,
        name.len() as u64,
        0,
        0,
        CAP_NONE,
        CAP_NONE,
    )
    .map_err(|_| fs::FS_ERR_IO)?;
    if r.label == fs::FS_OK {
        Ok(r.w0)
    } else {
        Err(r.label)
    }
}

/// Writes `data` at `offset`, transparently chunking across `fs::MAX_DATA_LEN` IPC transfers.
/// When `truncate_after` is `true`, the final file size becomes `offset + data.len()`.
pub fn write_file_at(
    vol_ep: u32,
    shm_va: u64,
    name: &str,
    offset: u64,
    data: &[u8],
    truncate_after: bool,
) -> Result<u64, u64> {
    if name.is_empty() || name.len() > fs::MAX_NAME_LEN {
        return Err(fs::FS_ERR_INVALID_PATH);
    }
    let mut written = 0usize;
    let mut final_size;
    loop {
        let rem = data.len() - written;
        let chunk_len = rem.min(fs::MAX_DATA_LEN);
        let is_last = written + chunk_len == data.len();
        let flags = if truncate_after && is_last {
            fs::WRITE_FLAG_TRUNCATE
        } else {
            0
        };
        let cur_off = offset.checked_add(written as u64).ok_or(fs::FS_ERR_QUOTA)?;
        unsafe {
            let base = shm_va as *mut u8;
            core::ptr::copy_nonoverlapping(name.as_ptr(), base.add(fs::NAME_OFF), name.len());
            if chunk_len > 0 {
                core::ptr::copy_nonoverlapping(
                    data.as_ptr().add(written),
                    base.add(fs::DATA_OFF),
                    chunk_len,
                );
            }
        }
        let r = ipc_call(
            vol_ep,
            fs::LABEL_VOL_WRITE_AT,
            (name.len() as u64) | (flags << 32),
            chunk_len as u64,
            cur_off,
            CAP_NONE,
            CAP_NONE,
        )
        .map_err(|_| fs::FS_ERR_IO)?;
        if r.label != fs::FS_OK {
            return Err(r.label);
        }
        final_size = r.w0;
        written += chunk_len;
        if is_last {
            break;
        }
    }
    Ok(final_size)
}

/// Replaces `name` with `data`, transparently chunking files larger than `fs::MAX_DATA_LEN`.
pub fn write_file(vol_ep: u32, shm_va: u64, name: &str, data: &[u8]) -> Result<(), u64> {
    write_file_at(vol_ep, shm_va, name, 0, data, true).map(|_| ())
}

/// Reads up to `out.len()` bytes starting at `offset`, transparently chunking across
/// `fs::MAX_DATA_LEN` IPC transfers. Returns `(bytes_read, total_file_size)`.
pub fn read_file_at(
    vol_ep: u32,
    shm_va: u64,
    name: &str,
    offset: u64,
    out: &mut [u8],
) -> Result<(usize, u64), u64> {
    if name.is_empty() || name.len() > fs::MAX_NAME_LEN {
        return Err(fs::FS_ERR_INVALID_PATH);
    }
    let mut total_read = 0usize;
    let mut total_size;
    loop {
        let rem = out.len() - total_read;
        let max_len = rem.min(fs::MAX_DATA_LEN);
        let cur_off = offset.checked_add(total_read as u64).ok_or(fs::FS_ERR_INVALID_PATH)?;
        unsafe {
            core::ptr::copy_nonoverlapping(
                name.as_ptr(),
                (shm_va as *mut u8).add(fs::NAME_OFF),
                name.len(),
            );
        }
        let r = ipc_call(
            vol_ep,
            fs::LABEL_VOL_READ_AT,
            name.len() as u64,
            max_len as u64,
            cur_off,
            CAP_NONE,
            CAP_NONE,
        )
        .map_err(|_| fs::FS_ERR_IO)?;
        if r.label != fs::FS_OK {
            return Err(r.label);
        }
        let got = (r.w0 as usize).min(max_len);
        total_size = r.w1;
        if got > 0 {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    (shm_va as *const u8).add(fs::DATA_OFF),
                    out.as_mut_ptr().add(total_read),
                    got,
                );
            }
            total_read += got;
        }
        if got == 0
            || total_read >= out.len()
            || offset.saturating_add(total_read as u64) >= total_size
        {
            break;
        }
    }
    Ok((total_read, total_size))
}

/// Reads `name` from offset 0 into `out`, transparently chunking files larger than `fs::MAX_DATA_LEN`.
pub fn read_file(vol_ep: u32, shm_va: u64, name: &str, out: &mut [u8]) -> Result<usize, u64> {
    read_file_at(vol_ep, shm_va, name, 0, out).map(|(n, _)| n)
}

pub fn snapshot(vol_ep: u32) -> Result<(), u64> {
    let r = ipc_call(vol_ep, fs::LABEL_VOL_SNAPSHOT, 0, 0, 0, CAP_NONE, CAP_NONE)
        .map_err(|_| fs::FS_ERR_IO)?;
    if r.label == fs::FS_OK { Ok(()) } else { Err(r.label) }
}

pub fn rollback(vol_ep: u32) -> Result<(), u64> {
    let r = ipc_call(vol_ep, fs::LABEL_VOL_ROLLBACK, 0, 0, 0, CAP_NONE, CAP_NONE)
        .map_err(|_| fs::FS_ERR_IO)?;
    if r.label == fs::FS_OK { Ok(()) } else { Err(r.label) }
}

pub fn usage(vol_ep: u32) -> Result<VolUsageMsg, u64> {
    let r = ipc_call(vol_ep, fs::LABEL_VOL_USAGE, 0, 0, 0, CAP_NONE, CAP_NONE)
        .map_err(|_| fs::FS_ERR_IO)?;
    if r.label == fs::FS_OK {
        Ok(VolUsageMsg {
            used_bytes: r.w0,
            quota_bytes: r.w1,
            file_count: r.w2,
        })
    } else {
        Err(r.label)
    }
}
