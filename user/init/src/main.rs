// user/init/src/main.rs
#![no_std]
#![no_main]

//! Phase 5 root orchestrator:
//!   1. Starts pci-bus, virtio-blk, cowfs, display, input, compositor, portal, pkgmgr.
//!   2. Boots to an EMPTY desktop showing ONLY the OS Management panel (`os-panel`).
//!   3. Drives the Phase 5 demo lifecycle (verify Ed25519 -> deny STORAGE on music-mock ->
//!      install text-editor + rogue-app -> approve portal -> uninstall music+rogue with
//!      zero-residue proof -> reboot verifies only text-editor persists!).

use userlib::{
    CAP_NONE, blk, cap_drop, cap_grant, compositor, demo, display, ep_create, fs, input, ipc_call,
    mem_create, pci, perm, pkgmgr, portal, proc_spawn, rights, thread_create, uprintln,
    user_entry, yield_now,
};

const EP_PCI: u32 = 30;
const EP_BLK: u32 = 31;
const SHM_BLK: u32 = 32;
const EP_FS: u32 = 33;
const SHM_FS: u32 = 34;
const EP_DISP: u32 = 35;
const EP_INPUT: u32 = 36;
const EP_COMP: u32 = 37;
const BACKBUF_SLOT: u32 = 38;
const EP_PORTAL: u32 = 39;
const SHM_PORTAL: u32 = 40;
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
const PROC_APP_BASE: u32 = 60; // slots 60..62

const TMP_BLK_MMIO: u32 = 70;
const TMP_BLK_IRQ: u32 = 71;
const TMP_VI_MMIO: u32 = 72;
const TMP_VI_IRQ: u32 = 73;
const TMP_CLIENT_EP: u32 = 74;
const TMP_APP_VOL: u32 = 75;
const TMP_PKG_BLOB: u32 = 76;

fn launch_wasm_app(
    ep_pkgmgr: u32,
    ep_comp: u32,
    ep_portal: u32,
    shm_fs: u32,
    shm_portal: u32,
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

    let linfo = ipc_call(
        ep_pkgmgr,
        pkgmgr::LABEL_GET_LAUNCH_INFO,
        pkg_idx as u64,
        0,
        0,
        CAP_NONE,
        TMP_APP_VOL,
    )
    .ok()?;
    if linfo.label != pkgmgr::OK {
        return None;
    }
    let granted = linfo.w0 as u32;
    let has_vol = linfo.cap_transferred;

    let pblob = ipc_call(
        ep_pkgmgr,
        pkgmgr::LABEL_GET_PKG_BLOB,
        pkg_idx as u64,
        0,
        0,
        CAP_NONE,
        TMP_PKG_BLOB,
    )
    .ok()?;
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

    let (e, s) = proc_spawn(
        demo::INIT_SLOT_SELF,
        demo::INIT_SLOT_MOD_BASE + 7, // wasm-host
        4096,                         // 16 MiB quota for wasmi + text-engine heap
        proc_slot,
        rights::READ,
    )
    .ok()?;

    assert_eq!(cap_grant(proc_slot, TMP_CLIENT_EP, 1, rights::SEND | rights::DERIVE | rights::GRANT, 0), 0);
    assert_eq!(cap_grant(proc_slot, TMP_PKG_BLOB, 2, rights::READ | rights::MAP, 0), 0);
    if has_vol && (granted & perm::STORAGE) != 0 {
        let _ = cap_grant(proc_slot, TMP_APP_VOL, 3, rights::SEND | rights::DERIVE | rights::GRANT, 0);
        let _ = cap_grant(proc_slot, shm_fs, 4, rights::READ | rights::WRITE | rights::MAP, 0);
    }
    if (granted & perm::PORTAL) != 0 {
        let _ = cap_grant(proc_slot, ep_portal, 5, rights::SEND, 0);
        let _ = cap_grant(proc_slot, shm_portal, 6, rights::READ | rights::WRITE | rights::MAP, 0);
    }
    let _ = cap_drop(TMP_APP_VOL);
    let _ = cap_drop(TMP_PKG_BLOB);
    let _ = cap_drop(TMP_CLIENT_EP);

    let arg0 = (granted as u64) | (pkg_len << 32);
    let _ = thread_create(proc_slot, e, s, arg0, 1).ok()?;
    Some(comp_badge)
}

fn init_main(ecam_buses: u64) -> i64 {
    uprintln!("[init] MyOS v0.5.0 boot (ecam_buses={ecam_buses})");

    for ep in [EP_PCI, EP_BLK, EP_FS, EP_DISP, EP_INPUT, EP_COMP, EP_PORTAL, EP_PKGMGR] {
        assert_eq!(ep_create(ep), 0);
    }
    assert_eq!(mem_create(blk::SHM_PAGES, SHM_BLK), 0);
    assert_eq!(mem_create(fs::SHM_PAGES, SHM_FS), 0);
    assert_eq!(mem_create(compositor::CLIENT_SURFACE_MAX_PAGES, BACKBUF_SLOT), 0);
    assert_eq!(mem_create(portal::SHM_PAGES, SHM_PORTAL), 0);

    // 1. PCI + virtio-blk + cowfs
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

    let (fe, fs_st) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 2, 32, PROC_COWFS, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_COWFS, EP_FS, fs::SLOT_ADMIN_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_COWFS, EP_FS, fs::SLOT_VOL_EP, rights::SEND | rights::DERIVE | rights::GRANT, 0), 0);
    assert_eq!(cap_grant(PROC_COWFS, EP_BLK, fs::SLOT_BLK_EP, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_COWFS, SHM_BLK, fs::SLOT_BLK_SHM, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    assert_eq!(cap_grant(PROC_COWFS, SHM_FS, fs::SLOT_FS_SHM, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    let _ = thread_create(PROC_COWFS, fe, fs_st, 0, 0).unwrap();

    // 2. Display + Input + Compositor + Portal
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
    assert_eq!(cap_grant(PROC_COMP, EP_COMP, compositor::SLOT_CLIENT_EP, rights::SEND | rights::DERIVE | rights::GRANT, 0), 0);
    assert_eq!(cap_grant(PROC_COMP, EP_DISP, compositor::SLOT_DISPLAY_EP, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_COMP, EP_INPUT, compositor::SLOT_INPUT_EP, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_COMP, BACKBUF_SLOT, compositor::SLOT_BACKBUF, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    let _ = thread_create(PROC_COMP, ce, cs, 0, 0).unwrap();

    let (poe, pos) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 6, 32, PROC_PORTAL, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_PORTAL, EP_PORTAL, portal::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_PORTAL, SHM_PORTAL, portal::SLOT_SHM, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    let _ = thread_create(PROC_PORTAL, poe, pos, 0, 0).unwrap();

    // 3. Immutable package manager (`pkgmgr`) owning user pubkey, `.pkg` blobs, and cowfs admin.
    let (pme, pms) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_PKGMGR, 2048, PROC_PKGMGR, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_PKGMGR, EP_PKGMGR, pkgmgr::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_PKGMGR, EP_FS, pkgmgr::SLOT_FS_ADMIN_EP, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_PKGMGR, SHM_FS, pkgmgr::SLOT_FS_SHM, rights::READ | rights::WRITE | rights::MAP, 0), 0);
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

    // 4. Launch ONLY the built-in OS Management panel onto the empty grid desktop.
    let _ = ipc_call(EP_COMP, compositor::LABEL_REGISTER_CLIENT, compositor::pack_rect_u16(0, 0, 5, 6), 0, 1, CAP_NONE, TMP_CLIENT_EP).unwrap();
    let (pae, pas) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_PANEL, 2048, PROC_PANEL, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_PANEL, TMP_CLIENT_EP, 1, rights::SEND | rights::DERIVE | rights::GRANT, 0), 0);
    assert_eq!(cap_grant(PROC_PANEL, EP_PKGMGR, 4, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_PANEL, EP_PORTAL, 5, rights::SEND, 0), 0);
    let _ = cap_drop(TMP_CLIENT_EP);
    let _ = thread_create(PROC_PANEL, pae, pas, 0, 1).unwrap();

    let st0 = ipc_call(EP_PKGMGR, pkgmgr::LABEL_LIST_COUNT, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let pre_mask = st0.w0;
    let is_reboot_boot = pre_mask != 0;

    if !is_reboot_boot {
        uprintln!("[init] Empty grid desktop ready (0 apps installed; OS Management panel only)");
        for i in 0..pkgmgr::PKG_COUNT {
            let _ = ipc_call(EP_PKGMGR, pkgmgr::LABEL_VERIFY_PKG, i as u64, 0, 0, CAP_NONE, CAP_NONE);
        }

        // Install music-mock WITH STORAGE DENIED to prove indistinguishable graceful degradation.
        let music_grants = perm::TEXT | perm::TIME | perm::LOG;
        let _ = ipc_call(EP_PKGMGR, pkgmgr::LABEL_INSTALL_PKG, pkgmgr::PKG_IDX_MUSIC as u64, music_grants as u64, 0, CAP_NONE, CAP_NONE);
        // Install text-editor with full requested permissions.
        let editor_grants = perm::STORAGE | perm::PORTAL | perm::TEXT | perm::INPUT | perm::LOG;
        let _ = ipc_call(EP_PKGMGR, pkgmgr::LABEL_INSTALL_PKG, pkgmgr::PKG_IDX_EDITOR as u64, editor_grants as u64, 0, CAP_NONE, CAP_NONE);
        // Install rogue-app (requests 0 permissions, granted 0).
        let _ = ipc_call(EP_PKGMGR, pkgmgr::LABEL_INSTALL_PKG, pkgmgr::PKG_IDX_ROGUE as u64, 0, 0, CAP_NONE, CAP_NONE);

        let b_music = launch_wasm_app(EP_PKGMGR, EP_COMP, EP_PORTAL, SHM_FS, SHM_PORTAL, pkgmgr::PKG_IDX_MUSIC, PROC_APP_BASE, 5, 0, 3, 3, 0);
        let _b_editor = launch_wasm_app(EP_PKGMGR, EP_COMP, EP_PORTAL, SHM_FS, SHM_PORTAL, pkgmgr::PKG_IDX_EDITOR, PROC_APP_BASE + 1, 8, 0, 8, 6, 1);
        let b_rogue = launch_wasm_app(EP_PKGMGR, EP_COMP, EP_PORTAL, SHM_FS, SHM_PORTAL, pkgmgr::PKG_IDX_ROGUE, PROC_APP_BASE + 2, 5, 4, 3, 3, 0);

        for _ in 0..40 {
            let _ = ipc_call(EP_COMP, compositor::LABEL_TICK, 0, 0, 0, CAP_NONE, CAP_NONE);
            yield_now();
        }
        // User approves pending file-picker portal export from text-editor.
        let _ = ipc_call(EP_PORTAL, portal::LABEL_APPROVE, 0, 0, 0, CAP_NONE, CAP_NONE);

        // Demonstrate clean zero-residue uninstall of music-mock and rogue-app.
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
        uprintln!("[init] Reboot check: persistent installed_mask={pre_mask:#x} (expect 0x2 = text-editor only)");
        assert_eq!(pre_mask, 1 << pkgmgr::PKG_IDX_EDITOR, "Uninstalled app reappeared!");
        let _ = launch_wasm_app(EP_PKGMGR, EP_COMP, EP_PORTAL, SHM_FS, SHM_PORTAL, pkgmgr::PKG_IDX_EDITOR, PROC_APP_BASE + 1, 6, 0, 9, 6, 1);
        uprintln!("[init] PHASE 5 REBOOT PERSISTENCE: PASS");
    }

    loop {
        let _ = ipc_call(EP_COMP, compositor::LABEL_TICK, 0, 0, 0, CAP_NONE, CAP_NONE);
        yield_now();
    }
}

user_entry!(init_main);
