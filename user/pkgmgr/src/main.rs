// user/pkgmgr/src/main.rs
#![no_std]
#![no_main]

//! Immutable system package manager service (P0-4 + P0-5 + P1-8 + P1-9 + P1-10):
//! - Dynamic app registry supporting `pkgmgr::MAX_APPS` (64) installed apps persisted in `vol 1`.
//! - Reads `.pkg` files dynamically from GPT Partition 3 (`MyOS Packages`) through the
//!   read-only `fs::BADGE_PKGSTORE` capability on `cowfs` (zero `.pkg` files in initramfs).
//! - Exposes full verified manifest + permission reasons via `META_SHM`.
//! - Signals `os-panel`'s notification capability on install/uninstall/permission changes.

extern crate alloc;

use alloc::vec::Vec;
use core::ptr;

use fslib::{
    bind_volume_shm, close_volume, create_volume, delete_volume, open_volume, read_file,
    scan_stats, write_file,
};
use myos_abi::{PKGSTORE_NAME_LEN, fs, notif, perm, pkgmgr, wasm_host};
use pkg_format::{Manifest, PKG_HEADER_SIZE, verify_and_parse};
use userlib::{
    CAP_NONE, UserHeap, cap_derive, cap_drop, ipc_call, ipc_recv, ipc_reply, mem_create, mem_map,
    mem_unmap, notify_signal, rights, uprintln, user_entry,
};

#[global_allocator]
static HEAP: UserHeap = UserHeap::uninit();

const HEAP_VA: u64 = 0x0000_0000_7000_0000;
const HEAP_PAGES: u64 = 1024;
const REG_FILE: &str = "registry.bin";
const REG_MAGIC: [u8; 8] = *b"MYOSREG2";
const REG_VERSION: u32 = 2;
const REG_HEADER_SIZE: usize = 16;
const REG_RECORD_SIZE: usize = 96;
const REG_TOTAL_SIZE: usize = REG_HEADER_SIZE + REG_RECORD_SIZE * pkgmgr::MAX_APPS;

const ASSET_CHUNK_SIZE: usize = 61_440;
const MAX_ASSET_CHUNKS: usize = 16;
const MAX_ASSET_BYTES: usize = ASSET_CHUNK_SIZE * MAX_ASSET_CHUNKS;

const FILE_HDR: &str = "pkg.hdr";
const FILE_MAN: &str = "pkg.man";
const FILE_WASM: &str = "app.wasm";
const FILE_META: &str = "meta.bin";
const META_SIZE: usize = 48;

#[derive(Copy, Clone)]
struct AppRecord {
    installed: bool,
    id_len: u8,
    ver_len: u8,
    data_vol_id: u64,
    code_vol_id: u64,
    granted_mask: u32,
    declared_mask: u32,
    wasm_len: u32,
    asset_len: u32,
    app_id: [u8; pkgmgr::MAX_APP_ID_LEN],
    version: [u8; pkgmgr::MAX_VERSION_LEN],
}

impl AppRecord {
    const fn empty() -> Self {
        Self {
            installed: false,
            id_len: 0,
            ver_len: 0,
            data_vol_id: 0,
            code_vol_id: 0,
            granted_mask: 0,
            declared_mask: 0,
            wasm_len: 0,
            asset_len: 0,
            app_id: [0; pkgmgr::MAX_APP_ID_LEN],
            version: [0; pkgmgr::MAX_VERSION_LEN],
        }
    }

    fn id_str(&self) -> &str {
        core::str::from_utf8(&self.app_id[..self.id_len as usize]).unwrap_or("")
    }
}

fn encode_registry(records: &[AppRecord; pkgmgr::MAX_APPS]) -> Vec<u8> {
    let mut out = alloc::vec![0u8; REG_TOTAL_SIZE];
    out[0..8].copy_from_slice(&REG_MAGIC);
    out[8..12].copy_from_slice(&REG_VERSION.to_le_bytes());
    out[12..16].copy_from_slice(&(pkgmgr::MAX_APPS as u32).to_le_bytes());
    for (i, r) in records.iter().enumerate() {
        let o = REG_HEADER_SIZE + i * REG_RECORD_SIZE;
        out[o] = u8::from(r.installed);
        out[o + 1] = r.id_len;
        out[o + 2] = r.ver_len;
        out[o + 8..o + 16].copy_from_slice(&r.data_vol_id.to_le_bytes());
        out[o + 16..o + 24].copy_from_slice(&r.code_vol_id.to_le_bytes());
        out[o + 24..o + 28].copy_from_slice(&r.granted_mask.to_le_bytes());
        out[o + 28..o + 32].copy_from_slice(&r.declared_mask.to_le_bytes());
        out[o + 32..o + 36].copy_from_slice(&r.wasm_len.to_le_bytes());
        out[o + 36..o + 40].copy_from_slice(&r.asset_len.to_le_bytes());
        out[o + 40..o + 72].copy_from_slice(&r.app_id);
        out[o + 72..o + 88].copy_from_slice(&r.version);
    }
    out
}

fn decode_registry(buf: &[u8]) -> [AppRecord; pkgmgr::MAX_APPS] {
    let mut out = [AppRecord::empty(); pkgmgr::MAX_APPS];
    if buf.len() != REG_TOTAL_SIZE {
        return out;
    }
    if buf[0..8] != REG_MAGIC {
        return out;
    }
    let ver = u32::from_le_bytes(buf[8..12].try_into().unwrap());
    let max_apps = u32::from_le_bytes(buf[12..16].try_into().unwrap()) as usize;
    if ver != REG_VERSION || max_apps != pkgmgr::MAX_APPS {
        return out;
    }
    for (i, r) in out.iter_mut().enumerate() {
        let o = REG_HEADER_SIZE + i * REG_RECORD_SIZE;
        r.installed = buf[o] != 0;
        r.id_len = buf[o + 1].min(pkgmgr::MAX_APP_ID_LEN as u8);
        r.ver_len = buf[o + 2].min(pkgmgr::MAX_VERSION_LEN as u8);
        r.data_vol_id = u64::from_le_bytes(buf[o + 8..o + 16].try_into().unwrap());
        r.code_vol_id = u64::from_le_bytes(buf[o + 16..o + 24].try_into().unwrap());
        r.granted_mask = u32::from_le_bytes(buf[o + 24..o + 28].try_into().unwrap());
        r.declared_mask = u32::from_le_bytes(buf[o + 28..o + 32].try_into().unwrap());
        r.wasm_len = u32::from_le_bytes(buf[o + 32..o + 36].try_into().unwrap());
        r.asset_len = u32::from_le_bytes(buf[o + 36..o + 40].try_into().unwrap());
        r.app_id.copy_from_slice(&buf[o + 40..o + 72]);
        r.version.copy_from_slice(&buf[o + 72..o + 88]);
    }
    out
}

fn installed_count(records: &[AppRecord; pkgmgr::MAX_APPS]) -> u64 {
    records.iter().filter(|r| r.installed).count() as u64
}

fn read_meta_name(len: usize) -> Option<&'static str> {
    if len == 0 || len > pkgmgr::MAX_NAME_LEN {
        return None;
    }
    let bytes = unsafe { core::slice::from_raw_parts(pkgmgr::META_SHM_VA as *const u8, len) };
    core::str::from_utf8(bytes).ok()
}

fn write_manifest_to_meta_shm(m: &Manifest) {
    let base = pkgmgr::META_SHM_VA as *mut u8;
    let id_len = m.id.len().min(pkgmgr::MAX_APP_ID_LEN);
    let ver_len = m.version.len().min(pkgmgr::MAX_VERSION_LEN);
    let perm_count = m.permissions.len().min(pkgmgr::MANIFEST_MAX_PERMS);
    let total_bytes = pkgmgr::MANIFEST_HDR_SIZE + perm_count * pkgmgr::MANIFEST_PERM_ENTRY_SIZE;
    unsafe {
        ptr::write_bytes(base, 0, total_bytes);
        ptr::copy_nonoverlapping((id_len as u32).to_le_bytes().as_ptr(), base, 4);
        ptr::copy_nonoverlapping((ver_len as u32).to_le_bytes().as_ptr(), base.add(4), 4);
        ptr::copy_nonoverlapping((perm_count as u32).to_le_bytes().as_ptr(), base.add(8), 4);
        ptr::copy_nonoverlapping(m.declared_mask().to_le_bytes().as_ptr(), base.add(12), 4);
        ptr::copy_nonoverlapping(m.quota_bytes.to_le_bytes().as_ptr(), base.add(16), 8);
        ptr::copy_nonoverlapping(m.id.as_bytes().as_ptr(), base.add(24), id_len);
        ptr::copy_nonoverlapping(m.version.as_bytes().as_ptr(), base.add(56), ver_len);
        for (i, p) in m.permissions.iter().take(perm_count).enumerate() {
            let entry = base.add(pkgmgr::MANIFEST_HDR_SIZE + i * pkgmgr::MANIFEST_PERM_ENTRY_SIZE);
            let rlen = p.reason.len().min(pkgmgr::MANIFEST_REASON_MAX);
            ptr::copy_nonoverlapping(p.bit.to_le_bytes().as_ptr(), entry, 4);
            ptr::copy_nonoverlapping((rlen as u32).to_le_bytes().as_ptr(), entry.add(4), 4);
            ptr::copy_nonoverlapping(p.reason.as_bytes().as_ptr(), entry.add(8), rlen);
        }
    }
}

fn pkg_slice_from_va(va: u64, max_bytes: usize) -> Option<&'static [u8]> {
    if max_bytes < PKG_HEADER_SIZE {
        return None;
    }
    let hdr = unsafe { core::slice::from_raw_parts(va as *const u8, PKG_HEADER_SIZE) };
    let payload_len = u32::from_le_bytes(hdr[12..16].try_into().ok()?) as usize;
    let total = PKG_HEADER_SIZE.checked_add(payload_len)?;
    if total > max_bytes {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts(va as *const u8, total) })
}

fn list_pkgstore_to_meta_shm() -> Result<u64, u64> {
    let r = ipc_call(
        pkgmgr::SLOT_FS_PKGSTORE_EP,
        fs::LABEL_PKGSTORE_LIST,
        0,
        0,
        0,
        CAP_NONE,
        CAP_NONE,
    )
    .map_err(|_| pkgmgr::ERR_FS)?;
    if r.label != fs::FS_OK {
        return Err(pkgmgr::ERR_FS);
    }
    let count = (r.w0 as usize).min(pkgmgr::META_SHM_BYTES / pkgmgr::AVAIL_ENTRY_SIZE);
    let copy_bytes = count * pkgmgr::AVAIL_ENTRY_SIZE;
    if copy_bytes > 0 {
        unsafe {
            ptr::copy_nonoverlapping(
                fs::PKGSTORE_SHM_VA as *const u8,
                pkgmgr::META_SHM_VA as *mut u8,
                copy_bytes,
            );
        }
    }
    Ok(count as u64)
}

fn read_pkg_from_disk(name: &str) -> Result<Vec<u8>, u64> {
    let r = ipc_call(
        pkgmgr::SLOT_FS_PKGSTORE_EP,
        fs::LABEL_PKGSTORE_LIST,
        0,
        0,
        0,
        CAP_NONE,
        CAP_NONE,
    )
    .map_err(|_| pkgmgr::ERR_FS)?;
    if r.label != fs::FS_OK {
        return Err(pkgmgr::ERR_FS);
    }
    let count = r.w0 as usize;
    let mut found: Option<(usize, u64)> = None;
    let list_base = fs::PKGSTORE_SHM_VA as *const u8;
    for i in 0..count {
        let off = i * fs::PKGSTORE_LIST_ENTRY_SIZE;
        let name_bytes = unsafe { core::slice::from_raw_parts(list_base.add(off), PKGSTORE_NAME_LEN) };
        let name_len = name_bytes.iter().position(|&b| b == 0).unwrap_or(PKGSTORE_NAME_LEN);
        if name_bytes[..name_len] == *name.as_bytes() {
            let mut sz_b = [0u8; 8];
            unsafe {
                ptr::copy_nonoverlapping(list_base.add(off + 32), sz_b.as_mut_ptr(), 8);
            }
            found = Some((i, u64::from_le_bytes(sz_b)));
            break;
        }
    }
    let Some((entry_idx, total_size_u64)) = found else {
        return Err(pkgmgr::ERR_NOT_FOUND);
    };
    let total_size = total_size_u64 as usize;
    if total_size < PKG_HEADER_SIZE {
        return Err(pkgmgr::ERR_INVALID_PKG);
    }
    if total_size > wasm_host::MAX_PKG_BYTES {
        return Err(pkgmgr::ERR_TOO_LARGE);
    }
    let mut out = alloc::vec![0u8; total_size];
    let mut cursor = 0usize;
    while cursor < total_size {
        let req = (total_size - cursor).min(fs::SHM_BYTES as usize);
        let rr = ipc_call(
            pkgmgr::SLOT_FS_PKGSTORE_EP,
            fs::LABEL_PKGSTORE_READ,
            entry_idx as u64,
            cursor as u64,
            req as u64,
            CAP_NONE,
            CAP_NONE,
        )
        .map_err(|_| pkgmgr::ERR_FS)?;
        if rr.label != fs::FS_OK {
            return Err(pkgmgr::ERR_FS);
        }
        let got = (rr.w0 as usize).min(total_size - cursor);
        if got == 0 {
            return Err(pkgmgr::ERR_FS);
        }
        unsafe {
            ptr::copy_nonoverlapping(
                fs::PKGSTORE_SHM_VA as *const u8,
                out.as_mut_ptr().add(cursor),
                got,
            );
        }
        cursor += got;
    }
    Ok(out)
}

fn chunk_name(idx: usize, out: &mut [u8; 8]) -> &str {
    out[0..4].copy_from_slice(b"ast.");
    if idx < 10 {
        out[4] = b'0' + idx as u8;
        core::str::from_utf8(&out[..5]).unwrap_or("ast.0")
    } else {
        out[4] = b'0' + (idx / 10) as u8;
        out[5] = b'0' + (idx % 10) as u8;
        core::str::from_utf8(&out[..6]).unwrap_or("ast.10")
    }
}

fn write_code_volume(
    code_vol_id: u64,
    archive: &[u8],
    manifest_len: usize,
    wasm: &[u8],
    asset: &[u8],
    app_id: &str,
) -> Result<(), u64> {
    let _ = cap_drop(pkgmgr::SLOT_APP_VOL_TMP);
    open_volume(pkgmgr::SLOT_FS_ADMIN_EP, code_vol_id, pkgmgr::SLOT_APP_VOL_TMP)?;
    if bind_volume_shm(pkgmgr::SLOT_APP_VOL_TMP, pkgmgr::SLOT_APP_VOL_SHM, pkgmgr::APP_SHM_VA)
        .is_err()
    {
        let _ = close_volume(pkgmgr::SLOT_APP_VOL_TMP);
        let _ = cap_drop(pkgmgr::SLOT_APP_VOL_TMP);
        return Err(fs::FS_ERR_IO);
    }

    let payload_start = PKG_HEADER_SIZE;
    let res = (|| -> Result<(), u64> {
        let mut meta = [0u8; META_SIZE];
        meta[0..4].copy_from_slice(&(manifest_len as u32).to_le_bytes());
        meta[4..8].copy_from_slice(&(wasm.len() as u32).to_le_bytes());
        meta[8..12].copy_from_slice(&(asset.len() as u32).to_le_bytes());
        let id_len = app_id.len().min(32);
        meta[12..16].copy_from_slice(&(id_len as u32).to_le_bytes());
        meta[16..16 + id_len].copy_from_slice(&app_id.as_bytes()[..id_len]);

        write_file(pkgmgr::SLOT_APP_VOL_TMP, pkgmgr::APP_SHM_VA, FILE_HDR, &archive[..PKG_HEADER_SIZE])?;
        write_file(
            pkgmgr::SLOT_APP_VOL_TMP,
            pkgmgr::APP_SHM_VA,
            FILE_MAN,
            &archive[payload_start..payload_start + manifest_len],
        )?;
        write_file(pkgmgr::SLOT_APP_VOL_TMP, pkgmgr::APP_SHM_VA, FILE_WASM, wasm)?;

        let mut cname = [0u8; 8];
        let mut off = 0usize;
        let mut ci = 0usize;
        while off < asset.len() {
            let end = (off + ASSET_CHUNK_SIZE).min(asset.len());
            write_file(
                pkgmgr::SLOT_APP_VOL_TMP,
                pkgmgr::APP_SHM_VA,
                chunk_name(ci, &mut cname),
                &asset[off..end],
            )?;
            off = end;
            ci += 1;
        }
        write_file(pkgmgr::SLOT_APP_VOL_TMP, pkgmgr::APP_SHM_VA, FILE_META, &meta)?;
        Ok(())
    })();

    let _ = mem_unmap(pkgmgr::SLOT_SELF, pkgmgr::APP_SHM_VA);
    let _ = cap_drop(pkgmgr::SLOT_APP_VOL_SHM);
    let _ = close_volume(pkgmgr::SLOT_APP_VOL_TMP);
    let _ = cap_drop(pkgmgr::SLOT_APP_VOL_TMP);
    res
}

fn load_installed_image(code_vol_id: u64) -> Result<(u64, u32, u32, [u8; 32], usize), u64> {
    let _ = cap_drop(pkgmgr::SLOT_APP_VOL_TMP);
    open_volume(pkgmgr::SLOT_FS_ADMIN_EP, code_vol_id, pkgmgr::SLOT_APP_VOL_TMP)?;
    if bind_volume_shm(pkgmgr::SLOT_APP_VOL_TMP, pkgmgr::SLOT_APP_VOL_SHM, pkgmgr::APP_SHM_VA)
        .is_err()
    {
        let _ = close_volume(pkgmgr::SLOT_APP_VOL_TMP);
        let _ = cap_drop(pkgmgr::SLOT_APP_VOL_TMP);
        return Err(pkgmgr::ERR_FS);
    }

    let mut meta = [0u8; META_SIZE];
    let meta_res = read_file(pkgmgr::SLOT_APP_VOL_TMP, pkgmgr::APP_SHM_VA, FILE_META, &mut meta);
    if !matches!(meta_res, Ok(META_SIZE)) {
        let _ = mem_unmap(pkgmgr::SLOT_SELF, pkgmgr::APP_SHM_VA);
        let _ = cap_drop(pkgmgr::SLOT_APP_VOL_SHM);
        let _ = close_volume(pkgmgr::SLOT_APP_VOL_TMP);
        let _ = cap_drop(pkgmgr::SLOT_APP_VOL_TMP);
        return Err(pkgmgr::ERR_FS);
    }

    let man_len = u32::from_le_bytes(meta[0..4].try_into().unwrap()) as usize;
    let wasm_len = u32::from_le_bytes(meta[4..8].try_into().unwrap()) as usize;
    let asset_len = u32::from_le_bytes(meta[8..12].try_into().unwrap()) as usize;
    let id_len = (u32::from_le_bytes(meta[12..16].try_into().unwrap()) as usize).min(32);
    let mut id_buf = [0u8; 32];
    id_buf[..id_len].copy_from_slice(&meta[16..16 + id_len]);

    let total_len = match PKG_HEADER_SIZE
        .checked_add(man_len)
        .and_then(|v| v.checked_add(wasm_len))
        .and_then(|v| v.checked_add(asset_len))
    {
        Some(t) if t <= wasm_host::MAX_PKG_BYTES && wasm_len <= fs::MAX_DATA_LEN => t,
        _ => {
            let _ = mem_unmap(pkgmgr::SLOT_SELF, pkgmgr::APP_SHM_VA);
            let _ = cap_drop(pkgmgr::SLOT_APP_VOL_SHM);
            let _ = close_volume(pkgmgr::SLOT_APP_VOL_TMP);
            let _ = cap_drop(pkgmgr::SLOT_APP_VOL_TMP);
            return Err(pkgmgr::ERR_INVALID_PKG);
        }
    };

    let pages = (total_len as u64).div_ceil(4096);
    let _ = cap_drop(pkgmgr::SLOT_XFER_IMG);
    if mem_create(pages, pkgmgr::SLOT_XFER_IMG) != 0
        || mem_map(
            pkgmgr::SLOT_SELF,
            pkgmgr::SLOT_XFER_IMG,
            pkgmgr::IMG_BUILD_VA,
            rights::READ | rights::WRITE,
        ) != 0
    {
        let _ = cap_drop(pkgmgr::SLOT_XFER_IMG);
        let _ = mem_unmap(pkgmgr::SLOT_SELF, pkgmgr::APP_SHM_VA);
        let _ = cap_drop(pkgmgr::SLOT_APP_VOL_SHM);
        let _ = close_volume(pkgmgr::SLOT_APP_VOL_TMP);
        let _ = cap_drop(pkgmgr::SLOT_APP_VOL_TMP);
        return Err(pkgmgr::ERR_FS);
    }

    let read_res = (|| -> Result<(), u64> {
        let dst = unsafe { core::slice::from_raw_parts_mut(pkgmgr::IMG_BUILD_VA as *mut u8, total_len) };
        let mut cursor = 0usize;

        let g_hdr = read_file(
            pkgmgr::SLOT_APP_VOL_TMP,
            pkgmgr::APP_SHM_VA,
            FILE_HDR,
            &mut dst[cursor..cursor + PKG_HEADER_SIZE],
        )?;
        if g_hdr != PKG_HEADER_SIZE {
            return Err(pkgmgr::ERR_INVALID_PKG);
        }
        cursor += g_hdr;

        let g_man = read_file(
            pkgmgr::SLOT_APP_VOL_TMP,
            pkgmgr::APP_SHM_VA,
            FILE_MAN,
            &mut dst[cursor..cursor + man_len],
        )?;
        if g_man != man_len {
            return Err(pkgmgr::ERR_INVALID_PKG);
        }
        cursor += g_man;

        let g_wasm = read_file(
            pkgmgr::SLOT_APP_VOL_TMP,
            pkgmgr::APP_SHM_VA,
            FILE_WASM,
            &mut dst[cursor..cursor + wasm_len],
        )?;
        if g_wasm != wasm_len {
            return Err(pkgmgr::ERR_INVALID_PKG);
        }
        cursor += g_wasm;

        let mut cname = [0u8; 8];
        let mut off = 0usize;
        let mut ci = 0usize;
        while off < asset_len {
            let need = (asset_len - off).min(ASSET_CHUNK_SIZE);
            let got = read_file(
                pkgmgr::SLOT_APP_VOL_TMP,
                pkgmgr::APP_SHM_VA,
                chunk_name(ci, &mut cname),
                &mut dst[cursor..cursor + need],
            )?;
            if got != need {
                return Err(pkgmgr::ERR_INVALID_PKG);
            }
            cursor += got;
            off += got;
            ci += 1;
        }
        Ok(())
    })();

    let _ = mem_unmap(pkgmgr::SLOT_SELF, pkgmgr::IMG_BUILD_VA);
    let _ = mem_unmap(pkgmgr::SLOT_SELF, pkgmgr::APP_SHM_VA);
    let _ = cap_drop(pkgmgr::SLOT_APP_VOL_SHM);
    let _ = close_volume(pkgmgr::SLOT_APP_VOL_TMP);
    let _ = cap_drop(pkgmgr::SLOT_APP_VOL_TMP);

    if read_res.is_err() {
        let _ = cap_drop(pkgmgr::SLOT_XFER_IMG);
        return Err(pkgmgr::ERR_FS);
    }

    Ok((total_len as u64, wasm_len as u32, asset_len as u32, id_buf, id_len))
}

fn reply_pubkey() {
    let _ = cap_drop(pkgmgr::SLOT_PUBKEY_XFER_TMP);
    if cap_derive(
        pkgmgr::SLOT_PUBKEY_MEM,
        rights::READ | rights::MAP | rights::GRANT,
        0,
        pkgmgr::SLOT_PUBKEY_XFER_TMP,
    ) == 0
    {
        let _ = ipc_reply(pkgmgr::OK, 32, 0, 0, pkgmgr::SLOT_PUBKEY_XFER_TMP);
        let _ = cap_drop(pkgmgr::SLOT_PUBKEY_XFER_TMP);
    } else {
        let _ = ipc_reply(pkgmgr::ERR_INVALID_PKG, 0, 0, 0, CAP_NONE);
    }
}

fn reply_meta_shm() {
    let _ = cap_drop(pkgmgr::SLOT_META_XFER_TMP);
    if cap_derive(
        pkgmgr::SLOT_META_SHM,
        rights::READ | rights::WRITE | rights::MAP | rights::GRANT,
        0,
        pkgmgr::SLOT_META_XFER_TMP,
    ) == 0
    {
        let _ = ipc_reply(
            pkgmgr::OK,
            pkgmgr::META_SHM_BYTES as u64,
            0,
            0,
            pkgmgr::SLOT_META_XFER_TMP,
        );
        let _ = cap_drop(pkgmgr::SLOT_META_XFER_TMP);
    } else {
        let _ = ipc_reply(pkgmgr::ERR_FS, 0, 0, 0, CAP_NONE);
    }
}

fn notify_panel(has_notify: bool) {
    if has_notify {
        let _ = notify_signal(pkgmgr::SLOT_PANEL_NOTIFY, notif::PKGMGR);
    }
}

fn pkgmgr_main(_arg0: u64) -> i64 {
    assert_eq!(mem_create(HEAP_PAGES, pkgmgr::SLOT_HEAP), 0);
    assert_eq!(
        mem_map(pkgmgr::SLOT_SELF, pkgmgr::SLOT_HEAP, HEAP_VA, rights::READ | rights::WRITE),
        0
    );
    unsafe {
        HEAP.init(HEAP_VA as usize, (HEAP_PAGES * 4096) as usize);
    }

    assert_eq!(
        mem_map(pkgmgr::SLOT_SELF, pkgmgr::SLOT_PUBKEY_MEM, pkgmgr::PUBKEY_VA, rights::READ),
        0
    );
    let trusted_pubkey: [u8; 32] = unsafe { *(pkgmgr::PUBKEY_VA as *const [u8; 32]) };

    assert_eq!(mem_create(pkgmgr::META_SHM_PAGES, pkgmgr::SLOT_META_SHM), 0);
    assert_eq!(
        mem_map(
            pkgmgr::SLOT_SELF,
            pkgmgr::SLOT_META_SHM,
            pkgmgr::META_SHM_VA,
            rights::READ | rights::WRITE
        ),
        0
    );
    unsafe {
        ptr::write_bytes(pkgmgr::META_SHM_VA as *mut u8, 0, pkgmgr::META_SHM_BYTES);
    }

    let ps_rep = ipc_call(
        pkgmgr::SLOT_FS_PKGSTORE_EP,
        fs::LABEL_PKGSTORE_GET_SHM,
        0,
        0,
        0,
        CAP_NONE,
        pkgmgr::SLOT_PKGSTORE_SHM,
    )
    .expect("pkgmgr pkgstore GET_SHM");
    assert!(ps_rep.label == fs::FS_OK && ps_rep.cap_transferred);
    assert_eq!(
        mem_map(
            pkgmgr::SLOT_SELF,
            pkgmgr::SLOT_PKGSTORE_SHM,
            fs::PKGSTORE_SHM_VA,
            rights::READ
        ),
        0
    );

    let mut has_panel_notify = false;

    let mount_status = ipc_call(
        pkgmgr::SLOT_FS_ADMIN_EP,
        fs::LABEL_MOUNT_STATUS,
        0,
        0,
        0,
        CAP_NONE,
        CAP_NONE,
    )
    .map(|r| r.w0)
    .unwrap_or(fs::MOUNT_RO_IO);

    if mount_status != fs::MOUNT_RW {
        uprintln!(
            "[pkgmgr] Storage unavailable (cowfs read-only mode={mount_status}); entering safe mode"
        );
        loop {
            let _ = cap_drop(pkgmgr::SLOT_EXT_PKG_TMP);
            let Ok(msg) = ipc_recv(pkgmgr::SLOT_EP, pkgmgr::SLOT_EXT_PKG_TMP) else {
                return -1;
            };
            match msg.label {
                pkgmgr::LABEL_GET_PUBKEY => reply_pubkey(),
                pkgmgr::LABEL_GET_META_SHM => reply_meta_shm(),
                pkgmgr::LABEL_SET_PANEL_NOTIFY => {
                    if msg.cap_transferred {
                        let _ = cap_drop(pkgmgr::SLOT_PANEL_NOTIFY);
                        has_panel_notify = cap_derive(
                            pkgmgr::SLOT_EXT_PKG_TMP,
                            rights::SEND,
                            notif::PKGMGR,
                            pkgmgr::SLOT_PANEL_NOTIFY,
                        ) == 0;
                        let _ = ipc_reply(if has_panel_notify { pkgmgr::OK } else { pkgmgr::ERR_INVALID_PKG }, 0, 0, 0, CAP_NONE);
                    } else {
                        let _ = ipc_reply(pkgmgr::ERR_INVALID_PKG, 0, 0, 0, CAP_NONE);
                    }
                }
                pkgmgr::LABEL_LIST_AVAILABLE => match list_pkgstore_to_meta_shm() {
                    Ok(c) => { let _ = ipc_reply(pkgmgr::OK, c, 0, 0, CAP_NONE); }
                    Err(e) => { let _ = ipc_reply(e, 0, 0, 0, CAP_NONE); }
                },
                _ => {
                    let _ = ipc_reply(pkgmgr::ERR_FS, 0, mount_status, 0, CAP_NONE);
                }
            }
            let _ = cap_drop(pkgmgr::SLOT_EXT_PKG_TMP);
        }
    }

    if open_volume(pkgmgr::SLOT_FS_ADMIN_EP, 1, pkgmgr::SLOT_SYS_VOL).is_err() {
        let vid = create_volume(pkgmgr::SLOT_FS_ADMIN_EP, 64 * 1024).expect("create sys vol 1");
        assert_eq!(vid, 1);
        open_volume(pkgmgr::SLOT_FS_ADMIN_EP, 1, pkgmgr::SLOT_SYS_VOL).expect("open sys vol 1");
    }
    bind_volume_shm(pkgmgr::SLOT_SYS_VOL, pkgmgr::SLOT_SYS_VOL_SHM, fs::FS_SHM_VA)
        .expect("bind sys vol private SHM");

    let mut reg_buf = alloc::vec![0u8; REG_TOTAL_SIZE];
    let mut records = match read_file(pkgmgr::SLOT_SYS_VOL, fs::FS_SHM_VA, REG_FILE, &mut reg_buf) {
        Ok(n) => decode_registry(&reg_buf[..n]),
        Err(_) => {
            let empty = [AppRecord::empty(); pkgmgr::MAX_APPS];
            let encoded = encode_registry(&empty);
            let _ = write_file(pkgmgr::SLOT_SYS_VOL, fs::FS_SHM_VA, REG_FILE, &encoded);
            empty
        }
    };

    let avail = ipc_call(
        pkgmgr::SLOT_FS_PKGSTORE_EP,
        fs::LABEL_PKGSTORE_LIST,
        0,
        0,
        0,
        CAP_NONE,
        CAP_NONE,
    )
    .map(|r| if r.label == fs::FS_OK { r.w0 } else { 0 })
    .unwrap_or(0);

    let st = scan_stats(pkgmgr::SLOT_FS_ADMIN_EP).unwrap_or(fslib::FsStatsMsg {
        allocated_blocks: 0,
        hash_entries: 0,
        volume_count: 0,
        total_blocks: 0,
    });
    uprintln!(
        "[pkgmgr] Online: installed={}/{} available_pkgs={} vols={} alloc_blks={} hash_entries={} [dynamic-registry + disk-pkgstore]",
        installed_count(&records),
        pkgmgr::MAX_APPS,
        avail,
        st.volume_count,
        st.allocated_blocks,
        st.hash_entries
    );

    loop {
        let _ = cap_drop(pkgmgr::SLOT_EXT_PKG_TMP);
        let Ok(msg) = ipc_recv(pkgmgr::SLOT_EP, pkgmgr::SLOT_EXT_PKG_TMP) else {
            return -1;
        };
        let has_ext = msg.cap_transferred;

        match msg.label {
            pkgmgr::LABEL_GET_PUBKEY => reply_pubkey(),
            pkgmgr::LABEL_GET_META_SHM => reply_meta_shm(),
            pkgmgr::LABEL_SET_PANEL_NOTIFY => {
                if has_ext {
                    let _ = cap_drop(pkgmgr::SLOT_PANEL_NOTIFY);
                    has_panel_notify = cap_derive(
                        pkgmgr::SLOT_EXT_PKG_TMP,
                        rights::SEND,
                        notif::PKGMGR,
                        pkgmgr::SLOT_PANEL_NOTIFY,
                    ) == 0;
                    let _ = ipc_reply(if has_panel_notify { pkgmgr::OK } else { pkgmgr::ERR_INVALID_PKG }, 0, 0, 0, CAP_NONE);
                } else {
                    let _ = ipc_reply(pkgmgr::ERR_INVALID_PKG, 0, 0, 0, CAP_NONE);
                }
            }
            pkgmgr::LABEL_LIST_AVAILABLE => match list_pkgstore_to_meta_shm() {
                Ok(c) => { let _ = ipc_reply(pkgmgr::OK, c, 0, 0, CAP_NONE); }
                Err(e) => { let _ = ipc_reply(e, 0, 0, 0, CAP_NONE); }
            },
            pkgmgr::LABEL_LIST_APPS => {
                let base = pkgmgr::META_SHM_VA as *mut u8;
                let mut count = 0usize;
                for (slot, r) in records.iter().enumerate() {
                    if !r.installed {
                        continue;
                    }
                    let dst = unsafe { base.add(count * pkgmgr::APP_ENTRY_SIZE) };
                    unsafe {
                        ptr::write_bytes(dst, 0, pkgmgr::APP_ENTRY_SIZE);
                        ptr::copy_nonoverlapping((slot as u32).to_le_bytes().as_ptr(), dst, 4);
                        ptr::copy_nonoverlapping(1u32.to_le_bytes().as_ptr(), dst.add(4), 4);
                        ptr::copy_nonoverlapping(r.data_vol_id.to_le_bytes().as_ptr(), dst.add(8), 8);
                        ptr::copy_nonoverlapping(r.code_vol_id.to_le_bytes().as_ptr(), dst.add(16), 8);
                        ptr::copy_nonoverlapping(r.granted_mask.to_le_bytes().as_ptr(), dst.add(24), 4);
                        ptr::copy_nonoverlapping(r.declared_mask.to_le_bytes().as_ptr(), dst.add(28), 4);
                        ptr::copy_nonoverlapping(r.wasm_len.to_le_bytes().as_ptr(), dst.add(32), 4);
                        ptr::copy_nonoverlapping(r.asset_len.to_le_bytes().as_ptr(), dst.add(36), 4);
                        ptr::copy_nonoverlapping((r.id_len as u32).to_le_bytes().as_ptr(), dst.add(40), 4);
                        ptr::copy_nonoverlapping((r.ver_len as u32).to_le_bytes().as_ptr(), dst.add(44), 4);
                        ptr::copy_nonoverlapping(r.app_id.as_ptr(), dst.add(48), pkgmgr::MAX_APP_ID_LEN);
                        ptr::copy_nonoverlapping(r.version.as_ptr(), dst.add(80), pkgmgr::MAX_VERSION_LEN);
                    }
                    count += 1;
                }
                let _ = ipc_reply(pkgmgr::OK, count as u64, 0, 0, CAP_NONE);
            }
            pkgmgr::LABEL_FIND_APP => {
                let Some(id) = read_meta_name(msg.w0 as usize) else {
                    let _ = ipc_reply(pkgmgr::ERR_INVALID_PKG, 0, 0, 0, CAP_NONE);
                    continue;
                };
                if let Some((slot, r)) = records.iter().enumerate().find(|(_, r)| r.installed && r.id_str() == id) {
                    let _ = ipc_reply(pkgmgr::OK, slot as u64, r.data_vol_id, u64::from(r.granted_mask), CAP_NONE);
                } else {
                    let _ = ipc_reply(pkgmgr::ERR_NOT_INSTALLED, 0, 0, 0, CAP_NONE);
                }
            }
            pkgmgr::LABEL_GET_MANIFEST => {
                let slot = msg.w0 as usize;
                if slot >= pkgmgr::MAX_APPS || !records[slot].installed || records[slot].code_vol_id == 0 {
                    let _ = ipc_reply(pkgmgr::ERR_NOT_INSTALLED, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let cvid = records[slot].code_vol_id;
                let granted = records[slot].granted_mask;
                match load_installed_image(cvid) {
                    Ok((total_len, _, _, _, _)) => {
                        let res = if mem_map(
                            pkgmgr::SLOT_SELF,
                            pkgmgr::SLOT_XFER_IMG,
                            pkgmgr::IMG_BUILD_VA,
                            rights::READ,
                        ) == 0
                        {
                            let slice = unsafe {
                                core::slice::from_raw_parts(
                                    pkgmgr::IMG_BUILD_VA as *const u8,
                                    total_len as usize,
                                )
                            };
                            let parsed = verify_and_parse(slice, &trusted_pubkey);
                            let out = match parsed {
                                Ok(v) => {
                                    write_manifest_to_meta_shm(&v.manifest);
                                    (
                                        pkgmgr::OK,
                                        u64::from(v.manifest.declared_mask()),
                                        u64::from(granted),
                                        v.manifest.permissions.len() as u64,
                                    )
                                }
                                Err(_) => (pkgmgr::ERR_INVALID_SIG, 0, 0, 0),
                            };
                            let _ = mem_unmap(pkgmgr::SLOT_SELF, pkgmgr::IMG_BUILD_VA);
                            out
                        } else {
                            (pkgmgr::ERR_FS, 0, 0, 0)
                        };
                        let _ = cap_drop(pkgmgr::SLOT_XFER_IMG);
                        let _ = ipc_reply(res.0, res.1, res.2, res.3, CAP_NONE);
                    }
                    Err(e) => {
                        let _ = ipc_reply(e, 0, 0, 0, CAP_NONE);
                    }
                }
            }
            pkgmgr::LABEL_VERIFY_PKG => {
                let mapped_ext = if has_ext {
                    mem_map(
                        pkgmgr::SLOT_SELF,
                        pkgmgr::SLOT_EXT_PKG_TMP,
                        pkgmgr::EXT_PKG_VA,
                        rights::READ,
                    ) == 0
                } else {
                    false
                };
                let disk_buf: Option<Vec<u8>> = if has_ext {
                    None
                } else {
                    match read_meta_name(msg.w0 as usize).map(read_pkg_from_disk) {
                        Some(Ok(v)) => Some(v),
                        Some(Err(e)) => {
                            let _ = ipc_reply(e, 0, 0, 0, CAP_NONE);
                            continue;
                        }
                        None => {
                            let _ = ipc_reply(pkgmgr::ERR_INVALID_PKG, 0, 0, 0, CAP_NONE);
                            continue;
                        }
                    }
                };
                let blob = if has_ext {
                    if mapped_ext {
                        pkg_slice_from_va(pkgmgr::EXT_PKG_VA, wasm_host::MAX_PKG_BYTES)
                    } else {
                        None
                    }
                } else {
                    disk_buf.as_deref()
                };

                if let Some(blob) = blob {
                    match verify_and_parse(blob, &trusted_pubkey) {
                        Ok(v) => {
                            let dmask = v.manifest.declared_mask();
                            write_manifest_to_meta_shm(&v.manifest);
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
                                v.manifest.permissions.len() as u64,
                                CAP_NONE,
                            );
                        }
                        Err(e) => {
                            uprintln!("[pkgmgr] REJECTED package: {e:?}");
                            let _ = ipc_reply(pkgmgr::ERR_INVALID_SIG, 0, 0, 0, CAP_NONE);
                        }
                    }
                } else {
                    let _ = ipc_reply(pkgmgr::ERR_INVALID_PKG, 0, 0, 0, CAP_NONE);
                }

                if mapped_ext {
                    let _ = mem_unmap(pkgmgr::SLOT_SELF, pkgmgr::EXT_PKG_VA);
                }
            }
            pkgmgr::LABEL_INSTALL_PKG => {
                let mapped_ext = if has_ext {
                    mem_map(
                        pkgmgr::SLOT_SELF,
                        pkgmgr::SLOT_EXT_PKG_TMP,
                        pkgmgr::EXT_PKG_VA,
                        rights::READ,
                    ) == 0
                } else {
                    false
                };
                let disk_res = if has_ext {
                    None
                } else {
                    Some(match read_meta_name(msg.w0 as usize) {
                        Some(name) => read_pkg_from_disk(name),
                        None => Err(pkgmgr::ERR_INVALID_PKG),
                    })
                };
                let disk_buf = match disk_res {
                    Some(Ok(v)) => Some(v),
                    Some(Err(e)) => {
                        let _ = ipc_reply(e, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    None => None,
                };
                let blob = if has_ext {
                    if mapped_ext {
                        pkg_slice_from_va(pkgmgr::EXT_PKG_VA, wasm_host::MAX_PKG_BYTES)
                    } else {
                        None
                    }
                } else {
                    disk_buf.as_deref()
                };

                let reply_tuple = (|| -> (u64, u64, u64, u64) {
                    let Some(blob) = blob else {
                        return (pkgmgr::ERR_INVALID_PKG, 0, 0, 0);
                    };
                    let requested = msg.w1 as u32;
                    let v = match verify_and_parse(blob, &trusted_pubkey) {
                        Ok(v) => v,
                        Err(e) => {
                            uprintln!("[pkgmgr] REJECTED install (signature/key): {e:?}");
                            return (pkgmgr::ERR_INVALID_SIG, 0, 0, 0);
                        }
                    };
                    if v.manifest.id.is_empty()
                        || v.manifest.id.len() > pkgmgr::MAX_APP_ID_LEN
                        || v.manifest.version.len() > pkgmgr::MAX_VERSION_LEN
                    {
                        return (pkgmgr::ERR_INVALID_PKG, 0, 0, 0);
                    }
                    if v.wasm.is_empty() || v.wasm.len() > fs::MAX_DATA_LEN {
                        uprintln!(
                            "[pkgmgr] REJECTED '{}': app.wasm size {} B exceeds limit {} B",
                            v.manifest.id,
                            v.wasm.len(),
                            fs::MAX_DATA_LEN
                        );
                        return (pkgmgr::ERR_TOO_LARGE, v.wasm.len() as u64, 0, 0);
                    }
                    if v.asset.len() > MAX_ASSET_BYTES || blob.len() > wasm_host::MAX_PKG_BYTES {
                        uprintln!(
                            "[pkgmgr] REJECTED '{}': package/asset exceeds limit",
                            v.manifest.id
                        );
                        return (pkgmgr::ERR_TOO_LARGE, v.asset.len() as u64, 0, 0);
                    }

                    let existing_slot = records
                        .iter()
                        .position(|r| r.installed && r.id_str() == v.manifest.id);
                    let target_slot = match existing_slot {
                        Some(s) => s,
                        None => match records.iter().position(|r| !r.installed) {
                            Some(s) => s,
                            None => {
                                uprintln!(
                                    "[pkgmgr] REJECTED '{}': registry full ({}/{})",
                                    v.manifest.id,
                                    pkgmgr::MAX_APPS,
                                    pkgmgr::MAX_APPS
                                );
                                return (pkgmgr::ERR_REGISTRY_FULL, 0, 0, 0);
                            }
                        },
                    };

                    let payload_len = blob.len() - PKG_HEADER_SIZE;
                    let manifest_len = payload_len - v.wasm.len() - v.asset.len();
                    let dmask = v.manifest.declared_mask();
                    let effective = requested & dmask;

                    let code_quota = ((blob.len() + 4096) as u64).max(16 * 1024);
                    let Ok(code_vol_id) = create_volume(pkgmgr::SLOT_FS_ADMIN_EP, code_quota) else {
                        return (pkgmgr::ERR_FS, 0, 0, 0);
                    };
                    if let Err(e) = write_code_volume(
                        code_vol_id,
                        blob,
                        manifest_len,
                        v.wasm,
                        v.asset,
                        &v.manifest.id,
                    ) {
                        uprintln!("[pkgmgr] Failed writing installed copy (err={e}); rolling back");
                        let _ = delete_volume(pkgmgr::SLOT_FS_ADMIN_EP, code_vol_id);
                        return (pkgmgr::ERR_FS, 0, 0, 0);
                    }

                    let data_quota = v.manifest.quota_bytes.max(16 * 1024);
                    let Ok(data_vol_id) = create_volume(pkgmgr::SLOT_FS_ADMIN_EP, data_quota) else {
                        let _ = delete_volume(pkgmgr::SLOT_FS_ADMIN_EP, code_vol_id);
                        return (pkgmgr::ERR_FS, 0, 0, 0);
                    };

                    let old_record = records[target_slot];
                    let mut new_rec = AppRecord::empty();
                    new_rec.installed = true;
                    new_rec.id_len = v.manifest.id.len() as u8;
                    new_rec.ver_len = v.manifest.version.len() as u8;
                    new_rec.data_vol_id = data_vol_id;
                    new_rec.code_vol_id = code_vol_id;
                    new_rec.granted_mask = effective;
                    new_rec.declared_mask = dmask;
                    new_rec.wasm_len = v.wasm.len() as u32;
                    new_rec.asset_len = v.asset.len() as u32;
                    new_rec.app_id[..v.manifest.id.len()].copy_from_slice(v.manifest.id.as_bytes());
                    new_rec.version[..v.manifest.version.len()]
                        .copy_from_slice(v.manifest.version.as_bytes());

                    records[target_slot] = new_rec;
                    let encoded = encode_registry(&records);
                    if write_file(pkgmgr::SLOT_SYS_VOL, fs::FS_SHM_VA, REG_FILE, &encoded).is_err() {
                        records[target_slot] = old_record;
                        let _ = delete_volume(pkgmgr::SLOT_FS_ADMIN_EP, data_vol_id);
                        let _ = delete_volume(pkgmgr::SLOT_FS_ADMIN_EP, code_vol_id);
                        return (pkgmgr::ERR_FS, 0, 0, 0);
                    }

                    if old_record.installed {
                        if old_record.data_vol_id != 0 {
                            let _ = delete_volume(pkgmgr::SLOT_FS_ADMIN_EP, old_record.data_vol_id);
                        }
                        if old_record.code_vol_id != 0 {
                            let _ = delete_volume(pkgmgr::SLOT_FS_ADMIN_EP, old_record.code_vol_id);
                        }
                    }

                    notify_panel(has_panel_notify);
                    uprintln!(
                        "[pkgmgr] Installed '{}' slot={} data_vol={} code_vol={} declared={:#x} granted={:#x} install_size={} B",
                        v.manifest.id,
                        target_slot,
                        data_vol_id,
                        code_vol_id,
                        dmask,
                        effective,
                        v.wasm.len() + v.asset.len()
                    );
                    (pkgmgr::OK, target_slot as u64, data_vol_id, u64::from(effective))
                })();

                if mapped_ext {
                    let _ = mem_unmap(pkgmgr::SLOT_SELF, pkgmgr::EXT_PKG_VA);
                }
                let _ = ipc_reply(reply_tuple.0, reply_tuple.1, reply_tuple.2, reply_tuple.3, CAP_NONE);
            }
            pkgmgr::LABEL_UNINSTALL_PKG => {
                let slot = msg.w0 as usize;
                if slot >= pkgmgr::MAX_APPS || !records[slot].installed {
                    let _ = ipc_reply(pkgmgr::ERR_NOT_INSTALLED, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let dvid = records[slot].data_vol_id;
                let cvid = records[slot].code_vol_id;
                if dvid != 0 {
                    let _ = delete_volume(pkgmgr::SLOT_FS_ADMIN_EP, dvid);
                }
                if cvid != 0 {
                    let _ = delete_volume(pkgmgr::SLOT_FS_ADMIN_EP, cvid);
                }
                records[slot] = AppRecord::empty();
                let encoded = encode_registry(&records);
                let _ = write_file(pkgmgr::SLOT_SYS_VOL, fs::FS_SHM_VA, REG_FILE, &encoded);
                notify_panel(has_panel_notify);

                let post = scan_stats(pkgmgr::SLOT_FS_ADMIN_EP).unwrap_or(fslib::FsStatsMsg {
                    allocated_blocks: 0,
                    hash_entries: 0,
                    volume_count: 0,
                    total_blocks: 0,
                });
                uprintln!(
                    "[pkgmgr] Uninstalled slot={slot} data_vol={dvid} code_vol={cvid} -> ZERO-RESIDUE stats: vols={} alloc_blks={} hash_entries={}",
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
                    installed_count(&records),
                    s.allocated_blocks,
                    s.hash_entries,
                    CAP_NONE,
                );
            }
            pkgmgr::LABEL_UPDATE_PERMS => {
                let slot = msg.w0 as usize;
                if slot >= pkgmgr::MAX_APPS || !records[slot].installed {
                    let _ = ipc_reply(pkgmgr::ERR_NOT_INSTALLED, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let prev = records[slot];
                let new_mask = (msg.w1 as u32) & prev.declared_mask;
                records[slot].granted_mask = new_mask;
                let encoded = encode_registry(&records);
                if write_file(pkgmgr::SLOT_SYS_VOL, fs::FS_SHM_VA, REG_FILE, &encoded).is_err() {
                    records[slot] = prev;
                    let _ = ipc_reply(pkgmgr::ERR_FS, 0, 0, 0, CAP_NONE);
                    continue;
                }
                notify_panel(has_panel_notify);
                uprintln!("[pkgmgr] Updated slot={slot} granted_mask -> {new_mask:#x}");
                let _ = ipc_reply(pkgmgr::OK, u64::from(new_mask), 0, 0, CAP_NONE);
            }
            pkgmgr::LABEL_GET_LAUNCH_INFO => {
                let slot = msg.w0 as usize;
                if slot >= pkgmgr::MAX_APPS || !records[slot].installed {
                    let _ = ipc_reply(pkgmgr::ERR_NOT_INSTALLED, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let r = records[slot];
                let _ = cap_drop(pkgmgr::SLOT_XFER_TMP);
                if (r.granted_mask & perm::STORAGE) != 0
                    && open_volume(pkgmgr::SLOT_FS_ADMIN_EP, r.data_vol_id, pkgmgr::SLOT_XFER_TMP)
                        .is_ok()
                {
                    let _ = ipc_reply(
                        pkgmgr::OK,
                        u64::from(r.granted_mask),
                        r.data_vol_id,
                        0,
                        pkgmgr::SLOT_XFER_TMP,
                    );
                    let _ = cap_drop(pkgmgr::SLOT_XFER_TMP);
                } else {
                    let _ = ipc_reply(pkgmgr::OK, u64::from(r.granted_mask), r.data_vol_id, 0, CAP_NONE);
                }
            }
            pkgmgr::LABEL_GET_PKG_BLOB => {
                let slot = msg.w0 as usize;
                if slot >= pkgmgr::MAX_APPS || !records[slot].installed || records[slot].code_vol_id == 0 {
                    let _ = ipc_reply(pkgmgr::ERR_NOT_INSTALLED, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let cvid = records[slot].code_vol_id;
                match load_installed_image(cvid) {
                    Ok((total_len, wasm_len, asset_len, id_buf, id_len)) => {
                        let _ = cap_drop(pkgmgr::SLOT_XFER_TMP);
                        if cap_derive(
                            pkgmgr::SLOT_XFER_IMG,
                            rights::READ | rights::MAP | rights::GRANT,
                            0,
                            pkgmgr::SLOT_XFER_TMP,
                        ) == 0
                        {
                            let id_str = core::str::from_utf8(&id_buf[..id_len]).unwrap_or("?");
                            uprintln!(
                                "[pkgmgr] Loaded installed image '{id_str}' from cowfs code_vol={cvid} ({total_len} B, wasm={wasm_len} B, asset={asset_len} B)"
                            );
                            let _ = ipc_reply(
                                pkgmgr::OK,
                                total_len,
                                u64::from(wasm_len),
                                u64::from(asset_len),
                                pkgmgr::SLOT_XFER_TMP,
                            );
                            let _ = cap_drop(pkgmgr::SLOT_XFER_TMP);
                        } else {
                            let _ = ipc_reply(pkgmgr::ERR_FS, 0, 0, 0, CAP_NONE);
                        }
                        let _ = cap_drop(pkgmgr::SLOT_XFER_IMG);
                    }
                    Err(e) => {
                        uprintln!("[pkgmgr] ERROR loading installed copy code_vol={cvid}: {e}");
                        let _ = ipc_reply(e, 0, 0, 0, CAP_NONE);
                    }
                }
            }
            _ => {
                let _ = ipc_reply(pkgmgr::ERR_INVALID_PKG, 0, 0, 0, CAP_NONE);
            }
        }
        let _ = cap_drop(pkgmgr::SLOT_EXT_PKG_TMP);
    }
}

user_entry!(pkgmgr_main);
