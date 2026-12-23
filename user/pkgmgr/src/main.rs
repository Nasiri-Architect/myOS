// user/pkgmgr/src/main.rs
#![no_std]
#![no_main]

//! Immutable system package manager service using private per-volume SHM buffers.

extern crate alloc;

use fslib::{
    bind_volume_shm, close_volume, create_volume, delete_volume, open_volume, read_file,
    scan_stats, write_file,
};
use myos_abi::{fs, pkgmgr};
use pkg_format::{PKG_HEADER_SIZE, verify_and_parse};
use userlib::{
    CAP_NONE, UserHeap, cap_drop, ipc_recv, ipc_reply, mem_create, mem_map, mem_unmap, rights,
    uprintln, user_entry,
};

#[global_allocator]
static HEAP: UserHeap = UserHeap::uninit();

const HEAP_VA: u64 = 0x0000_0000_7000_0000;
const HEAP_PAGES: u64 = 1024;
const PKG_STRIDE: u64 = 0x0000_0000_0010_0000;
const REG_FILE: &str = "registry.bin";
const REG_RECORD_SIZE: usize = 24;

#[derive(Copy, Clone, Default)]
struct AppRecord {
    installed: bool,
    vol_id: u64,
    granted_mask: u32,
    declared_mask: u32,
}

fn encode_registry(records: &[AppRecord; pkgmgr::PKG_COUNT]) -> [u8; REG_RECORD_SIZE * pkgmgr::PKG_COUNT] {
    let mut out = [0u8; REG_RECORD_SIZE * pkgmgr::PKG_COUNT];
    for (i, r) in records.iter().enumerate() {
        let o = i * REG_RECORD_SIZE;
        out[o] = u8::from(r.installed);
        out[o + 8..o + 16].copy_from_slice(&r.vol_id.to_le_bytes());
        out[o + 16..o + 20].copy_from_slice(&r.granted_mask.to_le_bytes());
        out[o + 20..o + 24].copy_from_slice(&r.declared_mask.to_le_bytes());
    }
    out
}

fn decode_registry(buf: &[u8]) -> [AppRecord; pkgmgr::PKG_COUNT] {
    let mut out = [AppRecord::default(); pkgmgr::PKG_COUNT];
    if buf.len() < REG_RECORD_SIZE * pkgmgr::PKG_COUNT {
        return out;
    }
    for (i, r) in out.iter_mut().enumerate() {
        let o = i * REG_RECORD_SIZE;
        r.installed = buf[o] != 0;
        r.vol_id = u64::from_le_bytes(buf[o + 8..o + 16].try_into().unwrap());
        r.granted_mask = u32::from_le_bytes(buf[o + 16..o + 20].try_into().unwrap());
        r.declared_mask = u32::from_le_bytes(buf[o + 20..o + 24].try_into().unwrap());
    }
    out
}

fn installed_mask(records: &[AppRecord; pkgmgr::PKG_COUNT]) -> u64 {
    let mut m = 0u64;
    for (i, r) in records.iter().enumerate() {
        if r.installed {
            m |= 1 << i;
        }
    }
    m
}

fn mapped_pkg_slice(idx: usize) -> Option<&'static [u8]> {
    if idx >= pkgmgr::PKG_COUNT {
        return None;
    }
    let va = pkgmgr::PKG_MAP_VA + (idx as u64) * PKG_STRIDE;
    let hdr = unsafe { core::slice::from_raw_parts(va as *const u8, PKG_HEADER_SIZE) };
    let payload_len = u32::from_le_bytes(hdr[12..16].try_into().ok()?) as usize;
    let total = PKG_HEADER_SIZE.checked_add(payload_len)?;
    if total > PKG_STRIDE as usize {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts(va as *const u8, total) })
}

fn pkgmgr_main(_arg0: u64) -> i64 {
    assert_eq!(mem_create(HEAP_PAGES, 30), 0);
    assert_eq!(
        mem_map(pkgmgr::SLOT_SELF, 30, HEAP_VA, rights::READ | rights::WRITE),
        0
    );
    unsafe {
        HEAP.init(HEAP_VA as usize, (HEAP_PAGES * 4096) as usize);
    }

    assert_eq!(
        mem_map(pkgmgr::SLOT_SELF, pkgmgr::SLOT_PUBKEY_MEM, pkgmgr::PUBKEY_VA, rights::READ),
        0
    );
    for i in 0..pkgmgr::PKG_COUNT {
        let va = pkgmgr::PKG_MAP_VA + (i as u64) * PKG_STRIDE;
        assert_eq!(
            mem_map(pkgmgr::SLOT_SELF, pkgmgr::SLOT_PKG_BASE + i as u32, va, rights::READ),
            0
        );
    }

    let trusted_pubkey: [u8; 32] = unsafe { *(pkgmgr::PUBKEY_VA as *const [u8; 32]) };

    if open_volume(pkgmgr::SLOT_FS_ADMIN_EP, 1, pkgmgr::SLOT_SYS_VOL).is_err() {
        let vid = create_volume(pkgmgr::SLOT_FS_ADMIN_EP, 64 * 1024).expect("create sys vol 1");
        assert_eq!(vid, 1);
        open_volume(pkgmgr::SLOT_FS_ADMIN_EP, 1, pkgmgr::SLOT_SYS_VOL).expect("open sys vol 1");
    }
    bind_volume_shm(pkgmgr::SLOT_SYS_VOL, pkgmgr::SLOT_SYS_VOL_SHM, fs::FS_SHM_VA)
        .expect("bind sys vol private SHM");

    let mut reg_buf = [0u8; REG_RECORD_SIZE * pkgmgr::PKG_COUNT];
    let mut records = match read_file(pkgmgr::SLOT_SYS_VOL, fs::FS_SHM_VA, REG_FILE, &mut reg_buf) {
        Ok(n) => decode_registry(&reg_buf[..n]),
        Err(_) => [AppRecord::default(); pkgmgr::PKG_COUNT],
    };

    let st = scan_stats(pkgmgr::SLOT_FS_ADMIN_EP).unwrap_or(fslib::FsStatsMsg {
        allocated_blocks: 0,
        hash_entries: 0,
        volume_count: 0,
        total_blocks: 0,
    });
    uprintln!(
        "[pkgmgr] Online: installed_mask={:#x} vols={} alloc_blks={} hash_entries={}",
        installed_mask(&records),
        st.volume_count,
        st.allocated_blocks,
        st.hash_entries
    );

    loop {
        let Ok(msg) = ipc_recv(pkgmgr::SLOT_EP, CAP_NONE) else {
            return -1;
        };
        let idx = msg.w0 as usize;
        match msg.label {
            pkgmgr::LABEL_VERIFY_PKG => {
                let Some(blob) = mapped_pkg_slice(idx) else {
                    let _ = ipc_reply(pkgmgr::ERR_INVALID_PKG, 0, 0, 0, CAP_NONE);
                    continue;
                };
                match verify_and_parse(blob, &trusted_pubkey) {
                    Ok(v) => {
                        let dmask = v.manifest.declared_mask();
                        uprintln!(
                            "[pkgmgr] Verified '{}' v{} (Ed25519 OK, perms={:#x}, quota={} KiB)",
                            v.manifest.id,
                            v.manifest.version,
                            dmask,
                            v.manifest.quota_bytes / 1024
                        );
                        for p in &v.manifest.permissions {
                            uprintln!("  - perm {:#x}: {}", p.bit, p.reason);
                        }
                        let _ = ipc_reply(
                            pkgmgr::OK,
                            u64::from(dmask),
                            v.manifest.quota_bytes / 1024,
                            blob.len() as u64,
                            CAP_NONE,
                        );
                    }
                    Err(e) => {
                        uprintln!("[pkgmgr] REJECTED package #{idx}: {e:?}");
                        let _ = ipc_reply(pkgmgr::ERR_INVALID_SIG, 0, 0, 0, CAP_NONE);
                    }
                }
            }
            pkgmgr::LABEL_INSTALL_PKG => {
                let Some(blob) = mapped_pkg_slice(idx) else {
                    let _ = ipc_reply(pkgmgr::ERR_INVALID_PKG, 0, 0, 0, CAP_NONE);
                    continue;
                };
                let requested = msg.w1 as u32;
                let Ok(v) = verify_and_parse(blob, &trusted_pubkey) else {
                    let _ = ipc_reply(pkgmgr::ERR_INVALID_SIG, 0, 0, 0, CAP_NONE);
                    continue;
                };
                let dmask = v.manifest.declared_mask();
                let effective = requested & dmask;

                if records[idx].installed && records[idx].vol_id != 0 {
                    let _ = delete_volume(pkgmgr::SLOT_FS_ADMIN_EP, records[idx].vol_id);
                }
                let vol_quota = v.manifest.quota_bytes.max(16 * 1024);
                let Ok(vol_id) = create_volume(pkgmgr::SLOT_FS_ADMIN_EP, vol_quota) else {
                    let _ = ipc_reply(pkgmgr::ERR_FS, 0, 0, 0, CAP_NONE);
                    continue;
                };
                let _ = cap_drop(pkgmgr::SLOT_APP_VOL_TMP);
                if open_volume(pkgmgr::SLOT_FS_ADMIN_EP, vol_id, pkgmgr::SLOT_APP_VOL_TMP).is_ok() {
                    if bind_volume_shm(
                        pkgmgr::SLOT_APP_VOL_TMP,
                        pkgmgr::SLOT_APP_VOL_SHM,
                        pkgmgr::APP_SHM_VA,
                    )
                    .is_ok()
                    {
                        let wasm_len = v.wasm.len().min(fs::MAX_DATA_LEN);
                        let _ = write_file(
                            pkgmgr::SLOT_APP_VOL_TMP,
                            pkgmgr::APP_SHM_VA,
                            "app.wasm",
                            &v.wasm[..wasm_len],
                        );
                        let _ = mem_unmap(pkgmgr::SLOT_SELF, pkgmgr::APP_SHM_VA);
                        let _ = cap_drop(pkgmgr::SLOT_APP_VOL_SHM);
                    }
                    let _ = close_volume(pkgmgr::SLOT_APP_VOL_TMP);
                    let _ = cap_drop(pkgmgr::SLOT_APP_VOL_TMP);
                }

                records[idx] = AppRecord {
                    installed: true,
                    vol_id,
                    granted_mask: effective,
                    declared_mask: dmask,
                };
                let encoded = encode_registry(&records);
                let _ = write_file(pkgmgr::SLOT_SYS_VOL, fs::FS_SHM_VA, REG_FILE, &encoded);
                uprintln!(
                    "[pkgmgr] Installed '{}' vol_id={} declared={:#x} granted={:#x} install_size={} B",
                    v.manifest.id,
                    vol_id,
                    dmask,
                    effective,
                    v.wasm.len() + v.asset.len()
                );
                let _ = ipc_reply(pkgmgr::OK, vol_id, u64::from(effective), 0, CAP_NONE);
            }
            pkgmgr::LABEL_UNINSTALL_PKG => {
                if idx >= pkgmgr::PKG_COUNT || !records[idx].installed {
                    let _ = ipc_reply(pkgmgr::ERR_NOT_INSTALLED, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let vid = records[idx].vol_id;
                let _ = delete_volume(pkgmgr::SLOT_FS_ADMIN_EP, vid);
                records[idx] = AppRecord::default();
                let encoded = encode_registry(&records);
                let _ = write_file(pkgmgr::SLOT_SYS_VOL, fs::FS_SHM_VA, REG_FILE, &encoded);

                let post = scan_stats(pkgmgr::SLOT_FS_ADMIN_EP).unwrap_or(fslib::FsStatsMsg {
                    allocated_blocks: 0,
                    hash_entries: 0,
                    volume_count: 0,
                    total_blocks: 0,
                });
                uprintln!(
                    "[pkgmgr] Uninstalled pkg#{idx} vol_id={vid} -> ZERO-RESIDUE stats: vols={} alloc_blks={} hash_entries={}",
                    post.volume_count,
                    post.allocated_blocks,
                    post.hash_entries
                );
                let _ = ipc_reply(
                    pkgmgr::OK,
                    post.allocated_blocks,
                    post.hash_entries,
                    post.volume_count,
                    CAP_NONE,
                );
            }
            pkgmgr::LABEL_LIST_COUNT => {
                let s = scan_stats(pkgmgr::SLOT_FS_ADMIN_EP).unwrap_or(fslib::FsStatsMsg {
                    allocated_blocks: 0,
                    hash_entries: 0,
                    volume_count: 0,
                    total_blocks: 0,
                });
                let _ = ipc_reply(
                    pkgmgr::OK,
                    installed_mask(&records),
                    s.allocated_blocks,
                    s.hash_entries,
                    CAP_NONE,
                );
            }
            pkgmgr::LABEL_UPDATE_PERMS => {
                if idx >= pkgmgr::PKG_COUNT || !records[idx].installed {
                    let _ = ipc_reply(pkgmgr::ERR_NOT_INSTALLED, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let new_mask = (msg.w1 as u32) & records[idx].declared_mask;
                records[idx].granted_mask = new_mask;
                let encoded = encode_registry(&records);
                let _ = write_file(pkgmgr::SLOT_SYS_VOL, fs::FS_SHM_VA, REG_FILE, &encoded);
                uprintln!("[pkgmgr] Updated pkg#{idx} granted_mask -> {new_mask:#x}");
                let _ = ipc_reply(pkgmgr::OK, u64::from(new_mask), 0, 0, CAP_NONE);
            }
            pkgmgr::LABEL_GET_LAUNCH_INFO => {
                if idx >= pkgmgr::PKG_COUNT || !records[idx].installed {
                    let _ = ipc_reply(pkgmgr::ERR_NOT_INSTALLED, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let r = records[idx];
                let _ = cap_drop(pkgmgr::SLOT_XFER_TMP);
                if (r.granted_mask & myos_abi::perm::STORAGE) != 0
                    && open_volume(pkgmgr::SLOT_FS_ADMIN_EP, r.vol_id, pkgmgr::SLOT_XFER_TMP).is_ok()
                {
                    let _ = ipc_reply(
                        pkgmgr::OK,
                        u64::from(r.granted_mask),
                        r.vol_id,
                        0,
                        pkgmgr::SLOT_XFER_TMP,
                    );
                } else {
                    let _ = ipc_reply(pkgmgr::OK, u64::from(r.granted_mask), r.vol_id, 0, CAP_NONE);
                }
            }
            pkgmgr::LABEL_GET_PKG_BLOB => {
                let Some(blob) = mapped_pkg_slice(idx) else {
                    let _ = ipc_reply(pkgmgr::ERR_INVALID_PKG, 0, 0, 0, CAP_NONE);
                    continue;
                };
                let _ = ipc_reply(
                    pkgmgr::OK,
                    blob.len() as u64,
                    0,
                    0,
                    pkgmgr::SLOT_PKG_BASE + idx as u32,
                );
            }
            _ => {
                let _ = ipc_reply(pkgmgr::ERR_INVALID_PKG, 0, 0, 0, CAP_NONE);
            }
        }
    }
}

user_entry!(pkgmgr_main);
