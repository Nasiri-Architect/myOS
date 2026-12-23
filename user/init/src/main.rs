// user/init/src/main.rs
#![no_std]
#![no_main]

//! Root orchestrator (v0.6.0, P1-7 + P1-8 + P1-9 + P1-10 + P1-11 + P1-12):
//! - Production builds start an empty desktop with only the OS Management panel.
//! - Sizes the display backbuffer dynamically for arbitrary resolutions (incl. >1920x1080)
//!   with safe fallback instead of asserting.
//! - Blocks on a kernel notification capability (`notify_wait`) instead of busy-looping.

use core::sync::atomic::{AtomicU32, Ordering};

#[cfg(feature = "p0-tests")]
use fslib::{
    bind_volume_shm, close_volume, create_volume, delete_volume, file_size, open_volume,
    read_file_at, scan_stats, write_file, write_file_at,
};
#[cfg(feature = "p0-tests")]
use userlib::{PKGSTORE_NAME_LEN, notify_signal, sys_idle_stats, wasm_host};
use userlib::{
    CAP_NONE, FramebufferInfo, blk, cap_derive, cap_drop, cap_grant, compositor, demo, display,
    ep_create, fs, input, ipc_call, mem_create, mem_map, mem_unmap, notif, notify_create,
    notify_wait, os_ctl, pci, perm, pkgmgr, portal, proc_kill, proc_spawn, rights, thread_create,
    timer_arm, uprintln, user_entry,
};

const EP_PCI: u32 = 30;
const EP_BLK: u32 = 31;
const SHM_BLK: u32 = 32;
const EP_FS: u32 = 33;
const EP_DISP: u32 = 35;
const EP_INPUT: u32 = 36;
const EP_COMP: u32 = 37;
const BACKBUF_SLOT: u32 = 38;
const EP_PORTAL: u32 = 39;
const EP_PKGMGR: u32 = 41;
#[cfg(feature = "p0-tests")]
const EP_TEST_PEER: u32 = 42;
#[cfg(feature = "p0-tests")]
const EP_TEST_PORTAL: u32 = 43;
#[cfg(feature = "p0-tests")]
const EP_TEST_WASM: u32 = 44;
const SLOT_OS_CTL_SHM: u32 = 45;
const SLOT_INIT_NOTIFY: u32 = 46;
const SLOT_INIT_NOTIFY_SEND: u32 = 47;

const PROC_PCI: u32 = 50;
const PROC_BLK: u32 = 51;
const PROC_COWFS: u32 = 52;
const PROC_DISP: u32 = 53;
const PROC_INPUT: u32 = 54;
const PROC_COMP: u32 = 55;
const PROC_PORTAL: u32 = 56;
const PROC_PKGMGR: u32 = 57;
const PROC_PANEL: u32 = 58;
const PROC_APP_BASE: u32 = 60;
const MAX_RUNNING_APPS: usize = 5;
#[cfg(feature = "p0-tests")]
const PROC_TEST_PEER: u32 = 65;
#[cfg(feature = "p0-tests")]
const PROC_TEST_PORTAL: u32 = 66;
#[cfg(feature = "p0-tests")]
const PROC_TEST_WASM: u32 = 67;

const TMP_BLK_MMIO: u32 = 70;
const TMP_BLK_IRQ: u32 = 71;
const TMP_VI_MMIO: u32 = 72;
const TMP_VI_IRQ: u32 = 73;
const TMP_CLIENT_EP: u32 = 74;
const TMP_APP_VOL: u32 = 75;
const TMP_PKG_BLOB: u32 = 76;
const TMP_PORTAL_APP_EP: u32 = 77;
const TMP_PORTAL_APPROVER: u32 = 78;
const TMP_PUBKEY: u32 = 79;
const TMP_FS_PKGSTORE_EP: u32 = 96;
const TMP_PKGMGR_META_SHM: u32 = 97;

#[cfg(feature = "p0-tests")]
const TMP_T_VOL_A: u32 = 80;
#[cfg(feature = "p0-tests")]
const TMP_T_SHM_A: u32 = 81;
#[cfg(feature = "p0-tests")]
const TMP_T_VOL_B: u32 = 82;
#[cfg(feature = "p0-tests")]
const TMP_T_SHM_B: u32 = 83;
#[cfg(feature = "p0-tests")]
const TMP_P_EP_A: u32 = 84;
#[cfg(feature = "p0-tests")]
const TMP_P_SHM_A: u32 = 85;
#[cfg(feature = "p0-tests")]
const TMP_P_EP_B: u32 = 86;
#[cfg(feature = "p0-tests")]
const TMP_P_SHM_B: u32 = 87;
#[cfg(feature = "p0-tests")]
const TMP_P_EP_C: u32 = 88;
#[cfg(feature = "p0-tests")]
const TMP_P_SHM_C: u32 = 89;

#[cfg(feature = "p0-tests")]
const TMP_OLD_EP: u32 = 90;
#[cfg(feature = "p0-tests")]
const TMP_OLD_SURF: u32 = 91;
#[cfg(feature = "p0-tests")]
const TMP_NEW_EP: u32 = 92;
#[cfg(feature = "p0-tests")]
const TMP_NEW_SURF: u32 = 93;
#[cfg(feature = "p0-tests")]
const TMP_TEST_APPROVER: u32 = 94;
#[cfg(feature = "p0-tests")]
const TMP_TEST_APPROVER_SHM: u32 = 95;
#[cfg(feature = "p0-tests")]
const TMP_TEST_PKGSTORE_SHM: u32 = 98;
#[cfg(feature = "p0-tests")]
const TMP_EVIL_MEM: u32 = 99;
#[cfg(feature = "p0-tests")]
const TMP_TEST_NOTIFY: u32 = 100;
#[cfg(feature = "p0-tests")]
const TMP_TEST_BIG_BUF: u32 = 101;

const FB_INFO_TMP_VA: u64 = 0x0000_0000_45FF_0000;
const PKGMGR_META_VA: u64 = 0x0000_0000_4600_0000;
#[cfg(feature = "p0-tests")]
const TEST_VA_A: u64 = 0x0000_0000_4700_0000;
#[cfg(feature = "p0-tests")]
const TEST_VA_B: u64 = 0x0000_0000_4710_0000;
#[cfg(feature = "p0-tests")]
const TEST_VA_C: u64 = 0x0000_0000_4720_0000;
#[cfg(feature = "p0-tests")]
const TEST_APPROVER_VA: u64 = 0x0000_0000_4730_0000;
#[cfg(feature = "p0-tests")]
const TEST_PKGSTORE_VA: u64 = 0x0000_0000_4740_0000;
#[cfg(feature = "p0-tests")]
const TEST_EVIL_VA: u64 = 0x0000_0000_4760_0000;
#[cfg(feature = "p0-tests")]
const TEST_BIG_VA: u64 = 0x0000_0000_4770_0000;
#[cfg(feature = "p0-tests")]
const TEST_SURF_VA_OLD: u64 = 0x0000_0000_5800_0000;
#[cfg(feature = "p0-tests")]
const TEST_SURF_VA_NEW: u64 = 0x0000_0000_5900_0000;

const INPUT_POLL_PERIOD_TICKS: u64 = 5; // 50 ms (20 Hz) periodic input poll while idle.

#[derive(Copy, Clone)]
struct RunningApp {
    active: bool,
    app_slot: u32,
    proc_slot: u32,
    comp_badge: u64,
    portal_badge: Option<u64>,
    granted_mask: u32,
    col: u16,
    row: u16,
    span_w: u16,
    span_h: u16,
}

impl RunningApp {
    const fn empty(idx: usize) -> Self {
        Self {
            active: false,
            app_slot: 0,
            proc_slot: PROC_APP_BASE + idx as u32,
            comp_badge: 0,
            portal_badge: None,
            granted_mask: 0,
            col: 5,
            row: 0,
            span_w: 4,
            span_h: 3,
        }
    }
}

fn alloc_backbuf_for_fb(fb_info_slot: u32, dst_slot: u32) -> u64 {
    let mut desired_pages = compositor::CLIENT_SURFACE_MAX_PAGES;
    let mut fb_w = 0u32;
    let mut fb_h = 0u32;
    if mem_map(demo::INIT_SLOT_SELF, fb_info_slot, FB_INFO_TMP_VA, rights::READ) == 0 {
        let fb = unsafe { *(FB_INFO_TMP_VA as *const FramebufferInfo) };
        let _ = mem_unmap(demo::INIT_SLOT_SELF, FB_INFO_TMP_VA);
        fb_w = fb.width;
        fb_h = fb.height;
        let bytes = (fb.stride as u64)
            .saturating_mul(fb.height as u64)
            .saturating_mul(4);
        desired_pages = bytes
            .div_ceil(4096)
            .max(1)
            .min(compositor::BACKBUF_MAX_PAGES);
    }
    for cand in [desired_pages, 8192, 4096, 2048, 1024] {
        let p = cand.min(desired_pages);
        if p > 0 && mem_create(p, dst_slot) == 0 {
            uprintln!(
                "[init] Backbuffer allocated: {} pages ({} KiB) for {}x{}",
                p,
                p * 4,
                fb_w,
                fb_h
            );
            return p;
        }
    }
    uprintln!("[init] ERROR: failed allocating backbuffer for {}x{}", fb_w, fb_h);
    0
}

fn bind_pkgmgr_meta_shm(ep_pkgmgr: u32) -> bool {
    let _ = cap_drop(TMP_PKGMGR_META_SHM);
    let Ok(r) = ipc_call(
        ep_pkgmgr,
        pkgmgr::LABEL_GET_META_SHM,
        0,
        0,
        0,
        CAP_NONE,
        TMP_PKGMGR_META_SHM,
    ) else {
        return false;
    };
    if r.label != pkgmgr::OK || !r.cap_transferred {
        return false;
    }
    mem_map(
        demo::INIT_SLOT_SELF,
        TMP_PKGMGR_META_SHM,
        PKGMGR_META_VA,
        rights::READ | rights::WRITE,
    ) == 0
}

#[cfg(any(feature = "p0-tests", feature = "demo-scenario"))]
fn stage_pkgmgr_name(name: &str) -> u64 {
    let n = name.len().min(pkgmgr::MAX_NAME_LEN);
    unsafe {
        core::ptr::write_bytes(PKGMGR_META_VA as *mut u8, 0, pkgmgr::MAX_NAME_LEN);
        core::ptr::copy_nonoverlapping(name.as_ptr(), PKGMGR_META_VA as *mut u8, n);
    }
    n as u64
}

fn read_listed_app_entry(idx: usize) -> (u32, [u8; pkgmgr::MAX_APP_ID_LEN], usize) {
    let off = idx * pkgmgr::APP_ENTRY_SIZE;
    let base = (PKGMGR_META_VA as *const u8).wrapping_add(off);
    let mut slot_b = [0u8; 4];
    let mut id_len_b = [0u8; 4];
    let mut id_buf = [0u8; pkgmgr::MAX_APP_ID_LEN];
    unsafe {
        core::ptr::copy_nonoverlapping(base, slot_b.as_mut_ptr(), 4);
        core::ptr::copy_nonoverlapping(base.add(40), id_len_b.as_mut_ptr(), 4);
        let id_len = (u32::from_le_bytes(id_len_b) as usize).min(pkgmgr::MAX_APP_ID_LEN);
        core::ptr::copy_nonoverlapping(base.add(48), id_buf.as_mut_ptr(), id_len);
        (u32::from_le_bytes(slot_b), id_buf, id_len)
    }
}

fn lookup_app_id(ep_pkgmgr: u32, target_slot: u32, out: &mut [u8; pkgmgr::MAX_APP_ID_LEN]) -> usize {
    if let Ok(list) = ipc_call(ep_pkgmgr, pkgmgr::LABEL_LIST_APPS, 0, 0, 0, CAP_NONE, CAP_NONE) {
        if list.label == pkgmgr::OK {
            for i in 0..(list.w0 as usize) {
                let (slot, id_buf, id_len) = read_listed_app_entry(i);
                if slot == target_slot {
                    *out = id_buf;
                    return id_len;
                }
            }
        }
    }
    0
}

#[allow(clippy::too_many_arguments)]
fn launch_wasm_app(
    ep_pkgmgr: u32,
    ep_comp: u32,
    ep_portal: u32,
    app_slot: u32,
    app_id: &str,
    proc_slot: u32,
    col: u16,
    row: u16,
    span_w: u16,
    span_h: u16,
    focus: u64,
) -> Option<(u64, Option<u64>, u32)> {
    let _ = cap_drop(TMP_APP_VOL);
    let _ = cap_drop(TMP_PKG_BLOB);
    let _ = cap_drop(TMP_CLIENT_EP);
    let _ = cap_drop(TMP_PORTAL_APP_EP);
    let _ = cap_drop(TMP_PUBKEY);

    let linfo = ipc_call(ep_pkgmgr, pkgmgr::LABEL_GET_LAUNCH_INFO, app_slot as u64, 0, 0, CAP_NONE, TMP_APP_VOL).ok()?;
    if linfo.label != pkgmgr::OK {
        return None;
    }
    let granted = linfo.w0 as u32;
    let has_vol = linfo.cap_transferred;

    let pblob = ipc_call(ep_pkgmgr, pkgmgr::LABEL_GET_PKG_BLOB, app_slot as u64, 0, 0, CAP_NONE, TMP_PKG_BLOB).ok()?;
    if pblob.label != pkgmgr::OK || !pblob.cap_transferred {
        return None;
    }
    let pkg_len = pblob.w0;

    let pkrep = ipc_call(ep_pkgmgr, pkgmgr::LABEL_GET_PUBKEY, 0, 0, 0, CAP_NONE, TMP_PUBKEY).ok()?;
    if pkrep.label != pkgmgr::OK || !pkrep.cap_transferred {
        let _ = cap_drop(TMP_APP_VOL);
        let _ = cap_drop(TMP_PKG_BLOB);
        return None;
    }

    let reg = ipc_call(
        ep_comp,
        compositor::LABEL_REGISTER_CLIENT,
        compositor::pack_rect_u16(col, row, span_w, span_h),
        0,
        focus,
        CAP_NONE,
        TMP_CLIENT_EP,
    )
    .ok()?;
    if reg.label != 0 || !reg.cap_transferred {
        let _ = cap_drop(TMP_APP_VOL);
        let _ = cap_drop(TMP_PKG_BLOB);
        let _ = cap_drop(TMP_PUBKEY);
        return None;
    }
    let comp_badge = reg.w0;
    let mut portal_badge: Option<u64> = None;

    let (e, s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 7, 4096, proc_slot, rights::READ).ok()?;

    assert_eq!(cap_grant(proc_slot, TMP_CLIENT_EP, 1, rights::SEND | rights::DERIVE | rights::GRANT, 0), 0);
    assert_eq!(cap_grant(proc_slot, TMP_PKG_BLOB, 2, rights::READ | rights::MAP, 0), 0);
    assert_eq!(cap_grant(proc_slot, TMP_PUBKEY, 9, rights::READ | rights::MAP, 0), 0);
    if has_vol && (granted & perm::STORAGE) != 0 {
        let _ = cap_grant(proc_slot, TMP_APP_VOL, 3, rights::SEND | rights::DERIVE | rights::GRANT, 0);
    }
    if (granted & perm::PORTAL) != 0 {
        let (pw0, pw1, pw2) = portal::pack_app_id(app_id);
        if let Ok(pr) = ipc_call(ep_portal, portal::LABEL_REGISTER_CLIENT, pw0, pw1, pw2, CAP_NONE, TMP_PORTAL_APP_EP) {
            if pr.label == 0 && pr.cap_transferred {
                portal_badge = Some(pr.w0);
                let _ = cap_grant(proc_slot, TMP_PORTAL_APP_EP, 5, rights::SEND | rights::DERIVE | rights::GRANT, 0);
            }
        }
    }
    let _ = cap_drop(TMP_APP_VOL);
    let _ = cap_drop(TMP_PKG_BLOB);
    let _ = cap_drop(TMP_CLIENT_EP);
    let _ = cap_drop(TMP_PORTAL_APP_EP);
    let _ = cap_drop(TMP_PUBKEY);

    let arg0 = (granted as u64) | (pkg_len << 32);
    let _ = thread_create(proc_slot, e, s, arg0, 1).ok()?;
    Some((comp_badge, portal_badge, granted))
}

fn start_running_app(
    running: &mut [RunningApp; MAX_RUNNING_APPS],
    app_slot: u32,
    layout: Option<(u16, u16, u16, u16)>,
) -> Result<u32, u64> {
    if let Some(existing) = running.iter().find(|r| r.active && r.app_slot == app_slot) {
        return Ok(existing.granted_mask);
    }
    let Some(idx) = running.iter().position(|r| !r.active) else {
        return Err(os_ctl::ERR_FULL);
    };
    let mut id_buf = [0u8; pkgmgr::MAX_APP_ID_LEN];
    let id_len = lookup_app_id(EP_PKGMGR, app_slot, &mut id_buf);
    let app_id = core::str::from_utf8(&id_buf[..id_len]).unwrap_or("app");
    let (col, row, sw, sh) = layout.unwrap_or_else(|| {
        (5 + ((idx as u16) % 3) * 3, ((idx as u16) / 3) * 3, 3, 3)
    });
    let proc_slot = PROC_APP_BASE + idx as u32;
    let _ = cap_drop(proc_slot);
    let Some((comp_b, portal_b, granted)) =
        launch_wasm_app(EP_PKGMGR, EP_COMP, EP_PORTAL, app_slot, app_id, proc_slot, col, row, sw, sh, 0)
    else {
        return Err(os_ctl::ERR_FAILED);
    };
    running[idx] = RunningApp {
        active: true,
        app_slot,
        proc_slot,
        comp_badge: comp_b,
        portal_badge: portal_b,
        granted_mask: granted,
        col,
        row,
        span_w: sw,
        span_h: sh,
    };
    Ok(granted)
}

fn stop_running_app(running: &mut [RunningApp; MAX_RUNNING_APPS], app_slot: u32) -> Option<(u16, u16, u16, u16)> {
    let idx = running.iter().position(|r| r.active && r.app_slot == app_slot)?;
    let r = running[idx];
    let _ = proc_kill(r.proc_slot, -9);
    let _ = cap_drop(r.proc_slot);
    let _ = ipc_call(EP_COMP, compositor::LABEL_REMOVE_CLIENT, r.comp_badge, 0, 0, CAP_NONE, CAP_NONE);
    if let Some(pb) = r.portal_badge {
        let _ = ipc_call(EP_PORTAL, portal::LABEL_UNREGISTER_CLIENT, pb, 0, 0, CAP_NONE, CAP_NONE);
    }
    running[idx] = RunningApp::empty(idx);
    Some((r.col, r.row, r.span_w, r.span_h))
}

fn handle_os_ctl_cmd(
    running: &mut [RunningApp; MAX_RUNNING_APPS],
    cmd: u32,
    arg0: u64,
    arg1: u64,
) -> (u64, u64, u64) {
    match cmd {
        os_ctl::CMD_APP_LAUNCH => match start_running_app(running, arg0 as u32, None) {
            Ok(granted) => (os_ctl::OK, u64::from(granted), 0),
            Err(e) => (e, 0, 0),
        },
        os_ctl::CMD_APP_UNINSTALL => {
            let slot = arg0 as u32;
            let _ = stop_running_app(running, slot);
            match ipc_call(EP_PKGMGR, pkgmgr::LABEL_UNINSTALL_PKG, slot as u64, 0, 0, CAP_NONE, CAP_NONE) {
                Ok(r) if r.label == pkgmgr::OK => (os_ctl::OK, r.w0, r.w1),
                _ => (os_ctl::ERR_FAILED, 0, 0),
            }
        }
        os_ctl::CMD_APP_APPLY_PERMS => {
            let slot = arg0 as u32;
            let new_mask = arg1;
            let Ok(rep) = ipc_call(EP_PKGMGR, pkgmgr::LABEL_UPDATE_PERMS, slot as u64, new_mask, 0, CAP_NONE, CAP_NONE) else {
                return (os_ctl::ERR_FAILED, 0, 0);
            };
            if rep.label != pkgmgr::OK {
                return (os_ctl::ERR_FAILED, 0, 0);
            }
            let effective = rep.w0;
            let mut restarted = 0u64;
            if let Some(prev_layout) = stop_running_app(running, slot) {
                if start_running_app(running, slot, Some(prev_layout)).is_ok() {
                    restarted = 1;
                }
            }
            (os_ctl::OK, effective, restarted)
        }
        os_ctl::CMD_SET_GRID => {
            let cols = arg0.clamp(2, 32);
            let rows = arg1.clamp(2, 24);
            match ipc_call(EP_COMP, compositor::LABEL_SET_GRID, cols, rows, 0, CAP_NONE, CAP_NONE) {
                Ok(r) if r.label == compositor::ERR_OK => (os_ctl::OK, cols, rows),
                _ => (os_ctl::ERR_FAILED, 0, 0),
            }
        }
        os_ctl::CMD_SET_KBD_LAYOUT => {
            let layout = if arg0 == input::LAYOUT_FA {
                input::LAYOUT_FA
            } else {
                input::LAYOUT_US
            };
            match ipc_call(EP_INPUT, input::LABEL_SET_LAYOUT, layout, 0, 0, CAP_NONE, CAP_NONE) {
                Ok(r) => (os_ctl::OK, r.w0, 0),
                Err(_) => (os_ctl::ERR_FAILED, 0, 0),
            }
        }
        os_ctl::CMD_APP_STATUS => {
            let slot = arg0 as u32;
            if let Some(r) = running.iter().find(|r| r.active && r.app_slot == slot) {
                (os_ctl::OK, 1, u64::from(r.granted_mask))
            } else {
                (os_ctl::OK, 0, 0)
            }
        }
        _ => (os_ctl::ERR_FAILED, 0, 0),
    }
}

fn poll_os_ctl_mailbox(running: &mut [RunningApp; MAX_RUNNING_APPS]) {
    let mb = os_ctl::INIT_SHM_VA as *mut os_ctl::Mailbox;
    unsafe {
        let state = &*(core::ptr::addr_of!((*mb).state) as *const AtomicU32);
        if state.load(Ordering::Acquire) == os_ctl::STATE_PENDING {
            let cmd = (*mb).cmd;
            let arg0 = (*mb).arg0;
            let arg1 = (*mb).arg1;
            let (st, r0, r1) = handle_os_ctl_cmd(running, cmd, arg0, arg1);
            (*mb).status = st;
            (*mb).res0 = r0;
            (*mb).res1 = r1;
            state.store(os_ctl::STATE_DONE, Ordering::Release);
        }
    }
}

#[cfg(feature = "p0-tests")]
fn sleep_ticks(ticks: u64) {
    let _ = cap_drop(TMP_TEST_NOTIFY);
    assert_eq!(notify_create(TMP_TEST_NOTIFY), 0);
    assert_eq!(timer_arm(TMP_TEST_NOTIFY, 1, ticks, 0), 0);
    let _ = notify_wait(TMP_TEST_NOTIFY);
    let _ = cap_drop(TMP_TEST_NOTIFY);
}

#[cfg(feature = "p0-tests")]
fn run_p1_10_idle_and_timer_test() {
    let _ = cap_drop(TMP_TEST_NOTIFY);
    assert_eq!(notify_create(TMP_TEST_NOTIFY), 0);

    assert_eq!(notify_signal(TMP_TEST_NOTIFY, 0x5), 0);
    assert_eq!(notify_signal(TMP_TEST_NOTIFY, 0xA), 0);
    let got_bits = notify_wait(TMP_TEST_NOTIFY).unwrap();
    let notif_ok = got_bits == 0xF;

    let (t0, _, _) = sys_idle_stats().unwrap();
    assert_eq!(timer_arm(TMP_TEST_NOTIFY, 0x10, 5, 0), 0);
    let b_timer = notify_wait(TMP_TEST_NOTIFY).unwrap();
    let (t1, _, _) = sys_idle_stats().unwrap();
    let timer_ok = b_timer == 0x10 && t1.saturating_sub(t0) >= 5;

    assert_eq!(timer_arm(TMP_TEST_NOTIFY, 0x20, 2, 0), 0);
    assert_eq!(timer_arm(TMP_TEST_NOTIFY, 0, 0, 0), 0);
    assert_eq!(timer_arm(TMP_TEST_NOTIFY, 0x40, 6, 0), 0);
    let b_cancel = notify_wait(TMP_TEST_NOTIFY).unwrap();
    let cancel_ok = b_cancel == 0x40;

    let _ = ipc_call(EP_COMP, compositor::LABEL_TICK, 0, 0, 0, CAP_NONE, CAP_NONE);
    let _ = timer_arm(TMP_TEST_NOTIFY, 1, 20, 0);
    let _ = notify_wait(TMP_TEST_NOTIFY);
    let _ = ipc_call(EP_COMP, compositor::LABEL_TICK, 0, 0, 0, CAP_NONE, CAP_NONE);

    let (st0, idle0, total0) = sys_idle_stats().unwrap();
    assert_eq!(timer_arm(TMP_TEST_NOTIFY, 0x80, 100, 0), 0);
    let _ = notify_wait(TMP_TEST_NOTIFY);
    let (st1, idle1, total1) = sys_idle_stats().unwrap();

    let dt = total1.saturating_sub(total0).max(1);
    let didle = idle1.saturating_sub(idle0).min(dt);
    let busy_permille = ((dt - didle).saturating_mul(1000)) / dt;
    let idle_permille = 1000u64.saturating_sub(busy_permille);
    uprintln!(
        "[test:p1-10] idle desktop 1s: ticks={} idle={}.{}% busy={}.{}%",
        st1.saturating_sub(st0),
        idle_permille / 10,
        idle_permille % 10,
        busy_permille / 10,
        busy_permille % 10,
    );

    let _ = cap_drop(TMP_TEST_NOTIFY);
    let ok = notif_ok && timer_ok && cancel_ok && busy_permille < 20;
    uprintln!(
        "[test:p1-10] notifications + timers + idle desktop <2% CPU: {}",
        if ok { "PASS" } else { "FAIL" }
    );
    assert!(ok);
}

#[cfg(feature = "p0-tests")]
fn run_p1_11_chunked_fs_test(ep_fs: u32) {
    const BIG_PAGES: u64 = 50; // 200 KiB (> 3x fs::MAX_DATA_LEN = 65,472 B).
    const BIG_LEN: usize = (BIG_PAGES as usize) * 4096;
    const PATCH_OFF: usize = 65_400; // Spans both chunk boundary (65,472) and block boundary (65,536).
    const PATCH_LEN: usize = 200;
    const TRUNC_LEN: usize = 70_000;

    let pattern = |i: usize| ((i.wrapping_mul(31)) ^ (i >> 8)) as u8;

    let base = scan_stats(ep_fs).expect("p1-11 base scan_stats");
    let _ = cap_drop(TMP_TEST_BIG_BUF);
    assert_eq!(mem_create(BIG_PAGES, TMP_TEST_BIG_BUF), 0);
    assert_eq!(
        mem_map(demo::INIT_SLOT_SELF, TMP_TEST_BIG_BUF, TEST_BIG_VA, rights::READ | rights::WRITE),
        0
    );
    let big = unsafe { core::slice::from_raw_parts_mut(TEST_BIG_VA as *mut u8, BIG_LEN) };
    for (i, b) in big.iter_mut().enumerate() {
        *b = pattern(i);
    }

    let vid = create_volume(ep_fs, 512 * 1024).expect("p1-11 create vol");
    open_volume(ep_fs, vid, TMP_T_VOL_A).expect("p1-11 open vol");
    bind_volume_shm(TMP_T_VOL_A, TMP_T_SHM_A, TEST_VA_A).expect("p1-11 bind shm");

    let write_ok = write_file(TMP_T_VOL_A, TEST_VA_A, "large.bin", big).is_ok();
    let size_ok = file_size(TMP_T_VOL_A, TEST_VA_A, "large.bin") == Ok(BIG_LEN as u64);

    let patch = [0xA5u8; PATCH_LEN];
    let patch_ok =
        write_file_at(TMP_T_VOL_A, TEST_VA_A, "large.bin", PATCH_OFF as u64, &patch, false)
            == Ok(BIG_LEN as u64);

    big.fill(0);
    let read_res = read_file_at(TMP_T_VOL_A, TEST_VA_A, "large.bin", 0, big);
    let mut content_ok = matches!(read_res, Ok((n, total)) if n == BIG_LEN && total == BIG_LEN as u64);
    if content_ok {
        for (i, &b) in big.iter().enumerate() {
            let want = if i >= PATCH_OFF && i < PATCH_OFF + PATCH_LEN {
                0xA5
            } else {
                pattern(i)
            };
            if b != want {
                content_ok = false;
                break;
            }
        }
    }

    let mut eof_buf = [0u8; 16];
    let eof_ok = read_file_at(TMP_T_VOL_A, TEST_VA_A, "large.bin", 300_000, &mut eof_buf)
        == Ok((0, BIG_LEN as u64));

    let over_buf = [0x5Au8; 4096];
    let quota_ok = write_file_at(TMP_T_VOL_A, TEST_VA_A, "large.bin", 510 * 1024, &over_buf, false)
        == Err(fs::FS_ERR_QUOTA)
        && file_size(TMP_T_VOL_A, TEST_VA_A, "large.bin") == Ok(BIG_LEN as u64);

    let trunc_ok = write_file_at(TMP_T_VOL_A, TEST_VA_A, "large.bin", TRUNC_LEN as u64, &[], true)
        == Ok(TRUNC_LEN as u64)
        && file_size(TMP_T_VOL_A, TEST_VA_A, "large.bin") == Ok(TRUNC_LEN as u64);

    big[..TRUNC_LEN].fill(0);
    let trunc_read = read_file_at(TMP_T_VOL_A, TEST_VA_A, "large.bin", 0, &mut big[..TRUNC_LEN]);
    let mut trunc_content_ok =
        matches!(trunc_read, Ok((n, total)) if n == TRUNC_LEN && total == TRUNC_LEN as u64);
    if trunc_content_ok {
        for (i, &b) in big[..TRUNC_LEN].iter().enumerate() {
            let want = if i >= PATCH_OFF && i < PATCH_OFF + PATCH_LEN {
                0xA5
            } else {
                pattern(i)
            };
            if b != want {
                trunc_content_ok = false;
                break;
            }
        }
    }

    let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_VA_A);
    let _ = close_volume(TMP_T_VOL_A);
    let _ = cap_drop(TMP_T_SHM_A);
    let _ = cap_drop(TMP_T_VOL_A);
    let _ = delete_volume(ep_fs, vid);
    let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_BIG_VA);
    let _ = cap_drop(TMP_TEST_BIG_BUF);

    let after = scan_stats(ep_fs).expect("p1-11 after scan_stats");
    let zero_residue = after.volume_count == base.volume_count
        && after.allocated_blocks == base.allocated_blocks
        && after.hash_entries == base.hash_entries;

    let ok = write_ok
        && size_ok
        && patch_ok
        && content_ok
        && eof_ok
        && quota_ok
        && trunc_ok
        && trunc_content_ok
        && zero_residue;
    uprintln!(
        "[test:p1-11] chunked/offset read/write (>64 KiB, unaligned, patch, truncate, quota, zero-residue): {}",
        if ok { "PASS" } else { "FAIL" }
    );
    assert!(ok);
}

#[cfg(feature = "p0-tests")]
fn run_p1_12_compositor_clients_and_surfaces_test(ep_comp: u32, ep_disp: u32) {
    let dinfo = ipc_call(ep_disp, display::LABEL_INFO, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let sw = dinfo.w0;
    let sh = dinfo.w1;

    // `os-panel` already holds 1 of the `MAX_CLIENTS` slots.
    let extra = compositor::MAX_CLIENTS - 1;
    let mut ok = compositor::MAX_CLIENTS >= 32;

    for _round in 0..2 {
        let mut badges = [0u64; compositor::MAX_CLIENTS];
        let mut registered = 0usize;

        for i in 0..extra {
            let col = (i % 16) as u16;
            let row = (i / 16) as u16;
            let _ = cap_drop(TMP_OLD_EP);
            let _ = cap_drop(TMP_OLD_SURF);
            let Ok(r) = ipc_call(
                ep_comp,
                compositor::LABEL_REGISTER_CLIENT,
                compositor::pack_rect_u16(col, row, 1, 1),
                0,
                0,
                CAP_NONE,
                TMP_OLD_EP,
            ) else {
                ok = false;
                break;
            };
            if r.label != compositor::ERR_OK || !r.cap_transferred || r.w1 >= sw || r.w2 >= sh {
                ok = false;
                let _ = cap_drop(TMP_OLD_EP);
                break;
            }
            badges[i] = r.w0;
            registered += 1;

            let Ok(p) = ipc_call(TMP_OLD_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, TMP_OLD_SURF) else {
                ok = false;
                let _ = cap_drop(TMP_OLD_EP);
                break;
            };
            if p.label != compositor::EV_RESIZE || !p.cap_transferred || p.w0 != r.w1 || p.w1 != r.w2 {
                ok = false;
                let _ = cap_drop(TMP_OLD_SURF);
                let _ = cap_drop(TMP_OLD_EP);
                break;
            }
            if mem_map(demo::INIT_SLOT_SELF, TMP_OLD_SURF, TEST_SURF_VA_OLD, rights::READ | rights::WRITE) != 0 {
                ok = false;
                let _ = cap_drop(TMP_OLD_SURF);
                let _ = cap_drop(TMP_OLD_EP);
                break;
            }
            let magic = 0x0010_0000u32 + (i as u32);
            unsafe {
                (TEST_SURF_VA_OLD as *mut u32).write(magic);
                if (TEST_SURF_VA_OLD as *const u32).read() != magic {
                    ok = false;
                }
            }
            let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_SURF_VA_OLD);
            let _ = cap_drop(TMP_OLD_SURF);
            let _ = cap_drop(TMP_OLD_EP);
        }

        if registered != extra {
            ok = false;
        }

        // 33rd client must be rejected cleanly when all 32 slots are occupied.
        let _ = cap_drop(TMP_OLD_EP);
        let overflow = ipc_call(
            ep_comp,
            compositor::LABEL_REGISTER_CLIENT,
            compositor::pack_rect_u16(0, 0, 1, 1),
            0,
            0,
            CAP_NONE,
            TMP_OLD_EP,
        );
        if !matches!(overflow, Ok(r) if r.label != compositor::ERR_OK) {
            ok = false;
        }
        let _ = cap_drop(TMP_OLD_EP);

        for &b in badges.iter().take(registered) {
            let _ = ipc_call(ep_comp, compositor::LABEL_REMOVE_CLIENT, b, 0, 0, CAP_NONE, CAP_NONE);
        }
    }

    uprintln!(
        "[test:p1-12] compositor MAX_CLIENTS>=32 + exact-size surfaces + free on removal + full reject: {}",
        if ok { "PASS" } else { "FAIL" }
    );
    assert!(ok);
}

#[cfg(feature = "p0-tests")]
fn load_pkg_from_pkgstore_for_test(ep_fs: u32, target_name: &str, dst_mem_slot: u32, map_va: u64) -> Option<usize> {
    let _ = cap_drop(TMP_FS_PKGSTORE_EP);
    let _ = cap_drop(TMP_TEST_PKGSTORE_SHM);
    if cap_derive(ep_fs, rights::SEND, fs::BADGE_PKGSTORE, TMP_FS_PKGSTORE_EP) != 0 {
        return None;
    }
    let sh = ipc_call(TMP_FS_PKGSTORE_EP, fs::LABEL_PKGSTORE_GET_SHM, 0, 0, 0, CAP_NONE, TMP_TEST_PKGSTORE_SHM).ok()?;
    if sh.label != fs::FS_OK || !sh.cap_transferred {
        let _ = cap_drop(TMP_FS_PKGSTORE_EP);
        return None;
    }
    if mem_map(demo::INIT_SLOT_SELF, TMP_TEST_PKGSTORE_SHM, TEST_PKGSTORE_VA, rights::READ) != 0 {
        let _ = cap_drop(TMP_TEST_PKGSTORE_SHM);
        let _ = cap_drop(TMP_FS_PKGSTORE_EP);
        return None;
    }
    let list = ipc_call(TMP_FS_PKGSTORE_EP, fs::LABEL_PKGSTORE_LIST, 0, 0, 0, CAP_NONE, CAP_NONE).ok()?;
    let mut found: Option<(usize, usize)> = None;
    if list.label == fs::FS_OK {
        let base = TEST_PKGSTORE_VA as *const u8;
        for i in 0..(list.w0 as usize) {
            let off = i * fs::PKGSTORE_LIST_ENTRY_SIZE;
            let nb = unsafe { core::slice::from_raw_parts(base.add(off), PKGSTORE_NAME_LEN) };
            let nl = nb.iter().position(|&b| b == 0).unwrap_or(PKGSTORE_NAME_LEN);
            if nb[..nl] == *target_name.as_bytes() {
                let mut sz_b = [0u8; 8];
                unsafe { core::ptr::copy_nonoverlapping(base.add(off + 32), sz_b.as_mut_ptr(), 8); }
                found = Some((i, u64::from_le_bytes(sz_b) as usize));
                break;
            }
        }
    }
    let mut result = None;
    if let Some((idx, size)) = found {
        let pages = (size as u64).div_ceil(4096).max(1);
        let _ = cap_drop(dst_mem_slot);
        if mem_create(pages, dst_mem_slot) == 0
            && mem_map(demo::INIT_SLOT_SELF, dst_mem_slot, map_va, rights::READ | rights::WRITE) == 0
        {
            let mut cur = 0usize;
            let mut ok = true;
            while cur < size {
                let req = (size - cur).min(fs::SHM_BYTES as usize);
                let Ok(rr) = ipc_call(
                    TMP_FS_PKGSTORE_EP,
                    fs::LABEL_PKGSTORE_READ,
                    idx as u64,
                    cur as u64,
                    req as u64,
                    CAP_NONE,
                    CAP_NONE,
                ) else {
                    ok = false;
                    break;
                };
                if rr.label != fs::FS_OK || rr.w0 == 0 {
                    ok = false;
                    break;
                }
                let got = (rr.w0 as usize).min(size - cur);
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        TEST_PKGSTORE_VA as *const u8,
                        (map_va as *mut u8).add(cur),
                        got,
                    );
                }
                cur += got;
            }
            let _ = mem_unmap(demo::INIT_SLOT_SELF, map_va);
            if ok {
                result = Some(size);
            } else {
                let _ = cap_drop(dst_mem_slot);
            }
        }
    }
    let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_PKGSTORE_VA);
    let _ = cap_drop(TMP_TEST_PKGSTORE_SHM);
    let _ = cap_drop(TMP_FS_PKGSTORE_EP);
    result
}

#[cfg(feature = "p0-tests")]
fn run_p0_1_cowfs_shm_isolation_test(ep_fs: u32) {
    let va = create_volume(ep_fs, 32 * 1024).expect("p0-1 create vol A");
    let vb = create_volume(ep_fs, 32 * 1024).expect("p0-1 create vol B");
    open_volume(ep_fs, va, TMP_T_VOL_A).expect("p0-1 open vol A");
    open_volume(ep_fs, vb, TMP_T_VOL_B).expect("p0-1 open vol B");
    bind_volume_shm(TMP_T_VOL_A, TMP_T_SHM_A, TEST_VA_A).expect("p0-1 shm A");
    bind_volume_shm(TMP_T_VOL_B, TMP_T_SHM_B, TEST_VA_B).expect("p0-1 shm B");

    let secret_a = b"SECRET_VOL_A_OK!";
    let poison_b = b"POISON_VOL_B_999";
    let name = b"check.txt";
    unsafe {
        let a = TEST_VA_A as *mut u8;
        core::ptr::copy_nonoverlapping(name.as_ptr(), a.add(fs::NAME_OFF), name.len());
        core::ptr::copy_nonoverlapping(secret_a.as_ptr(), a.add(fs::DATA_OFF), secret_a.len());
        let b = TEST_VA_B as *mut u8;
        core::ptr::copy_nonoverlapping(name.as_ptr(), b.add(fs::NAME_OFF), name.len());
        core::ptr::copy_nonoverlapping(poison_b.as_ptr(), b.add(fs::DATA_OFF), poison_b.len());
    }
    let wr = ipc_call(TMP_T_VOL_A, fs::LABEL_VOL_WRITE, name.len() as u64, secret_a.len() as u64, 0, CAP_NONE, CAP_NONE).unwrap();
    assert_eq!(wr.label, fs::FS_OK);
    let rd = ipc_call(TMP_T_VOL_A, fs::LABEL_VOL_READ, name.len() as u64, 64, 0, CAP_NONE, CAP_NONE).unwrap();
    assert_eq!(rd.label, fs::FS_OK);
    let mut got_a = [0u8; 16];
    unsafe { core::ptr::copy_nonoverlapping((TEST_VA_A as *const u8).add(fs::DATA_OFF), got_a.as_mut_ptr(), 16); }
    let fs_pass = &got_a == secret_a;
    uprintln!("[test:p0-1] cowfs per-client SHM isolation: {}", if fs_pass { "PASS" } else { "FAIL" });
    let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_VA_A);
    let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_VA_B);
    let _ = close_volume(TMP_T_VOL_A);
    let _ = close_volume(TMP_T_VOL_B);
    let _ = cap_drop(TMP_T_SHM_A);
    let _ = cap_drop(TMP_T_SHM_B);
    let _ = cap_drop(TMP_T_VOL_A);
    let _ = cap_drop(TMP_T_VOL_B);
    let _ = delete_volume(ep_fs, va);
    let _ = delete_volume(ep_fs, vb);
    assert!(fs_pass);
}

#[cfg(feature = "p0-tests")]
fn run_p0_3_portal_security_and_p0_1_portal_shm_tests(live_ep_portal: u32) {
    let (a0, a1, a2) = portal::pack_app_id("org.myos.probe");
    let ra = ipc_call(live_ep_portal, portal::LABEL_REGISTER_CLIENT, a0, a1, a2, CAP_NONE, TMP_P_EP_A).unwrap();
    assert!(ra.label == portal::ERR_OK && ra.cap_transferred);
    let live_badge_a = ra.w0;

    let app_approve = ipc_call(TMP_P_EP_A, portal::LABEL_APPROVE, live_badge_a, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let app_status = ipc_call(TMP_P_EP_A, portal::LABEL_STATUS, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let app_list = ipc_call(TMP_P_EP_A, portal::LABEL_LIST_CLIENTS, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let init_approve = ipc_call(live_ep_portal, portal::LABEL_APPROVE, live_badge_a, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let init_deny = ipc_call(live_ep_portal, portal::LABEL_DENY, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let init_status = ipc_call(live_ep_portal, portal::LABEL_STATUS, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let init_list = ipc_call(live_ep_portal, portal::LABEL_LIST_CLIENTS, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let init_shm = ipc_call(live_ep_portal, portal::LABEL_GET_APPROVER_SHM, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();

    let sep_ok = app_approve.label == portal::ERR_FORBIDDEN
        && app_status.label == portal::ERR_FORBIDDEN
        && app_list.label == portal::ERR_FORBIDDEN
        && init_approve.label == portal::ERR_FORBIDDEN
        && init_deny.label == portal::ERR_FORBIDDEN
        && init_status.label == portal::ERR_FORBIDDEN
        && init_list.label == portal::ERR_FORBIDDEN
        && init_shm.label == portal::ERR_FORBIDDEN;
    uprintln!(
        "[test:p0-3] portal approver separation (app + init rejected on live portal): {}",
        if sep_ok { "PASS" } else { "FAIL" }
    );
    let _ = ipc_call(live_ep_portal, portal::LABEL_UNREGISTER_CLIENT, live_badge_a, 0, 0, CAP_NONE, CAP_NONE);
    let _ = cap_drop(TMP_P_EP_A);
    assert!(sep_ok);

    assert_eq!(ep_create(EP_TEST_PORTAL), 0);
    let (poe, pos) = proc_spawn(
        demo::INIT_SLOT_SELF,
        demo::INIT_SLOT_MOD_BASE + 6,
        512,
        PROC_TEST_PORTAL,
        rights::READ,
    )
    .expect("spawn test portal");
    assert_eq!(cap_grant(PROC_TEST_PORTAL, EP_TEST_PORTAL, portal::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(
        cap_grant(
            PROC_TEST_PORTAL,
            EP_TEST_PORTAL,
            portal::SLOT_CLIENT_EP,
            rights::SEND | rights::DERIVE | rights::GRANT | rights::REVOKE,
            0
        ),
        0
    );
    let _ = thread_create(PROC_TEST_PORTAL, poe, pos, 0, 1).expect("start test portal");
    assert_eq!(cap_derive(EP_TEST_PORTAL, rights::SEND, portal::BADGE_APPROVER, TMP_TEST_APPROVER), 0);

    let (sa0, sa1, sa2) = portal::pack_app_id("org.myos.src");
    let (sb0, sb1, sb2) = portal::pack_app_id("org.myos.dst");
    let (sc0, sc1, sc2) = portal::pack_app_id("org.myos.other");
    let r_a = ipc_call(EP_TEST_PORTAL, portal::LABEL_REGISTER_CLIENT, sa0, sa1, sa2, CAP_NONE, TMP_P_EP_A).unwrap();
    let r_b = ipc_call(EP_TEST_PORTAL, portal::LABEL_REGISTER_CLIENT, sb0, sb1, sb2, CAP_NONE, TMP_P_EP_B).unwrap();
    let r_c = ipc_call(EP_TEST_PORTAL, portal::LABEL_REGISTER_CLIENT, sc0, sc1, sc2, CAP_NONE, TMP_P_EP_C).unwrap();
    assert!(r_a.label == 0 && r_b.label == 0 && r_c.label == 0);
    let badge_a = r_a.w0;
    let badge_b = r_b.w0;

    let sh_a = ipc_call(TMP_P_EP_A, portal::LABEL_GET_SHM, 0, 0, 0, CAP_NONE, TMP_P_SHM_A).unwrap();
    let sh_b = ipc_call(TMP_P_EP_B, portal::LABEL_GET_SHM, 0, 0, 0, CAP_NONE, TMP_P_SHM_B).unwrap();
    let sh_c = ipc_call(TMP_P_EP_C, portal::LABEL_GET_SHM, 0, 0, 0, CAP_NONE, TMP_P_SHM_C).unwrap();
    assert!(sh_a.cap_transferred && sh_b.cap_transferred && sh_c.cap_transferred);
    assert_eq!(mem_map(demo::INIT_SLOT_SELF, TMP_P_SHM_A, TEST_VA_A, rights::READ | rights::WRITE), 0);
    assert_eq!(mem_map(demo::INIT_SLOT_SELF, TMP_P_SHM_B, TEST_VA_B, rights::READ | rights::WRITE), 0);
    assert_eq!(mem_map(demo::INIT_SLOT_SELF, TMP_P_SHM_C, TEST_VA_C, rights::READ | rights::WRITE), 0);

    let ash = ipc_call(TMP_TEST_APPROVER, portal::LABEL_GET_APPROVER_SHM, 0, 0, 0, CAP_NONE, TMP_TEST_APPROVER_SHM).unwrap();
    assert!(ash.label == portal::ERR_OK && ash.cap_transferred);
    assert_eq!(mem_map(demo::INIT_SLOT_SELF, TMP_TEST_APPROVER_SHM, TEST_APPROVER_VA, rights::READ | rights::WRITE), 0);

    let orig_name = b"orig.txt";
    let dest_name = b"picked.txt";
    let p_secret = b"PORTAL_A_CLEAN!!";
    let p_poison = b"PORTAL_B_POISON!";
    unsafe {
        let a = TEST_VA_A as *mut u8;
        core::ptr::copy_nonoverlapping(orig_name.as_ptr(), a.add(portal::NAME_OFF), orig_name.len());
        core::ptr::copy_nonoverlapping(p_secret.as_ptr(), a.add(portal::DATA_OFF), p_secret.len());
        let b = TEST_VA_B as *mut u8;
        core::ptr::copy_nonoverlapping(orig_name.as_ptr(), b.add(portal::NAME_OFF), orig_name.len());
        core::ptr::copy_nonoverlapping(p_poison.as_ptr(), b.add(portal::DATA_OFF), p_poison.len());
    }
    assert_eq!(ipc_call(TMP_P_EP_A, portal::LABEL_EXPORT, orig_name.len() as u64, p_secret.len() as u64, 0, CAP_NONE, CAP_NONE).unwrap().label, 0);

    let self_approve = ipc_call(TMP_P_EP_A, portal::LABEL_APPROVE, badge_b, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let admin_approve = ipc_call(EP_TEST_PORTAL, portal::LABEL_APPROVE, badge_b, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let list_r = ipc_call(TMP_TEST_APPROVER, portal::LABEL_LIST_CLIENTS, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let status_r = ipc_call(TMP_TEST_APPROVER, portal::LABEL_STATUS, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let bad_dst = ipc_call(TMP_TEST_APPROVER, portal::LABEL_APPROVE, 0xDEAD_BEEF, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let approver_reg = ipc_call(TMP_TEST_APPROVER, portal::LABEL_REGISTER_CLIENT, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();

    unsafe {
        core::ptr::copy_nonoverlapping(
            dest_name.as_ptr(),
            (TEST_APPROVER_VA as *mut u8).add(portal::APPROVER_DST_NAME_OFF),
            dest_name.len(),
        );
    }
    let approve_ok = ipc_call(
        TMP_TEST_APPROVER,
        portal::LABEL_APPROVE,
        badge_b,
        dest_name.len() as u64,
        0,
        CAP_NONE,
        CAP_NONE,
    )
    .unwrap();

    let wrong_import = ipc_call(TMP_P_EP_C, portal::LABEL_IMPORT, 64, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let right_import = ipc_call(TMP_P_EP_B, portal::LABEL_IMPORT, 64, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let mut got_name = [0u8; 10];
    let mut got_data = [0u8; 16];
    unsafe {
        core::ptr::copy_nonoverlapping((TEST_VA_B as *const u8).add(portal::NAME_OFF), got_name.as_mut_ptr(), 10);
        core::ptr::copy_nonoverlapping((TEST_VA_B as *const u8).add(portal::DATA_OFF), got_data.as_mut_ptr(), 16);
    }

    let portal_shm_pass = right_import.label == portal::ERR_OK && &got_data == p_secret;
    uprintln!("[test:p0-1] portal per-client SHM isolation: {}", if portal_shm_pass { "PASS" } else { "FAIL" });

    assert_eq!(ipc_call(TMP_P_EP_A, portal::LABEL_EXPORT, orig_name.len() as u64, p_secret.len() as u64, 0, CAP_NONE, CAP_NONE).unwrap().label, 0);
    let deny_r = ipc_call(TMP_TEST_APPROVER, portal::LABEL_DENY, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let after_deny = ipc_call(TMP_P_EP_B, portal::LABEL_IMPORT, 64, 0, 0, CAP_NONE, CAP_NONE).unwrap();

    let picker_pass = self_approve.label == portal::ERR_FORBIDDEN
        && admin_approve.label == portal::ERR_FORBIDDEN
        && list_r.label == portal::ERR_OK
        && list_r.w0 == 3
        && status_r.label == portal::ERR_OK
        && (status_r.w0 & 3) == 1
        && status_r.w1 == badge_a
        && bad_dst.label == portal::ERR_INVALID
        && approver_reg.label == portal::ERR_FORBIDDEN
        && approve_ok.label == portal::ERR_OK
        && wrong_import.label == portal::ERR_FORBIDDEN
        && right_import.w0 == dest_name.len() as u64
        && &got_name == dest_name
        && deny_r.label == portal::ERR_OK
        && after_deny.label == portal::ERR_FORBIDDEN;
    uprintln!(
        "[test:p0-3] portal picker (list, approve dest+rename, deny wrong app, deny wipe): {}",
        if picker_pass { "PASS" } else { "FAIL" }
    );

    let _ = proc_kill(PROC_TEST_PORTAL, 0);
    let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_VA_A);
    let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_VA_B);
    let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_VA_C);
    let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_APPROVER_VA);
    for s in [
        TMP_P_SHM_A,
        TMP_P_SHM_B,
        TMP_P_SHM_C,
        TMP_P_EP_A,
        TMP_P_EP_B,
        TMP_P_EP_C,
        TMP_TEST_APPROVER_SHM,
        TMP_TEST_APPROVER,
        PROC_TEST_PORTAL,
        EP_TEST_PORTAL,
    ] {
        let _ = cap_drop(s);
    }
    assert!(portal_shm_pass && picker_pass);
}

#[cfg(feature = "p0-tests")]
fn run_p0_4_pkg_trust_and_oversize_test(ep_pkgmgr: u32, ep_fs: u32) {
    let base_vols = scan_stats(ep_fs).expect("p0-4 scan_stats before").volume_count;

    let evil_len = stage_pkgmgr_name("evil.pkg");
    let v_evil = ipc_call(ep_pkgmgr, pkgmgr::LABEL_VERIFY_PKG, evil_len, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let i_evil = ipc_call(ep_pkgmgr, pkgmgr::LABEL_INSTALL_PKG, evil_len, 0, 0, CAP_NONE, CAP_NONE).unwrap();

    let over_len = stage_pkgmgr_name("oversize.pkg");
    let i_over = ipc_call(ep_pkgmgr, pkgmgr::LABEL_INSTALL_PKG, over_len, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let after_vols = scan_stats(ep_fs).expect("p0-4 scan_stats after").volume_count;

    let oversize_pass = i_over.label == pkgmgr::ERR_TOO_LARGE && after_vols == base_vols;
    uprintln!(
        "[test:p0-4] pkgmgr rejects oversized app.wasm (no truncate, no vol leak): {}",
        if oversize_pass { "PASS" } else { "FAIL" }
    );

    let evil_size = load_pkg_from_pkgstore_for_test(ep_fs, "evil.pkg", TMP_EVIL_MEM, TEST_EVIL_VA)
        .expect("read evil.pkg from disk pkgstore");
    let _ = cap_drop(TMP_PUBKEY);
    let pk_rep = ipc_call(ep_pkgmgr, pkgmgr::LABEL_GET_PUBKEY, 0, 0, 0, CAP_NONE, TMP_PUBKEY).unwrap();
    assert!(pk_rep.label == pkgmgr::OK && pk_rep.cap_transferred);
    assert_eq!(ep_create(EP_TEST_WASM), 0);

    let (we, ws) = proc_spawn(
        demo::INIT_SLOT_SELF,
        demo::INIT_SLOT_MOD_BASE + 7,
        4096,
        PROC_TEST_WASM,
        rights::READ,
    )
    .expect("spawn test wasm-host");
    assert_eq!(cap_grant(PROC_TEST_WASM, EP_TEST_WASM, wasm_host::SLOT_COMP_EP, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_TEST_WASM, TMP_EVIL_MEM, wasm_host::SLOT_PKG_MEM, rights::READ | rights::MAP, 0), 0);
    assert_eq!(cap_grant(PROC_TEST_WASM, TMP_PUBKEY, wasm_host::SLOT_PUBKEY_MEM, rights::READ | rights::MAP, 0), 0);
    let _ = cap_drop(TMP_PUBKEY);
    let _ = cap_drop(TMP_EVIL_MEM);
    let _ = thread_create(PROC_TEST_WASM, we, ws, (evil_size as u64) << 32, 1).expect("start test wasm-host");

    sleep_ticks(15);
    let still_alive_rc = proc_kill(PROC_TEST_WASM, -1);
    let _ = cap_drop(PROC_TEST_WASM);
    let _ = cap_drop(EP_TEST_WASM);

    let trust_pass = v_evil.label == pkgmgr::ERR_INVALID_SIG
        && i_evil.label == pkgmgr::ERR_INVALID_SIG
        && still_alive_rc < 0;
    uprintln!(
        "[test:p0-4] pkgmgr + wasm-host reject self-signed untrusted pkg: {}",
        if trust_pass { "PASS" } else { "FAIL" }
    );
    assert!(oversize_pass && trust_pass);
}

#[cfg(feature = "p0-tests")]
fn run_p1_8_dynamic_registry_and_pkgstore_test(ep_pkgmgr: u32, ep_fs: u32) {
    let avail = ipc_call(ep_pkgmgr, pkgmgr::LABEL_LIST_AVAILABLE, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let avail_ok = avail.label == pkgmgr::OK && avail.w0 >= (pkgmgr::MAX_APPS as u64 + 5);
    assert!(avail_ok, "expected >= 69 on-disk packages, got {}", avail.w0);

    let base = scan_stats(ep_fs).expect("p1-8 base scan_stats");
    let mut slots = [u64::MAX; pkgmgr::MAX_APPS];
    let mut install_ok = true;
    for i in 0..pkgmgr::MAX_APPS {
        let mut fname = *b"bulk00.pkg";
        fname[4] = b'0' + ((i / 10) as u8);
        fname[5] = b'0' + ((i % 10) as u8);
        let name = core::str::from_utf8(&fname).unwrap();
        let nlen = stage_pkgmgr_name(name);
        let rep = ipc_call(ep_pkgmgr, pkgmgr::LABEL_INSTALL_PKG, nlen, 0, 0, CAP_NONE, CAP_NONE).unwrap();
        if rep.label != pkgmgr::OK || rep.w0 >= pkgmgr::MAX_APPS as u64 {
            uprintln!("[test:p1-8] install {name} failed label={} slot={}", rep.label, rep.w0);
            install_ok = false;
            break;
        }
        slots[i] = rep.w0;
    }

    let cnt = ipc_call(ep_pkgmgr, pkgmgr::LABEL_LIST_COUNT, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let list = ipc_call(ep_pkgmgr, pkgmgr::LABEL_LIST_APPS, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();

    let mlen = stage_pkgmgr_name("music.pkg");
    let full_rep = ipc_call(ep_pkgmgr, pkgmgr::LABEL_INSTALL_PKG, mlen, 0, 0, CAP_NONE, CAP_NONE).unwrap();

    let mut uninstall_ok = true;
    for &s in &slots {
        if s == u64::MAX {
            continue;
        }
        let u = ipc_call(ep_pkgmgr, pkgmgr::LABEL_UNINSTALL_PKG, s, 0, 0, CAP_NONE, CAP_NONE).unwrap();
        if u.label != pkgmgr::OK {
            uninstall_ok = false;
        }
    }
    let cnt_after = ipc_call(ep_pkgmgr, pkgmgr::LABEL_LIST_COUNT, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let after = scan_stats(ep_fs).expect("p1-8 after scan_stats");

    let ok = avail_ok
        && install_ok
        && cnt.label == pkgmgr::OK
        && cnt.w0 == pkgmgr::MAX_APPS as u64
        && list.label == pkgmgr::OK
        && list.w0 == pkgmgr::MAX_APPS as u64
        && full_rep.label == pkgmgr::ERR_REGISTRY_FULL
        && uninstall_ok
        && cnt_after.w0 == 0
        && after.volume_count == base.volume_count
        && after.allocated_blocks == base.allocated_blocks
        && after.hash_entries == base.hash_entries;
    uprintln!(
        "[test:p1-8] dynamic 64-app registry + disk pkgstore + full-reject + zero-residue: {}",
        if ok { "PASS" } else { "FAIL" }
    );
    assert!(ok);
}

#[cfg(feature = "p0-tests")]
fn run_p1_9_os_panel_controls_test(
    ep_pkgmgr: u32,
    ep_fs: u32,
    running: &mut [RunningApp; MAX_RUNNING_APPS],
) {
    let base = scan_stats(ep_fs).expect("p1-9 base scan_stats");

    let mlen = stage_pkgmgr_name("music.pkg");
    let v = ipc_call(ep_pkgmgr, pkgmgr::LABEL_VERIFY_PKG, mlen, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let (id_len, perm_count, first_reason_len) = unsafe {
        let b = PKGMGR_META_VA as *const u8;
        let mut t = [0u8; 4];
        core::ptr::copy_nonoverlapping(b, t.as_mut_ptr(), 4);
        let id_l = u32::from_le_bytes(t) as usize;
        core::ptr::copy_nonoverlapping(b.add(8), t.as_mut_ptr(), 4);
        let pc = u32::from_le_bytes(t) as usize;
        core::ptr::copy_nonoverlapping(b.add(pkgmgr::MANIFEST_HDR_SIZE + 4), t.as_mut_ptr(), 4);
        let rl = u32::from_le_bytes(t) as usize;
        (id_l, pc, rl)
    };
    let manifest_ok = v.label == pkgmgr::OK && id_len > 0 && perm_count == 4 && first_reason_len > 0;

    let sel_mask = perm::TEXT | perm::LOG;
    let mlen2 = stage_pkgmgr_name("music.pkg");
    let inst = ipc_call(ep_pkgmgr, pkgmgr::LABEL_INSTALL_PKG, mlen2, sel_mask as u64, 0, CAP_NONE, CAP_NONE).unwrap();
    let slot = inst.w0 as u32;
    let sel_ok = inst.label == pkgmgr::OK && inst.w2 == sel_mask as u64;

    let (lst, lgrant, _) = handle_os_ctl_cmd(running, os_ctl::CMD_APP_LAUNCH, slot as u64, 0);
    let gm = ipc_call(ep_pkgmgr, pkgmgr::LABEL_GET_MANIFEST, slot as u64, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let gm_ok = gm.label == pkgmgr::OK && gm.w1 == sel_mask as u64 && gm.w2 == 4;

    sleep_ticks(10);
    let (ast, a_eff, a_restarted) = handle_os_ctl_cmd(running, os_ctl::CMD_APP_APPLY_PERMS, slot as u64, 0);
    let (_, is_run, run_mask) = handle_os_ctl_cmd(running, os_ctl::CMD_APP_STATUS, slot as u64, 0);
    let edit_ok = ast == os_ctl::OK && a_eff == 0 && a_restarted == 1 && is_run == 1 && run_mask == 0;

    let (g1, gc1, gr1) = handle_os_ctl_cmd(running, os_ctl::CMD_SET_GRID, 8, 6);
    let (g2, gc2, gr2) = handle_os_ctl_cmd(running, os_ctl::CMD_SET_GRID, 16, 9);
    let grid_ok = g1 == os_ctl::OK && gc1 == 8 && gr1 == 6 && g2 == os_ctl::OK && gc2 == 16 && gr2 == 9;

    let (k1, kl1, _) = handle_os_ctl_cmd(running, os_ctl::CMD_SET_KBD_LAYOUT, input::LAYOUT_FA, 0);
    let (k2, kl2, _) = handle_os_ctl_cmd(running, os_ctl::CMD_SET_KBD_LAYOUT, input::LAYOUT_US, 0);
    let kbd_ok = k1 == os_ctl::OK && kl1 == input::LAYOUT_FA && k2 == os_ctl::OK && kl2 == input::LAYOUT_US;

    let (ust, _, _) = handle_os_ctl_cmd(running, os_ctl::CMD_APP_UNINSTALL, slot as u64, 0);
    let (_, is_run_after, _) = handle_os_ctl_cmd(running, os_ctl::CMD_APP_STATUS, slot as u64, 0);
    let after = scan_stats(ep_fs).expect("p1-9 after scan_stats");
    let uninst_ok = ust == os_ctl::OK
        && is_run_after == 0
        && after.volume_count == base.volume_count
        && after.allocated_blocks == base.allocated_blocks
        && after.hash_entries == base.hash_entries;

    let ok = manifest_ok && sel_ok && lst == os_ctl::OK && lgrant == sel_mask as u64 && gm_ok && edit_ok && grid_ok && kbd_ok && uninst_ok;
    uprintln!(
        "[test:p1-9] consent manifest + selective install + live perm edit + grid + kbd layout + uninstall: {}",
        if ok { "PASS" } else { "FAIL" }
    );
    assert!(ok);
}

#[cfg(feature = "p0-tests")]
fn run_p0_6_fullscreen_focus_test(ep_comp: u32, ep_disp: u32) {
    let dinfo = ipc_call(ep_disp, display::LABEL_INFO, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let sw = dinfo.w0;
    let sh = dinfo.w1;

    let r1 = ipc_call(
        ep_comp,
        compositor::LABEL_REGISTER_CLIENT,
        compositor::pack_rect_u16(10, 6, 2, 2),
        1,
        1,
        CAP_NONE,
        TMP_OLD_EP,
    )
    .unwrap();
    assert!(r1.label == compositor::ERR_OK && r1.cap_transferred);
    let badge_a = r1.w0;
    let a_tiled = r1.w1 < sw && r1.w2 < sh;

    let p1 = ipc_call(TMP_OLD_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, TMP_OLD_SURF).unwrap();
    let a_not_focused = p1.w2 == 0;

    let _ = ipc_call(TMP_OLD_EP, compositor::LABEL_CLIENT_COMMIT, 0, compositor::pack_u32_pair(1, 1), 0, CAP_NONE, CAP_NONE);
    let _ = ipc_call(TMP_OLD_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, CAP_NONE);
    let fs_a = ipc_call(TMP_OLD_EP, compositor::LABEL_CLIENT_SET_FULLSCREEN, 1, 0, 0, CAP_NONE, CAP_NONE).unwrap();

    let r2 = ipc_call(
        ep_comp,
        compositor::LABEL_REGISTER_CLIENT,
        compositor::pack_rect_u16(12, 6, 2, 2),
        1,
        1,
        CAP_NONE,
        TMP_NEW_EP,
    )
    .unwrap();
    assert!(r2.label == compositor::ERR_OK && r2.cap_transferred);
    let badge_b = r2.w0;
    let b_tiled = r2.w1 < sw && r2.w2 < sh;
    let p2 = ipc_call(TMP_NEW_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, TMP_NEW_SURF).unwrap();
    let b_not_focused = p2.w2 == 0;
    let fs_b = ipc_call(TMP_NEW_EP, compositor::LABEL_CLIENT_SET_FULLSCREEN, 1, 0, 0, CAP_NONE, CAP_NONE).unwrap();

    let exit_fs_a = ipc_call(TMP_OLD_EP, compositor::LABEL_CLIENT_SET_FULLSCREEN, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();

    let ok = a_tiled
        && a_not_focused
        && b_tiled
        && b_not_focused
        && fs_a.label == compositor::ERR_FORBIDDEN
        && fs_b.label == compositor::ERR_FORBIDDEN
        && exit_fs_a.label == compositor::ERR_OK;
    uprintln!(
        "[test:p0-6] compositor blocks unsolicited fullscreen + focus steal: {}",
        if ok { "PASS" } else { "FAIL" }
    );

    let _ = ipc_call(ep_comp, compositor::LABEL_REMOVE_CLIENT, badge_a, 0, 0, CAP_NONE, CAP_NONE);
    let _ = ipc_call(ep_comp, compositor::LABEL_REMOVE_CLIENT, badge_b, 0, 0, CAP_NONE, CAP_NONE);
    for s in [TMP_OLD_SURF, TMP_OLD_EP, TMP_NEW_SURF, TMP_NEW_EP] {
        let _ = cap_drop(s);
    }
    assert!(ok);
}

#[cfg(feature = "p0-tests")]
fn run_p0_2_compositor_revoke_test(ep_comp: u32) {
    let r1 = ipc_call(ep_comp, compositor::LABEL_REGISTER_CLIENT, compositor::pack_rect_u16(12, 6, 2, 2), 0, 0, CAP_NONE, TMP_OLD_EP).unwrap();
    assert!(r1.label == 0 && r1.cap_transferred);
    let badge_old = r1.w0;
    let p1 = ipc_call(TMP_OLD_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, TMP_OLD_SURF).unwrap();
    assert!(p1.cap_transferred);
    assert_eq!(mem_map(demo::INIT_SLOT_SELF, TMP_OLD_SURF, TEST_SURF_VA_OLD, rights::READ | rights::WRITE), 0);
    unsafe {
        (TEST_SURF_VA_OLD as *mut u32).write(0x00DE_ADBE);
    }

    assert_eq!(ipc_call(ep_comp, compositor::LABEL_REMOVE_CLIENT, badge_old, 0, 0, CAP_NONE, CAP_NONE).unwrap().label, 0);

    let r2 = ipc_call(ep_comp, compositor::LABEL_REGISTER_CLIENT, compositor::pack_rect_u16(12, 6, 2, 2), 0, 0, CAP_NONE, TMP_NEW_EP).unwrap();
    assert!(r2.label == 0 && r2.cap_transferred);
    let badge_new = r2.w0;
    let (slot_old, gen_old) = compositor::unpack_client_badge(badge_old);
    let (slot_new, gen_new) = compositor::unpack_client_badge(badge_new);
    assert_eq!(slot_old, slot_new);
    assert_ne!(gen_old, gen_new, "badge generation must advance on slot reuse");

    let p2 = ipc_call(TMP_NEW_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, TMP_NEW_SURF).unwrap();
    assert!(p2.cap_transferred);
    assert_eq!(mem_map(demo::INIT_SLOT_SELF, TMP_NEW_SURF, TEST_SURF_VA_NEW, rights::READ | rights::WRITE), 0);
    let first_px = unsafe { (TEST_SURF_VA_NEW as *const u32).read() };
    assert_eq!(first_px, 0, "new surface leaked old client's pixels!");

    let old_ep_use = ipc_call(TMP_OLD_EP, compositor::LABEL_CLIENT_COMMIT, 0, 0, 0, CAP_NONE, CAP_NONE);
    let old_surf_map = mem_map(demo::INIT_SLOT_SELF, TMP_OLD_SURF, TEST_SURF_VA_OLD, rights::READ);
    let ok = old_ep_use.is_err() && old_surf_map < 0 && first_px == 0 && gen_old != gen_new;
    uprintln!(
        "[test:p0-2] compositor badge generation + surface revoke/zero: {}",
        if ok { "PASS" } else { "FAIL" }
    );

    let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_SURF_VA_NEW);
    let _ = ipc_call(ep_comp, compositor::LABEL_REMOVE_CLIENT, badge_new, 0, 0, CAP_NONE, CAP_NONE);
    let _ = cap_drop(TMP_OLD_EP);
    let _ = cap_drop(TMP_OLD_SURF);
    let _ = cap_drop(TMP_NEW_EP);
    let _ = cap_drop(TMP_NEW_SURF);
    assert!(ok);
}

#[cfg(feature = "p0-tests")]
fn run_p0_2_grandchild_revoke_test(ep_comp: u32) {
    assert_eq!(ep_create(EP_TEST_PEER), 0);
    let (pe, ps) = proc_spawn(
        demo::INIT_SLOT_SELF,
        demo::INIT_SLOT_MOD_TEST_PEER,
        64,
        PROC_TEST_PEER,
        rights::READ,
    )
    .expect("spawn test-peer");
    assert_eq!(cap_grant(PROC_TEST_PEER, EP_TEST_PEER, 3, rights::RECV, 0), 0);

    let r = ipc_call(
        ep_comp,
        compositor::LABEL_REGISTER_CLIENT,
        compositor::pack_rect_u16(10, 6, 2, 2),
        0,
        0,
        CAP_NONE,
        TMP_OLD_EP,
    )
    .unwrap();
    assert!(r.label == 0 && r.cap_transferred);
    let badge = r.w0;

    let p = ipc_call(TMP_OLD_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, TMP_OLD_SURF).unwrap();
    assert!(p.cap_transferred);

    assert_eq!(cap_grant(PROC_TEST_PEER, TMP_OLD_EP, 1, rights::SEND, 0), 0);
    assert_eq!(
        cap_grant(
            PROC_TEST_PEER,
            TMP_OLD_SURF,
            2,
            rights::READ | rights::WRITE | rights::MAP,
            0
        ),
        0
    );

    assert_eq!(cap_drop(TMP_OLD_EP), 0);
    assert_eq!(cap_drop(TMP_OLD_SURF), 0);

    let _ = thread_create(PROC_TEST_PEER, pe, ps, 0, 1).expect("start test-peer thread");

    let before = ipc_call(EP_TEST_PEER, 1, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    assert!(before.label == 0 && before.w0 == 1, "test-peer must have access before revoke");

    assert_eq!(
        ipc_call(ep_comp, compositor::LABEL_REMOVE_CLIENT, badge, 0, 0, CAP_NONE, CAP_NONE)
            .unwrap()
            .label,
        0
    );

    let after = ipc_call(EP_TEST_PEER, 2, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let ok = after.label == 0 && after.w0 == 1 && after.w1 == 1;
    uprintln!(
        "[test:p0-2] grandchild revoke after middle cap drop (ep + surface): {}",
        if ok { "PASS" } else { "FAIL" }
    );
    let _ = cap_drop(PROC_TEST_PEER);
    let _ = cap_drop(EP_TEST_PEER);
    assert!(ok);
}

#[cfg(feature = "p0-tests")]
fn run_p0_2_quota_stress_tests(ep_comp: u32, ep_fs: u32) {
    let mut comp_ok = true;
    for i in 0..100u32 {
        let Ok(r) = ipc_call(
            ep_comp,
            compositor::LABEL_REGISTER_CLIENT,
            compositor::pack_rect_u16(12, 6, 2, 2),
            0,
            0,
            CAP_NONE,
            TMP_OLD_EP,
        ) else {
            uprintln!("[test:p0-2] compositor cycle {i} register IPC failed");
            comp_ok = false;
            break;
        };
        if r.label != 0 || !r.cap_transferred {
            uprintln!("[test:p0-2] compositor cycle {i} register label={}", r.label);
            comp_ok = false;
            break;
        }
        let badge = r.w0;
        let Ok(p) = ipc_call(TMP_OLD_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, TMP_OLD_SURF) else {
            let _ = ipc_call(ep_comp, compositor::LABEL_REMOVE_CLIENT, badge, 0, 0, CAP_NONE, CAP_NONE);
            let _ = cap_drop(TMP_OLD_EP);
            comp_ok = false;
            break;
        };
        if !p.cap_transferred {
            let _ = ipc_call(ep_comp, compositor::LABEL_REMOVE_CLIENT, badge, 0, 0, CAP_NONE, CAP_NONE);
            let _ = cap_drop(TMP_OLD_EP);
            comp_ok = false;
            break;
        }
        if mem_map(demo::INIT_SLOT_SELF, TMP_OLD_SURF, TEST_SURF_VA_OLD, rights::READ | rights::WRITE) != 0 {
            let _ = ipc_call(ep_comp, compositor::LABEL_REMOVE_CLIENT, badge, 0, 0, CAP_NONE, CAP_NONE);
            let _ = cap_drop(TMP_OLD_SURF);
            let _ = cap_drop(TMP_OLD_EP);
            comp_ok = false;
            break;
        }
        unsafe {
            (TEST_SURF_VA_OLD as *mut u32).write(0x0012_3456);
        }
        let _ = ipc_call(ep_comp, compositor::LABEL_REMOVE_CLIENT, badge, 0, 0, CAP_NONE, CAP_NONE);
        let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_SURF_VA_OLD);
        let _ = cap_drop(TMP_OLD_SURF);
        let _ = cap_drop(TMP_OLD_EP);
    }
    uprintln!(
        "[test:p0-2] compositor 100 register/remove cycles: {}",
        if comp_ok { "PASS" } else { "FAIL" }
    );
    assert!(comp_ok);

    let vid = create_volume(ep_fs, 32 * 1024).expect("stress create vol");
    let mut cowfs_ok = true;
    for i in 0..100u32 {
        if open_volume(ep_fs, vid, TMP_T_VOL_A).is_err() {
            uprintln!("[test:p0-2] cowfs cycle {i} open failed");
            cowfs_ok = false;
            break;
        }
        if bind_volume_shm(TMP_T_VOL_A, TMP_T_SHM_A, TEST_VA_A).is_err() {
            let _ = close_volume(TMP_T_VOL_A);
            let _ = cap_drop(TMP_T_VOL_A);
            uprintln!("[test:p0-2] cowfs cycle {i} bind_shm failed");
            cowfs_ok = false;
            break;
        }
        unsafe {
            *(TEST_VA_A as *mut u8) = 0xA5;
        }
        if close_volume(TMP_T_VOL_A).is_err() {
            let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_VA_A);
            let _ = cap_drop(TMP_T_SHM_A);
            let _ = cap_drop(TMP_T_VOL_A);
            cowfs_ok = false;
            break;
        }
        let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_VA_A);
        let _ = cap_drop(TMP_T_SHM_A);
        let _ = cap_drop(TMP_T_VOL_A);
    }
    let _ = delete_volume(ep_fs, vid);
    uprintln!(
        "[test:p0-2] cowfs 100 open/close cycles: {}",
        if cowfs_ok { "PASS" } else { "FAIL" }
    );
    assert!(cowfs_ok);
}

#[cfg(feature = "p0-tests")]
fn run_p0_2_portal_unregister_test(ep_portal: u32) {
    let mut ok = true;
    for i in 0..20u32 {
        let Ok(reg) = ipc_call(ep_portal, portal::LABEL_REGISTER_CLIENT, 0, 0, 0, CAP_NONE, TMP_OLD_EP) else {
            uprintln!("[test:p0-2] portal cycle {i} register IPC failed");
            ok = false;
            break;
        };
        if reg.label != 0 || !reg.cap_transferred {
            uprintln!("[test:p0-2] portal cycle {i} register label={}", reg.label);
            ok = false;
            break;
        }
        let badge = reg.w0;
        let Ok(shm) = ipc_call(TMP_OLD_EP, portal::LABEL_GET_SHM, 0, 0, 0, CAP_NONE, TMP_OLD_SURF) else {
            let _ = ipc_call(ep_portal, portal::LABEL_UNREGISTER_CLIENT, badge, 0, 0, CAP_NONE, CAP_NONE);
            let _ = cap_drop(TMP_OLD_EP);
            ok = false;
            break;
        };
        if shm.label != 0 || !shm.cap_transferred {
            let _ = ipc_call(ep_portal, portal::LABEL_UNREGISTER_CLIENT, badge, 0, 0, CAP_NONE, CAP_NONE);
            let _ = cap_drop(TMP_OLD_EP);
            ok = false;
            break;
        }
        if mem_map(demo::INIT_SLOT_SELF, TMP_OLD_SURF, TEST_VA_A, rights::READ | rights::WRITE) != 0 {
            let _ = ipc_call(ep_portal, portal::LABEL_UNREGISTER_CLIENT, badge, 0, 0, CAP_NONE, CAP_NONE);
            let _ = cap_drop(TMP_OLD_SURF);
            let _ = cap_drop(TMP_OLD_EP);
            ok = false;
            break;
        }
        let first_byte = unsafe { *(TEST_VA_A as *const u8) };
        if first_byte != 0 {
            uprintln!("[test:p0-2] portal cycle {i} leaked non-zero byte {first_byte:#x}");
            let _ = ipc_call(ep_portal, portal::LABEL_UNREGISTER_CLIENT, badge, 0, 0, CAP_NONE, CAP_NONE);
            let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_VA_A);
            let _ = cap_drop(TMP_OLD_SURF);
            let _ = cap_drop(TMP_OLD_EP);
            ok = false;
            break;
        }
        unsafe {
            *(TEST_VA_A as *mut u8) = 0x5A;
        }
        if ipc_call(ep_portal, portal::LABEL_UNREGISTER_CLIENT, badge, 0, 0, CAP_NONE, CAP_NONE)
            .map(|r| r.label != 0)
            .unwrap_or(true)
        {
            ok = false;
            break;
        }
        let ep_after = ipc_call(TMP_OLD_EP, portal::LABEL_GET_SHM, 0, 0, 0, CAP_NONE, CAP_NONE);
        let shm_after = mem_map(demo::INIT_SLOT_SELF, TMP_OLD_SURF, TEST_VA_A, rights::READ);
        if ep_after.is_ok() || shm_after == 0 {
            uprintln!("[test:p0-2] portal cycle {i} failed to revoke caps");
            ok = false;
            break;
        }
        let _ = cap_drop(TMP_OLD_SURF);
        let _ = cap_drop(TMP_OLD_EP);
    }
    uprintln!(
        "[test:p0-2] portal 20 register/unregister + revoke/zero cycles: {}",
        if ok { "PASS" } else { "FAIL" }
    );
    assert!(ok);
}

#[cfg(feature = "demo-scenario")]
fn run_demo_scenario(installed_cnt: u64, running: &mut [RunningApp; MAX_RUNNING_APPS]) {
    if installed_cnt == 0 {
        uprintln!("Empty grid desktop ready (0 apps installed; OS Management panel only)");
        for name in ["music.pkg", "editor.pkg", "rogue.pkg"] {
            let nlen = stage_pkgmgr_name(name);
            let _ = ipc_call(EP_PKGMGR, pkgmgr::LABEL_VERIFY_PKG, nlen, 0, 0, CAP_NONE, CAP_NONE);
        }

        let music_grants = perm::TEXT | perm::TIME | perm::LOG;
        let mlen = stage_pkgmgr_name("music.pkg");
        let rm = ipc_call(EP_PKGMGR, pkgmgr::LABEL_INSTALL_PKG, mlen, music_grants as u64, 0, CAP_NONE, CAP_NONE).unwrap();
        assert_eq!(rm.label, pkgmgr::OK);
        let slot_music = rm.w0 as u32;

        let editor_grants = perm::STORAGE | perm::PORTAL | perm::TEXT | perm::INPUT | perm::LOG;
        let elen = stage_pkgmgr_name("editor.pkg");
        let re = ipc_call(EP_PKGMGR, pkgmgr::LABEL_INSTALL_PKG, elen, editor_grants as u64, 0, CAP_NONE, CAP_NONE).unwrap();
        assert_eq!(re.label, pkgmgr::OK);
        let slot_editor = re.w0 as u32;

        let rlen = stage_pkgmgr_name("rogue.pkg");
        let rr = ipc_call(EP_PKGMGR, pkgmgr::LABEL_INSTALL_PKG, rlen, 0, 0, CAP_NONE, CAP_NONE).unwrap();
        assert_eq!(rr.label, pkgmgr::OK);
        let slot_rogue = rr.w0 as u32;

        let _ = start_running_app(running, slot_music, Some((5, 0, 3, 3)));
        let _ = start_running_app(running, slot_editor, Some((8, 0, 8, 6)));
        let _ = start_running_app(running, slot_rogue, Some((5, 4, 3, 3)));

        let _ = cap_drop(TMP_TEST_NOTIFY);
        assert_eq!(notify_create(TMP_TEST_NOTIFY), 0);
        for _ in 0..8 {
            let _ = timer_arm(TMP_TEST_NOTIFY, 1, 5, 0);
            let _ = notify_wait(TMP_TEST_NOTIFY);
            let _ = ipc_call(EP_COMP, compositor::LABEL_TICK, 0, 0, 0, CAP_NONE, CAP_NONE);
        }
        let _ = cap_drop(TMP_TEST_NOTIFY);

        let music_proc = running.iter().find(|r| r.active && r.app_slot == slot_music).unwrap().proc_slot;
        let rogue_proc = running.iter().find(|r| r.active && r.app_slot == slot_rogue).unwrap().proc_slot;
        let k_music = proc_kill(music_proc, -9);
        #[cfg(feature = "p0-tests")]
        let k_music_again = proc_kill(music_proc, -9);
        let k_rogue = proc_kill(rogue_proc, -9);
        #[cfg(feature = "p0-tests")]
        let k_bad_type = proc_kill(EP_COMP, -9);
        #[cfg(feature = "p0-tests")]
        {
            let kill_pass = k_music == 0 && k_rogue == 0 && k_music_again < 0 && k_bad_type < 0;
            uprintln!(
                "[test:p0-2] process kill on uninstall + invalid/repeat kill rejection: {}",
                if kill_pass { "PASS" } else { "FAIL" }
            );
            assert!(kill_pass);
        }
        #[cfg(not(feature = "p0-tests"))]
        let _ = (k_music, k_rogue);

        let _ = handle_os_ctl_cmd(running, os_ctl::CMD_APP_UNINSTALL, slot_music as u64, 0);
        let _ = handle_os_ctl_cmd(running, os_ctl::CMD_APP_UNINSTALL, slot_rogue as u64, 0);
        uprintln!("[demo] PHASE 5 FIRST BOOT COMPLETE (only text-editor remains installed)");
    } else {
        let list = ipc_call(EP_PKGMGR, pkgmgr::LABEL_LIST_APPS, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
        assert!(list.label == pkgmgr::OK && list.w0 == 1);
        let (app_slot, id_buf, id_len) = read_listed_app_entry(0);
        let app_id = core::str::from_utf8(&id_buf[..id_len]).unwrap_or("");
        uprintln!("[demo] Reboot check: persistent count={} app='{app_id}' slot={app_slot}", list.w0);
        assert_eq!(app_id, "org.myos.editor");
        let _ = start_running_app(running, app_slot, Some((6, 0, 9, 6)));
        uprintln!("[demo] PHASE 5 REBOOT PERSISTENCE: PASS");
    }
}

fn init_main(ecam_buses: u64) -> i64 {
    uprintln!("[init] MyOS v0.6.0 boot (ecam_buses={ecam_buses})");

    for ep in [EP_PCI, EP_BLK, EP_FS, EP_DISP, EP_INPUT, EP_COMP, EP_PORTAL, EP_PKGMGR] {
        assert_eq!(ep_create(ep), 0);
    }
    assert_eq!(notify_create(SLOT_INIT_NOTIFY), 0);
    assert_eq!(mem_create(blk::SHM_PAGES, SHM_BLK), 0);
    let backbuf_pages = alloc_backbuf_for_fb(demo::INIT_SLOT_FB_INFO, BACKBUF_SLOT);
    if backbuf_pages == 0 {
        return -1;
    }
    assert_eq!(mem_create(os_ctl::SHM_PAGES, SLOT_OS_CTL_SHM), 0);
    assert_eq!(
        mem_map(demo::INIT_SLOT_SELF, SLOT_OS_CTL_SHM, os_ctl::INIT_SHM_VA, rights::READ | rights::WRITE),
        0
    );
    unsafe {
        core::ptr::write_bytes(os_ctl::INIT_SHM_VA as *mut u8, 0, 4096);
    }

    let mut has_vi = false;
    let mut vi_offsets = (0u64, 0u64, 0u64);
    if ecam_buses > 0 {
        let (pe, ps) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE, 16, PROC_PCI, rights::READ).unwrap();
        assert_eq!(cap_grant(PROC_PCI, EP_PCI, pci::SLOT_EP, rights::RECV, 0), 0);
        assert_eq!(cap_grant(PROC_PCI, demo::INIT_SLOT_PCI_ROOT, pci::SLOT_PCI_ROOT, rights::MANAGE | rights::GRANT | rights::DERIVE | rights::REVOKE, 0), 0);
        assert_eq!(cap_grant(PROC_PCI, demo::INIT_SLOT_ECAM_MMIO, pci::SLOT_ECAM_MMIO, rights::READ | rights::WRITE | rights::MAP, 0), 0);
        let _ = cap_drop(demo::INIT_SLOT_PCI_ROOT);
        let _ = cap_drop(demo::INIT_SLOT_ECAM_MMIO);
        let _ = thread_create(PROC_PCI, pe, ps, ecam_buses, 0).unwrap();

        let blk_bar = ipc_call(EP_PCI, pci::LABEL_FIND_VIRTIO_BLK, 0, 0, 0, CAP_NONE, TMP_BLK_MMIO).unwrap();
        let _ = ipc_call(EP_PCI, pci::LABEL_GET_BLK_IRQ, 0, 0, 0, CAP_NONE, TMP_BLK_IRQ).unwrap();
        let (be, bs) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 1, 64, PROC_BLK, rights::READ).unwrap();
        assert_eq!(cap_grant(PROC_BLK, EP_BLK, blk::SLOT_EP, rights::RECV, 0), 0);
        assert_eq!(cap_grant(PROC_BLK, TMP_BLK_MMIO, blk::SLOT_MMIO, rights::READ | rights::WRITE | rights::MAP, 0), 0);
        assert_eq!(cap_grant(PROC_BLK, TMP_BLK_IRQ, blk::SLOT_IRQ, rights::IRQ_WAIT | rights::IRQ_ACK, 0), 0);
        assert_eq!(cap_grant(PROC_BLK, SHM_BLK, blk::SLOT_SHM, rights::READ | rights::WRITE | rights::MAP, 0), 0);
        let _ = cap_drop(TMP_BLK_MMIO);
        let _ = cap_drop(TMP_BLK_IRQ);
        let _ = thread_create(PROC_BLK, be, bs, 0, 0).unwrap();
        let _ = ipc_call(EP_BLK, 0, blk_bar.w0, blk_bar.w1, blk_bar.w2, CAP_NONE, CAP_NONE);

        if let Ok(vi) = ipc_call(EP_PCI, pci::LABEL_FIND_VIRTIO_INPUT, 0, 0, 0, CAP_NONE, TMP_VI_MMIO) {
            if vi.cap_transferred {
                vi_offsets = (vi.w0, vi.w1, vi.w2);
                let _ = ipc_call(EP_PCI, pci::LABEL_GET_INPUT_IRQ, 0, 0, 0, CAP_NONE, TMP_VI_IRQ);
                has_vi = true;
            }
        }
    }

    let (fe, fs_st) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 2, 512, PROC_COWFS, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_COWFS, EP_FS, fs::SLOT_ADMIN_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_COWFS, EP_FS, fs::SLOT_VOL_EP, rights::SEND | rights::DERIVE | rights::GRANT, 0), 0);
    assert_eq!(cap_grant(PROC_COWFS, EP_BLK, fs::SLOT_BLK_EP, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_COWFS, SHM_BLK, fs::SLOT_BLK_SHM, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    let _ = thread_create(PROC_COWFS, fe, fs_st, 0, 0).unwrap();

    let (de, ds) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 3, 64, PROC_DISP, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_DISP, EP_DISP, display::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_DISP, demo::INIT_SLOT_FB_MMIO, display::SLOT_FB_MMIO, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    assert_eq!(cap_grant(PROC_DISP, demo::INIT_SLOT_FB_INFO, display::SLOT_FB_INFO, rights::READ | rights::MAP, 0), 0);
    assert_eq!(cap_grant(PROC_DISP, BACKBUF_SLOT, display::SLOT_BACKBUF, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    let _ = cap_drop(demo::INIT_SLOT_FB_MMIO);
    let _ = cap_drop(demo::INIT_SLOT_FB_INFO);
    let _ = thread_create(PROC_DISP, de, ds, backbuf_pages, 0).unwrap();

    let (ie, is_t) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 4, 32, PROC_INPUT, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_INPUT, EP_INPUT, input::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_INPUT, demo::INIT_SLOT_PS2_IOPORT, input::SLOT_PS2_IOPORT, rights::READ | rights::WRITE, 0), 0);
    assert_eq!(cap_grant(PROC_INPUT, demo::INIT_SLOT_PS2_IRQ_KBD, input::SLOT_IRQ_KBD, rights::IRQ_WAIT | rights::IRQ_ACK, 0), 0);
    assert_eq!(cap_grant(PROC_INPUT, demo::INIT_SLOT_PS2_IRQ_MOUSE, input::SLOT_IRQ_MOUSE, rights::IRQ_WAIT | rights::IRQ_ACK, 0), 0);
    if has_vi {
        let _ = cap_grant(PROC_INPUT, TMP_VI_MMIO, input::SLOT_VIRTIO_MMIO, rights::READ | rights::WRITE | rights::MAP, 0);
        let _ = cap_grant(PROC_INPUT, TMP_VI_IRQ, input::SLOT_VIRTIO_IRQ, rights::IRQ_WAIT | rights::IRQ_ACK, 0);
    }
    let _ = thread_create(PROC_INPUT, ie, is_t, u64::from(has_vi), 0).unwrap();
    if has_vi {
        let _ = ipc_call(EP_INPUT, input::LABEL_VIRTIO_HANDSHAKE, vi_offsets.0, vi_offsets.1, vi_offsets.2, CAP_NONE, CAP_NONE);
    }

    let (ce, cs) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 5, 32_768, PROC_COMP, rights::READ | rights::MANAGE).unwrap();
    assert_eq!(cap_grant(PROC_COMP, EP_COMP, compositor::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(
        cap_grant(
            PROC_COMP,
            EP_COMP,
            compositor::SLOT_CLIENT_EP,
            rights::SEND | rights::DERIVE | rights::GRANT | rights::REVOKE,
            0
        ),
        0
    );
    assert_eq!(cap_grant(PROC_COMP, EP_DISP, compositor::SLOT_DISPLAY_EP, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_COMP, EP_INPUT, compositor::SLOT_INPUT_EP, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_COMP, BACKBUF_SLOT, compositor::SLOT_BACKBUF, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    let _ = thread_create(PROC_COMP, ce, cs, 0, 0).unwrap();

    // Give compositor a send+derive notification cap so it can store its own badged handle.
    if cap_derive(
        SLOT_INIT_NOTIFY,
        rights::SEND | rights::GRANT | rights::DERIVE,
        notif::DIRTY,
        SLOT_INIT_NOTIFY_SEND,
    ) == 0
    {
        let _ = ipc_call(EP_COMP, compositor::LABEL_SET_NOTIFY, 0, 0, 0, SLOT_INIT_NOTIFY_SEND, CAP_NONE);
        let _ = cap_drop(SLOT_INIT_NOTIFY_SEND);
    }

    let (poe, pos) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 6, 512, PROC_PORTAL, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_PORTAL, EP_PORTAL, portal::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(
        cap_grant(
            PROC_PORTAL,
            EP_PORTAL,
            portal::SLOT_CLIENT_EP,
            rights::SEND | rights::DERIVE | rights::GRANT | rights::REVOKE,
            0
        ),
        0
    );
    let _ = thread_create(PROC_PORTAL, poe, pos, 0, 0).unwrap();

    let (pme, pms) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_PKGMGR, 2048, PROC_PKGMGR, rights::READ | rights::MANAGE).unwrap();
    assert_eq!(cap_grant(PROC_PKGMGR, EP_PKGMGR, pkgmgr::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_PKGMGR, EP_FS, pkgmgr::SLOT_FS_ADMIN_EP, rights::SEND, 0), 0);
    assert_eq!(cap_derive(EP_FS, rights::SEND | rights::GRANT, fs::BADGE_PKGSTORE, TMP_FS_PKGSTORE_EP), 0);
    assert_eq!(cap_grant(PROC_PKGMGR, TMP_FS_PKGSTORE_EP, pkgmgr::SLOT_FS_PKGSTORE_EP, rights::SEND, 0), 0);
    let _ = cap_drop(TMP_FS_PKGSTORE_EP);
    assert_eq!(
        cap_grant(
            PROC_PKGMGR,
            demo::INIT_SLOT_PUBKEY,
            pkgmgr::SLOT_PUBKEY_MEM,
            rights::READ | rights::MAP | rights::GRANT | rights::DERIVE,
            0
        ),
        0
    );
    let _ = thread_create(PROC_PKGMGR, pme, pms, 0, 0).unwrap();

    let _ = ipc_call(EP_COMP, compositor::LABEL_REGISTER_CLIENT, compositor::pack_rect_u16(0, 0, 5, 6), 0, 0, CAP_NONE, TMP_CLIENT_EP).unwrap();
    let (pae, pas) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_PANEL, 2048, PROC_PANEL, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_PANEL, TMP_CLIENT_EP, 1, rights::SEND | rights::DERIVE | rights::GRANT, 0), 0);
    assert_eq!(cap_grant(PROC_PANEL, EP_PKGMGR, 4, rights::SEND, 0), 0);
    assert_eq!(
        cap_derive(
            EP_PORTAL,
            rights::SEND | rights::GRANT,
            portal::BADGE_APPROVER,
            TMP_PORTAL_APPROVER
        ),
        0
    );
    assert_eq!(cap_grant(PROC_PANEL, TMP_PORTAL_APPROVER, 5, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_PANEL, SLOT_OS_CTL_SHM, 7, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    assert_eq!(cap_grant(PROC_PANEL, SLOT_INIT_NOTIFY, 9, rights::SEND, notif::OS_CTL), 0);
    let _ = cap_drop(TMP_PORTAL_APPROVER);
    let _ = cap_drop(TMP_CLIENT_EP);
    let _ = thread_create(PROC_PANEL, pae, pas, 0, 1).unwrap();

    assert!(bind_pkgmgr_meta_shm(EP_PKGMGR), "failed binding pkgmgr meta SHM");

    let mut running = [const { RunningApp::empty(0) }; MAX_RUNNING_APPS];
    for (i, r) in running.iter_mut().enumerate() {
        *r = RunningApp::empty(i);
    }

    let st0 = ipc_call(EP_PKGMGR, pkgmgr::LABEL_LIST_COUNT, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    if st0.label != pkgmgr::OK {
        uprintln!(
            "[init] Storage unavailable (cowfs read-only safe mode, status={}); skipping app launch",
            st0.w1
        );
    } else {
        let pre_count = st0.w0;

        #[cfg(feature = "p0-tests")]
        if pre_count == 0 {
            run_p1_10_idle_and_timer_test();
            run_p1_11_chunked_fs_test(EP_FS);
            run_p1_12_compositor_clients_and_surfaces_test(EP_COMP, EP_DISP);
            run_p0_1_cowfs_shm_isolation_test(EP_FS);
            run_p0_3_portal_security_and_p0_1_portal_shm_tests(EP_PORTAL);
            run_p0_4_pkg_trust_and_oversize_test(EP_PKGMGR, EP_FS);
            run_p1_8_dynamic_registry_and_pkgstore_test(EP_PKGMGR, EP_FS);
            run_p1_9_os_panel_controls_test(EP_PKGMGR, EP_FS, &mut running);
            run_p0_6_fullscreen_focus_test(EP_COMP, EP_DISP);
            run_p0_2_compositor_revoke_test(EP_COMP);
            run_p0_2_grandchild_revoke_test(EP_COMP);
            run_p0_2_quota_stress_tests(EP_COMP, EP_FS);
            run_p0_2_portal_unregister_test(EP_PORTAL);
        }

        #[cfg(feature = "demo-scenario")]
        run_demo_scenario(pre_count, &mut running);

        #[cfg(not(feature = "demo-scenario"))]
        {
            if pre_count == 0 {
                uprintln!("[init] Desktop ready (0 apps installed; OS Management panel only)");
            } else {
                uprintln!("[init] Launching persisted user apps (installed_count={pre_count})");
                if let Ok(list) = ipc_call(EP_PKGMGR, pkgmgr::LABEL_LIST_APPS, 0, 0, 0, CAP_NONE, CAP_NONE) {
                    if list.label == pkgmgr::OK {
                        let max_launch = (list.w0 as usize).min(MAX_RUNNING_APPS);
                        for i in 0..max_launch {
                            let (app_slot, _, _) = read_listed_app_entry(i);
                            let _ = start_running_app(&mut running, app_slot, None);
                        }
                        if (list.w0 as usize) > max_launch {
                            uprintln!(
                                "[init] Note: {} apps installed; launched first {max_launch} (compositor limit)",
                                list.w0
                            );
                        }
                    }
                }
            }
        }
    }

    // Arm a single low-rate 50 ms periodic timer solely for input polling;
    // os_ctl commands and compositor dirty commits wake `init` immediately.
    let _ = ipc_call(EP_COMP, compositor::LABEL_TICK, 0, 0, 0, CAP_NONE, CAP_NONE);
    let _ = timer_arm(
        SLOT_INIT_NOTIFY,
        notif::TIMER,
        INPUT_POLL_PERIOD_TICKS,
        INPUT_POLL_PERIOD_TICKS,
    );
    loop {
        let Ok(bits) = notify_wait(SLOT_INIT_NOTIFY) else {
            return -1;
        };
        if (bits & notif::OS_CTL) != 0 {
            poll_os_ctl_mailbox(&mut running);
        }
        if (bits & (notif::TIMER | notif::DIRTY)) != 0 {
            let _ = ipc_call(EP_COMP, compositor::LABEL_TICK, 0, 0, 0, CAP_NONE, CAP_NONE);
        }
    }
}

user_entry!(init_main);
