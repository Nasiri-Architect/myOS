// user/cowfs/src/main.rs
#![no_std]
#![no_main]

//! User-space `cowfs` filesystem service exposing admin and badged per-volume endpoints.

mod gpt;

use core::cell::UnsafeCell;
use core::ptr;
use core::str;

use cowfs_core::{BLOCK_SIZE, BlockDevice, CowFs, FsError};
use userlib::{
    CAP_NONE, blk, cap_derive, cap_drop, fs, ipc_call, ipc_recv, ipc_reply, mem_map, rights,
    uprintln, user_entry,
};

struct FsCell(UnsafeCell<CowFs>);
// SAFETY: `cowfs` is a strictly single-threaded event-loop service.
unsafe impl Sync for FsCell {}

struct FsDataCell(UnsafeCell<[u8; fs::MAX_DATA_LEN]>);
// SAFETY: `cowfs` is a strictly single-threaded event-loop service.
unsafe impl Sync for FsDataCell {}

static FS_STATE: FsCell = FsCell(UnsafeCell::new(CowFs::empty()));
static DATA_BUF: FsDataCell = FsDataCell(UnsafeCell::new([0u8; fs::MAX_DATA_LEN]));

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
        // SAFETY: `BLK_SHM_VA` maps the shared buffer read/write with `virtio-blk`.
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
        if r.label == 0 {
            Ok(())
        } else {
            Err(FsError::Io)
        }
    }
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

fn read_shm_name(len: usize) -> Result<&'static str, u64> {
    if len == 0 || len > fs::MAX_NAME_LEN {
        return Err(fs::FS_ERR_INVALID_PATH);
    }
    // SAFETY: `FS_SHM_VA` is mapped RW; name slice is consumed before the next IPC reply.
    let bytes = unsafe {
        core::slice::from_raw_parts((fs::FS_SHM_VA as *const u8).add(fs::NAME_OFF), len)
    };
    str::from_utf8(bytes).map_err(|_| fs::FS_ERR_INVALID_PATH)
}

fn cowfs_main(_arg0: u64) -> i64 {
    assert_eq!(
        mem_map(fs::SLOT_SELF, fs::SLOT_BLK_SHM, fs::BLK_SHM_VA, rights::READ | rights::WRITE),
        0
    );
    assert_eq!(
        mem_map(fs::SLOT_SELF, fs::SLOT_FS_SHM, fs::FS_SHM_VA, rights::READ | rights::WRITE),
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
    let mut dev = BlkIpcDevice {
        part_start_lba: start_lba,
    };

    // SAFETY: Single-threaded ownership of `FS_STATE` and `DATA_BUF`.
    let cowfs = unsafe { &mut *FS_STATE.0.get() };
    let data_buf = unsafe { &mut *DATA_BUF.0.get() };

    if let Err(e) = cowfs.mount_in_place(&mut dev) {
        uprintln!("[cowfs] Mount failed ({e:?}); formatting partition...");
        if let Err(fe) = cowfs.format_in_place(&mut dev, sectors / 8) {
            uprintln!("[cowfs] ERROR: format failed: {fe:?}");
            return -1;
        }
    }
    let st = cowfs.stats();
    uprintln!(
        "[cowfs] Mounted GPT LBA={start_lba} ({} blocks, gen={}, vols={}, used_blks={})",
        st.total_blocks,
        st.generation,
        st.volume_count,
        st.allocated_blocks
    );

    loop {
        let Ok(msg) = ipc_recv(fs::SLOT_ADMIN_EP, CAP_NONE) else {
            return -1;
        };

        if msg.badge == 0 {
            match msg.label {
                fs::LABEL_CREATE_VOL => match cowfs.create_volume(&mut dev, msg.w0) {
                    Ok(vid) => {
                        let _ = ipc_reply(fs::FS_OK, vid, 0, 0, CAP_NONE);
                    }
                    Err(e) => {
                        let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE);
                    }
                },
                fs::LABEL_OPEN_VOL => match cowfs.open_volume_token(msg.w0) {
                    Ok(token) => {
                        let _ = cap_drop(fs::SLOT_VOL_DERIVE_TMP);
                        // Include `rights::GRANT` so `ipc_reply` is permitted to transfer this
                        // badged capability; once badged, the kernel prevents changing its token.
                        let rc = cap_derive(
                            fs::SLOT_VOL_EP,
                            rights::SEND | rights::DERIVE | rights::GRANT,
                            token,
                            fs::SLOT_VOL_DERIVE_TMP,
                        );
                        if rc == 0 {
                            let rep = ipc_reply(fs::FS_OK, msg.w0, 0, 0, fs::SLOT_VOL_DERIVE_TMP);
                            if rep < 0 {
                                uprintln!("[cowfs] ERROR: open_volume cap transfer failed rc={rep}");
                                let _ = ipc_reply(fs::FS_ERR_IO, 0, 0, 0, CAP_NONE);
                            }
                        } else {
                            uprintln!("[cowfs] ERROR: cap_derive failed rc={rc}");
                            let _ = ipc_reply(fs::FS_ERR_IO, 0, 0, 0, CAP_NONE);
                        }
                    }
                    Err(e) => {
                        let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE);
                    }
                },
                fs::LABEL_DELETE_VOL => match cowfs.delete_volume(&mut dev, msg.w0) {
                    Ok(()) => {
                        let _ = ipc_reply(fs::FS_OK, 0, 0, 0, CAP_NONE);
                    }
                    Err(e) => {
                        let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE);
                    }
                },
                fs::LABEL_SCAN_STATS => {
                    let s = cowfs.stats();
                    let packed = (s.volume_count & 0xFFFF_FFFF) | (s.total_blocks << 32);
                    let _ =
                        ipc_reply(fs::FS_OK, s.allocated_blocks, s.hash_entries, packed, CAP_NONE);
                }
                fs::LABEL_SHUTDOWN => {
                    let _ = dev.flush();
                    let _ = ipc_reply(fs::FS_OK, 0, 0, 0, CAP_NONE);
                    return 0;
                }
                _ => {
                    let _ = ipc_reply(fs::FS_ERR_INVALID_PATH, 0, 0, 0, CAP_NONE);
                }
            }
        } else {
            let token = msg.badge;
            match msg.label {
                fs::LABEL_VOL_WRITE => {
                    let name = match read_shm_name(msg.w0 as usize) {
                        Ok(n) => n,
                        Err(e) => {
                            let _ = ipc_reply(e, 0, 0, 0, CAP_NONE);
                            continue;
                        }
                    };
                    let data_len = msg.w1 as usize;
                    if data_len > fs::MAX_DATA_LEN {
                        let _ = ipc_reply(fs::FS_ERR_QUOTA, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    unsafe {
                        ptr::copy_nonoverlapping(
                            (fs::FS_SHM_VA as *const u8).add(fs::DATA_OFF),
                            data_buf.as_mut_ptr(),
                            data_len,
                        );
                    }
                    let rc = match cowfs.write_file(&mut dev, token, name, &data_buf[..data_len]) {
                        Ok(()) => fs::FS_OK,
                        Err(e) => map_err(e),
                    };
                    let _ = ipc_reply(rc, 0, 0, 0, CAP_NONE);
                }
                fs::LABEL_VOL_READ => {
                    let name = match read_shm_name(msg.w0 as usize) {
                        Ok(n) => n,
                        Err(e) => {
                            let _ = ipc_reply(e, 0, 0, 0, CAP_NONE);
                            continue;
                        }
                    };
                    let max_len = (msg.w1 as usize).min(fs::MAX_DATA_LEN);
                    match cowfs.read_file(&mut dev, token, name, &mut data_buf[..max_len]) {
                        Ok(got) => {
                            unsafe {
                                ptr::copy_nonoverlapping(
                                    data_buf.as_ptr(),
                                    (fs::FS_SHM_VA as *mut u8).add(fs::DATA_OFF),
                                    got,
                                );
                            }
                            let _ = ipc_reply(fs::FS_OK, got as u64, 0, 0, CAP_NONE);
                        }
                        Err(e) => {
                            let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE);
                        }
                    }
                }
                fs::LABEL_VOL_DELETE_FILE => {
                    let name = match read_shm_name(msg.w0 as usize) {
                        Ok(n) => n,
                        Err(e) => {
                            let _ = ipc_reply(e, 0, 0, 0, CAP_NONE);
                            continue;
                        }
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
                        let _ = ipc_reply(
                            fs::FS_OK,
                            u.used_bytes,
                            u.quota_bytes,
                            u64::from(u.file_count),
                            CAP_NONE,
                        );
                    }
                    Err(e) => {
                        let _ = ipc_reply(map_err(e), 0, 0, 0, CAP_NONE);
                    }
                },
                _ => {
                    let _ = ipc_reply(fs::FS_ERR_INVALID_PATH, 0, 0, 0, CAP_NONE);
                }
            }
        }
    }
}

user_entry!(cowfs_main);
