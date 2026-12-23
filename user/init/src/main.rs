// user/init/src/main.rs
#![no_std]
#![no_main]

//! Root orchestrator (v0.6.0 Step 2 / P0-2):
//! Adds `proc_kill` on uninstall, generation-tagged compositor badges, surface
//! revocation + zeroing, and automated P0-1 + P0-2 verification tests.

use fslib::{bind_volume_shm, close_volume, create_volume, delete_volume, open_volume};
use userlib::{
    CAP_NONE, blk, cap_drop, cap_grant, compositor, demo, display, ep_create, fs, input, ipc_call,
    mem_create, mem_map, mem_unmap, pci, perm, pkgmgr, portal, proc_kill, proc_spawn, rights,
    thread_create, uprintln, user_entry, yield_now,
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

const TMP_BLK_MMIO: u32 = 70;
const TMP_BLK_IRQ: u32 = 71;
const TMP_VI_MMIO: u32 = 72;
const TMP_VI_IRQ: u32 = 73;
const TMP_CLIENT_EP: u32 = 74;
const TMP_APP_VOL: u32 = 75;
const TMP_PKG_BLOB: u32 = 76;
const TMP_PORTAL_APP_EP: u32 = 77;

const TMP_T_VOL_A: u32 = 80;
const TMP_T_SHM_A: u32 = 81;
const TMP_T_VOL_B: u32 = 82;
const TMP_T_SHM_B: u32 = 83;
const TMP_P_EP_A: u32 = 84;
const TMP_P_SHM_A: u32 = 85;
const TMP_P_EP_B: u32 = 86;
const TMP_P_SHM_B: u32 = 87;

const TMP_OLD_EP: u32 = 90;
const TMP_OLD_SURF: u32 = 91;
const TMP_NEW_EP: u32 = 92;
const TMP_NEW_SURF: u32 = 93;

const TEST_VA_A: u64 = 0x0000_0000_4700_0000;
const TEST_VA_B: u64 = 0x0000_0000_4710_0000;
const TEST_SURF_VA_OLD: u64 = 0x0000_0000_5800_0000;
const TEST_SURF_VA_NEW: u64 = 0x0000_0000_5900_0000;

fn run_p0_1_shm_isolation_tests(ep_fs: u32, ep_portal: u32) {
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

    let ra = ipc_call(ep_portal, portal::LABEL_REGISTER_CLIENT, 0, 0, 0, CAP_NONE, TMP_P_EP_A).unwrap();
    let rb = ipc_call(ep_portal, portal::LABEL_REGISTER_CLIENT, 0, 0, 0, CAP_NONE, TMP_P_EP_B).unwrap();
    assert!(ra.label == 0 && rb.label == 0);
    let sa = ipc_call(TMP_P_EP_A, portal::LABEL_GET_SHM, 0, 0, 0, CAP_NONE, TMP_P_SHM_A).unwrap();
    let sb = ipc_call(TMP_P_EP_B, portal::LABEL_GET_SHM, 0, 0, 0, CAP_NONE, TMP_P_SHM_B).unwrap();
    assert!(sa.cap_transferred && sb.cap_transferred);
    assert_eq!(mem_map(demo::INIT_SLOT_SELF, TMP_P_SHM_A, TEST_VA_A, rights::READ | rights::WRITE), 0);
    assert_eq!(mem_map(demo::INIT_SLOT_SELF, TMP_P_SHM_B, TEST_VA_B, rights::READ | rights::WRITE), 0);
    let p_secret = b"PORTAL_A_CLEAN!!";
    let p_poison = b"PORTAL_B_POISON!";
    unsafe {
        let a = TEST_VA_A as *mut u8;
        core::ptr::copy_nonoverlapping(name.as_ptr(), a.add(portal::NAME_OFF), name.len());
        core::ptr::copy_nonoverlapping(p_secret.as_ptr(), a.add(portal::DATA_OFF), p_secret.len());
        let b = TEST_VA_B as *mut u8;
        core::ptr::copy_nonoverlapping(name.as_ptr(), b.add(portal::NAME_OFF), name.len());
        core::ptr::copy_nonoverlapping(p_poison.as_ptr(), b.add(portal::DATA_OFF), p_poison.len());
    }
    assert_eq!(ipc_call(TMP_P_EP_A, portal::LABEL_EXPORT, name.len() as u64, p_secret.len() as u64, 0, CAP_NONE, CAP_NONE).unwrap().label, 0);
    assert_eq!(ipc_call(ep_portal, portal::LABEL_APPROVE, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap().label, 0);
    assert_eq!(ipc_call(TMP_P_EP_B, portal::LABEL_IMPORT, 64, 0, 0, CAP_NONE, CAP_NONE).unwrap().label, 0);
    let mut got_p = [0u8; 16];
    unsafe { core::ptr::copy_nonoverlapping((TEST_VA_B as *const u8).add(portal::DATA_OFF), got_p.as_mut_ptr(), 16); }
    let portal_pass = &got_p == p_secret;
    uprintln!("[test:p0-1] portal per-client SHM isolation: {}", if portal_pass { "PASS" } else { "FAIL" });
    let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_VA_A);
    let _ = mem_unmap(demo::INIT_SLOT_SELF, TEST_VA_B);
    let _ = cap_drop(TMP_P_SHM_A);
    let _ = cap_drop(TMP_P_SHM_B);
    let _ = cap_drop(TMP_P_EP_A);
    let _ = cap_drop(TMP_P_EP_B);
    assert!(portal_pass);
}

/// Automated P0-2 test: verifies badge generation increments on slot reuse,
/// old client's endpoint AND surface capabilities are revoked on removal, and
/// the new client's freshly allocated surface is strictly zeroed. Fails on v0.5.0.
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

    // Remove old client: compositor must zero surface, revoke both caps, and free frames.
    assert_eq!(ipc_call(ep_comp, compositor::LABEL_REMOVE_CLIENT, badge_old, 0, 0, CAP_NONE, CAP_NONE).unwrap().label, 0);

    // Register a new client reusing the vacated slot index.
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

    // Old endpoint capability and old surface capability must both be revoked by kernel.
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

fn launch_wasm_app(
    ep_pkgmgr: u32,
    ep_comp: u32,
    ep_portal: u32,
    pkg_idx: usize,
    proc_slot: u32,
    col: u16,
    row: u16,
    span_w: u16,
    span_h: u16,
    focus: u64,
) -> Option<u64> {
    let _ = cap_drop(TMP_APP_VOL);
    let _ = cap_drop(TMP_PKG_BLOB);
    let _ = cap_drop(TMP_CLIENT_EP);
    let _ = cap_drop(TMP_PORTAL_APP_EP);

    let linfo = ipc_call(ep_pkgmgr, pkgmgr::LABEL_GET_LAUNCH_INFO, pkg_idx as u64, 0, 0, CAP_NONE, TMP_APP_VOL).ok()?;
    if linfo.label != pkgmgr::OK {
        return None;
    }
    let granted = linfo.w0 as u32;
    let has_vol = linfo.cap_transferred;

    let pblob = ipc_call(ep_pkgmgr, pkgmgr::LABEL_GET_PKG_BLOB, pkg_idx as u64, 0, 0, CAP_NONE, TMP_PKG_BLOB).ok()?;
    if pblob.label != pkgmgr::OK || !pblob.cap_transferred {
        return None;
    }
    let pkg_len = pblob.w0;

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
        return None;
    }
    let comp_badge = reg.w0;

    let (e, s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 7, 4096, proc_slot, rights::READ).ok()?;

    assert_eq!(cap_grant(proc_slot, TMP_CLIENT_EP, 1, rights::SEND | rights::DERIVE | rights::GRANT, 0), 0);
    assert_eq!(cap_grant(proc_slot, TMP_PKG_BLOB, 2, rights::READ | rights::MAP, 0), 0);
    if has_vol && (granted & perm::STORAGE) != 0 {
        let _ = cap_grant(proc_slot, TMP_APP_VOL, 3, rights::SEND | rights::DERIVE | rights::GRANT, 0);
    }
    if (granted & perm::PORTAL) != 0 {
        if let Ok(pr) = ipc_call(ep_portal, portal::LABEL_REGISTER_CLIENT, 0, 0, 0, CAP_NONE, TMP_PORTAL_APP_EP) {
            if pr.label == 0 && pr.cap_transferred {
                let _ = cap_grant(proc_slot, TMP_PORTAL_APP_EP, 5, rights::SEND | rights::DERIVE | rights::GRANT, 0);
            }
        }
    }
    let _ = cap_drop(TMP_APP_VOL);
    let _ = cap_drop(TMP_PKG_BLOB);
    let _ = cap_drop(TMP_CLIENT_EP);
    let _ = cap_drop(TMP_PORTAL_APP_EP);

    let arg0 = (granted as u64) | (pkg_len << 32);
    let _ = thread_create(proc_slot, e, s, arg0, 1).ok()?;
    Some(comp_badge)
}

fn init_main(ecam_buses: u64) -> i64 {
    uprintln!("[init] MyOS v0.6.0 (P0-2) boot (ecam_buses={ecam_buses})");

    for ep in [EP_PCI, EP_BLK, EP_FS, EP_DISP, EP_INPUT, EP_COMP, EP_PORTAL, EP_PKGMGR] {
        assert_eq!(ep_create(ep), 0);
    }
    assert_eq!(mem_create(blk::SHM_PAGES, SHM_BLK), 0);
    assert_eq!(mem_create(compositor::CLIENT_SURFACE_MAX_PAGES, BACKBUF_SLOT), 0);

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
    let _ = thread_create(PROC_DISP, de, ds, 0, 0).unwrap();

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

    let (ce, cs) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 5, 14_336, PROC_COMP, rights::READ | rights::MANAGE).unwrap();
    assert_eq!(cap_grant(PROC_COMP, EP_COMP, compositor::SLOT_EP, rights::RECV, 0), 0);
    // Grant `REVOKE` on `SLOT_CLIENT_EP` so compositor can revoke removed clients' badges.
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

    let (poe, pos) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 6, 512, PROC_PORTAL, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_PORTAL, EP_PORTAL, portal::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_PORTAL, EP_PORTAL, portal::SLOT_CLIENT_EP, rights::SEND | rights::DERIVE | rights::GRANT, 0), 0);
    let _ = thread_create(PROC_PORTAL, poe, pos, 0, 0).unwrap();

    let (pme, pms) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_PKGMGR, 2048, PROC_PKGMGR, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_PKGMGR, EP_PKGMGR, pkgmgr::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_PKGMGR, EP_FS, pkgmgr::SLOT_FS_ADMIN_EP, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_PKGMGR, demo::INIT_SLOT_PUBKEY, pkgmgr::SLOT_PUBKEY_MEM, rights::READ | rights::MAP, 0), 0);
    for i in 0..pkgmgr::PKG_COUNT {
        assert_eq!(
            cap_grant(
                PROC_PKGMGR,
                demo::INIT_SLOT_PKG_BASE + i as u32,
                pkgmgr::SLOT_PKG_BASE + i as u32,
                rights::READ | rights::MAP | rights::GRANT | rights::DERIVE,
                0
            ),
            0
        );
    }
    let _ = thread_create(PROC_PKGMGR, pme, pms, 0, 0).unwrap();

    let _ = ipc_call(EP_COMP, compositor::LABEL_REGISTER_CLIENT, compositor::pack_rect_u16(0, 0, 5, 6), 0, 1, CAP_NONE, TMP_CLIENT_EP).unwrap();
    let (pae, pas) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_PANEL, 2048, PROC_PANEL, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_PANEL, TMP_CLIENT_EP, 1, rights::SEND | rights::DERIVE | rights::GRANT, 0), 0);
    assert_eq!(cap_grant(PROC_PANEL, EP_PKGMGR, 4, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_PANEL, EP_PORTAL, 5, rights::SEND, 0), 0);
    let _ = cap_drop(TMP_CLIENT_EP);
    let _ = thread_create(PROC_PANEL, pae, pas, 0, 1).unwrap();

    let st0 = ipc_call(EP_PKGMGR, pkgmgr::LABEL_LIST_COUNT, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    run_p0_1_shm_isolation_tests(EP_FS, EP_PORTAL);
    run_p0_2_compositor_revoke_test(EP_COMP);

    let pre_mask = st0.w0;
    let is_reboot_boot = pre_mask != 0;

    if !is_reboot_boot {
        uprintln!("[init] Empty grid desktop ready (0 apps installed; OS Management panel only)");
        for i in 0..pkgmgr::PKG_COUNT {
            let _ = ipc_call(EP_PKGMGR, pkgmgr::LABEL_VERIFY_PKG, i as u64, 0, 0, CAP_NONE, CAP_NONE);
        }
        let music_grants = perm::TEXT | perm::TIME | perm::LOG;
        let _ = ipc_call(EP_PKGMGR, pkgmgr::LABEL_INSTALL_PKG, pkgmgr::PKG_IDX_MUSIC as u64, music_grants as u64, 0, CAP_NONE, CAP_NONE);
        let editor_grants = perm::STORAGE | perm::PORTAL | perm::TEXT | perm::INPUT | perm::LOG;
        let _ = ipc_call(EP_PKGMGR, pkgmgr::LABEL_INSTALL_PKG, pkgmgr::PKG_IDX_EDITOR as u64, editor_grants as u64, 0, CAP_NONE, CAP_NONE);
        let _ = ipc_call(EP_PKGMGR, pkgmgr::LABEL_INSTALL_PKG, pkgmgr::PKG_IDX_ROGUE as u64, 0, 0, CAP_NONE, CAP_NONE);

        let b_music = launch_wasm_app(EP_PKGMGR, EP_COMP, EP_PORTAL, pkgmgr::PKG_IDX_MUSIC, PROC_APP_BASE, 5, 0, 3, 3, 0);
        let _b_editor = launch_wasm_app(EP_PKGMGR, EP_COMP, EP_PORTAL, pkgmgr::PKG_IDX_EDITOR, PROC_APP_BASE + 1, 8, 0, 8, 6, 1);
        let b_rogue = launch_wasm_app(EP_PKGMGR, EP_COMP, EP_PORTAL, pkgmgr::PKG_IDX_ROGUE, PROC_APP_BASE + 2, 5, 4, 3, 3, 0);

        for _ in 0..40 {
            let _ = ipc_call(EP_COMP, compositor::LABEL_TICK, 0, 0, 0, CAP_NONE, CAP_NONE);
            yield_now();
        }
        let _ = ipc_call(EP_PORTAL, portal::LABEL_APPROVE, 0, 0, 0, CAP_NONE, CAP_NONE);

        // Terminate app processes BEFORE removing compositor slots and deleting volumes (P0-2).
        let k_music = proc_kill(PROC_APP_BASE, -9);
        let k_music_again = proc_kill(PROC_APP_BASE, -9);
        let k_rogue = proc_kill(PROC_APP_BASE + 2, -9);
        let k_bad_type = proc_kill(EP_COMP, -9);
        let _ = cap_drop(PROC_APP_BASE);
        let _ = cap_drop(PROC_APP_BASE + 2);
        let kill_pass = k_music == 0 && k_rogue == 0 && k_music_again < 0 && k_bad_type < 0;
        uprintln!(
            "[test:p0-2] process kill on uninstall + invalid/repeat kill rejection: {}",
            if kill_pass { "PASS" } else { "FAIL" }
        );
        assert!(kill_pass);

        if let Some(b) = b_music {
            let _ = ipc_call(EP_COMP, compositor::LABEL_REMOVE_CLIENT, b, 0, 0, CAP_NONE, CAP_NONE);
        }
        if let Some(b) = b_rogue {
            let _ = ipc_call(EP_COMP, compositor::LABEL_REMOVE_CLIENT, b, 0, 0, CAP_NONE, CAP_NONE);
        }
        let _ = ipc_call(EP_PKGMGR, pkgmgr::LABEL_UNINSTALL_PKG, pkgmgr::PKG_IDX_MUSIC as u64, 0, 0, CAP_NONE, CAP_NONE);
        let _ = ipc_call(EP_PKGMGR, pkgmgr::LABEL_UNINSTALL_PKG, pkgmgr::PKG_IDX_ROGUE as u64, 0, 0, CAP_NONE, CAP_NONE);
        uprintln!("[init] PHASE 5 FIRST BOOT COMPLETE (only text-editor remains installed)");
    } else {
        uprintln!("[init] Reboot check: persistent installed_mask={pre_mask:#x} (expect 0x2)");
        assert_eq!(pre_mask, 1 << pkgmgr::PKG_IDX_EDITOR);
        let _ = launch_wasm_app(EP_PKGMGR, EP_COMP, EP_PORTAL, pkgmgr::PKG_IDX_EDITOR, PROC_APP_BASE + 1, 6, 0, 9, 6, 1);
        uprintln!("[init] PHASE 5 REBOOT PERSISTENCE: PASS");
    }

    loop {
        let _ = ipc_call(EP_COMP, compositor::LABEL_TICK, 0, 0, 0, CAP_NONE, CAP_NONE);
        yield_now();
    }
}

user_entry!(init_main);
