// user/init/src/main.rs
#![no_std]
#![no_main]

//! Phase 4 desktop orchestrator: launches `pci-bus`, `display`, `input`, `compositor`,
//! and four demo clients (`demo-color` 2x3, `demo-color` 4x4, `demo-text` 8x6, `demo-crash` 2x3).

use userlib::{
    CAP_NONE, cap_drop, cap_grant, compositor, demo, display, ep_create, input, ipc_call,
    mem_create, pci, proc_spawn, rights, thread_create, uprintln, user_entry, yield_now,
};

const EP_PCI: u32 = 20;
const EP_DISP: u32 = 21;
const EP_INPUT: u32 = 22;
const EP_COMP: u32 = 23;
const BACKBUF_SLOT: u32 = 24;

const PROC_PCI: u32 = 30;
const PROC_DISP: u32 = 31;
const PROC_INPUT: u32 = 32;
const PROC_COMP: u32 = 33;
const PROC_C1: u32 = 34;
const PROC_C2: u32 = 35;
const PROC_TEXT: u32 = 36;
const PROC_CRASH: u32 = 37;

const TMP_VI_MMIO: u32 = 40;
const TMP_VI_IRQ: u32 = 41;
const TMP_CLIENT_EP: u32 = 42;

fn grant_client_ep(target_proc: u32, dst_slot: u32) {
    assert_eq!(
        cap_grant(
            target_proc,
            TMP_CLIENT_EP,
            dst_slot,
            rights::SEND | rights::DERIVE | rights::GRANT,
            0
        ),
        0
    );
    let _ = cap_drop(TMP_CLIENT_EP);
}

fn init_main(ecam_buses: u64) -> i64 {
    uprintln!("[init] MyOS v0.4.0 desktop bootstrap (ecam_buses={ecam_buses})");

    assert_eq!(ep_create(EP_PCI), 0);
    assert_eq!(ep_create(EP_DISP), 0);
    assert_eq!(ep_create(EP_INPUT), 0);
    assert_eq!(ep_create(EP_COMP), 0);

    let mut has_vi = false;
    let mut vi_offsets = (0u64, 0u64, 0u64);
    if ecam_buses > 0 {
        let (pci_e, pci_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE, 16, PROC_PCI, rights::READ).unwrap();
        assert_eq!(cap_grant(PROC_PCI, EP_PCI, pci::SLOT_EP, rights::RECV, 0), 0);
        assert_eq!(
            cap_grant(PROC_PCI, demo::INIT_SLOT_PCI_ROOT, pci::SLOT_PCI_ROOT, rights::MANAGE | rights::GRANT | rights::DERIVE | rights::REVOKE, 0),
            0
        );
        assert_eq!(
            cap_grant(PROC_PCI, demo::INIT_SLOT_ECAM_MMIO, pci::SLOT_ECAM_MMIO, rights::READ | rights::WRITE | rights::MAP, 0),
            0
        );
        let _ = cap_drop(demo::INIT_SLOT_PCI_ROOT);
        let _ = cap_drop(demo::INIT_SLOT_ECAM_MMIO);
        let _ = thread_create(PROC_PCI, pci_e, pci_s, ecam_buses, 0).unwrap();

        if let Ok(vi) = ipc_call(EP_PCI, pci::LABEL_FIND_VIRTIO_INPUT, 0, 0, 0, CAP_NONE, TMP_VI_MMIO) {
            if vi.cap_transferred {
                vi_offsets = (vi.w0, vi.w1, vi.w2);
                let _ = ipc_call(EP_PCI, pci::LABEL_GET_INPUT_IRQ, 0, 0, 0, CAP_NONE, TMP_VI_IRQ);
                has_vi = true;
            }
        }
    }

    assert_eq!(mem_create(compositor::CLIENT_SURFACE_MAX_PAGES, BACKBUF_SLOT), 0);

    let (d_e, d_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 1, 64, PROC_DISP, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_DISP, EP_DISP, display::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_DISP, demo::INIT_SLOT_FB_MMIO, display::SLOT_FB_MMIO, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    assert_eq!(cap_grant(PROC_DISP, demo::INIT_SLOT_FB_INFO, display::SLOT_FB_INFO, rights::READ | rights::MAP, 0), 0);
    assert_eq!(cap_grant(PROC_DISP, BACKBUF_SLOT, display::SLOT_BACKBUF, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    let _ = cap_drop(demo::INIT_SLOT_FB_MMIO);
    let _ = cap_drop(demo::INIT_SLOT_FB_INFO);
    let _ = thread_create(PROC_DISP, d_e, d_s, 0, 0).unwrap();

    let fb_info = ipc_call(EP_DISP, display::LABEL_INFO, 0, 0, 0, CAP_NONE, CAP_NONE).unwrap();
    let is_bgr = (fb_info.w2 >> 32) == 1;

    let (in_e, in_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 2, 32, PROC_INPUT, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_INPUT, EP_INPUT, input::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_INPUT, demo::INIT_SLOT_PS2_IOPORT, input::SLOT_PS2_IOPORT, rights::READ | rights::WRITE, 0), 0);
    assert_eq!(cap_grant(PROC_INPUT, demo::INIT_SLOT_PS2_IRQ_KBD, input::SLOT_IRQ_KBD, rights::IRQ_WAIT | rights::IRQ_ACK, 0), 0);
    assert_eq!(cap_grant(PROC_INPUT, demo::INIT_SLOT_PS2_IRQ_MOUSE, input::SLOT_IRQ_MOUSE, rights::IRQ_WAIT | rights::IRQ_ACK, 0), 0);
    if has_vi {
        let _ = cap_grant(PROC_INPUT, TMP_VI_MMIO, input::SLOT_VIRTIO_MMIO, rights::READ | rights::WRITE | rights::MAP, 0);
        let _ = cap_grant(PROC_INPUT, TMP_VI_IRQ, input::SLOT_VIRTIO_IRQ, rights::IRQ_WAIT | rights::IRQ_ACK, 0);
        let _ = cap_drop(TMP_VI_MMIO);
        let _ = cap_drop(TMP_VI_IRQ);
    }
    let _ = thread_create(PROC_INPUT, in_e, in_s, u64::from(has_vi), 0).unwrap();
    if has_vi {
        let _ = ipc_call(EP_INPUT, input::LABEL_VIRTIO_HANDSHAKE, vi_offsets.0, vi_offsets.1, vi_offsets.2, CAP_NONE, CAP_NONE);
    }

    let (co_e, co_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 3, 12_288, PROC_COMP, rights::READ | rights::MANAGE).unwrap();
    assert_eq!(cap_grant(PROC_COMP, EP_COMP, compositor::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_COMP, EP_COMP, compositor::SLOT_CLIENT_EP, rights::SEND | rights::DERIVE | rights::GRANT, 0), 0);
    assert_eq!(cap_grant(PROC_COMP, EP_DISP, compositor::SLOT_DISPLAY_EP, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_COMP, EP_INPUT, compositor::SLOT_INPUT_EP, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_COMP, BACKBUF_SLOT, compositor::SLOT_BACKBUF, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    let _ = thread_create(PROC_COMP, co_e, co_s, 0, 0).unwrap();

    // Client 1: demo-color (2x3 at 0,0) - teal
    let _ = ipc_call(EP_COMP, compositor::LABEL_REGISTER_CLIENT, compositor::pack_rect_u16(0, 0, 2, 3), 0, 0, CAP_NONE, TMP_CLIENT_EP).unwrap();
    let (c1_e, c1_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 4, 32, PROC_C1, rights::READ).unwrap();
    grant_client_ep(PROC_C1, 1);
    let _ = thread_create(PROC_C1, c1_e, c1_s, 0x000284C7_000369A1, 1).unwrap();

    // Client 2: demo-color (4x4 at 2,0) - emerald
    let _ = ipc_call(EP_COMP, compositor::LABEL_REGISTER_CLIENT, compositor::pack_rect_u16(2, 0, 4, 4), 0, 0, CAP_NONE, TMP_CLIENT_EP).unwrap();
    let (c2_e, c2_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 4, 32, PROC_C2, rights::READ).unwrap();
    grant_client_ep(PROC_C2, 1);
    let _ = thread_create(PROC_C2, c2_e, c2_s, 0x00059669_00047857, 1).unwrap();

    // Client 3: demo-text (8x6 at 6,0) - focused bilingual Persian/English input box (8 MiB frame quota for heap).
    let _ = ipc_call(EP_COMP, compositor::LABEL_REGISTER_CLIENT, compositor::pack_rect_u16(6, 0, 8, 6), 0, 1, CAP_NONE, TMP_CLIENT_EP).unwrap();
    let (tx_e, tx_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 5, 2048, PROC_TEXT, rights::READ).unwrap();
    grant_client_ep(PROC_TEXT, 1);
    let _ = thread_create(PROC_TEXT, tx_e, tx_s, u64::from(is_bgr), 1).unwrap();

    // Client 4: demo-crash (2x3 at 14,6) - intentionally crashes; compositor survives!
    let _ = ipc_call(EP_COMP, compositor::LABEL_REGISTER_CLIENT, compositor::pack_rect_u16(14, 6, 2, 3), 0, 0, CAP_NONE, TMP_CLIENT_EP).unwrap();
    let (cr_e, cr_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 6, 16, PROC_CRASH, rights::READ).unwrap();
    grant_client_ep(PROC_CRASH, 1);
    let _ = thread_create(PROC_CRASH, cr_e, cr_s, 0, 1).unwrap();

    uprintln!("[init] Desktop live! (Tab: focus, Ctrl+G: 16x9/4x3, Ctrl+Space: US/FA, F11: fullscreen)");

    let mut tick = 0u64;
    loop {
        let _ = ipc_call(EP_COMP, compositor::LABEL_TICK, 0, 0, 0, CAP_NONE, CAP_NONE);
        tick += 1;
        if tick == 45 {
            uprintln!("[init] Auto-test: switching grid live 16x9 -> 4x3");
            let _ = ipc_call(EP_COMP, compositor::LABEL_SET_GRID, 4, 3, 0, CAP_NONE, CAP_NONE);
        } else if tick == 90 {
            uprintln!("[init] Auto-test: switching grid back 4x3 -> 16x9");
            let _ = ipc_call(EP_COMP, compositor::LABEL_SET_GRID, 16, 9, 0, CAP_NONE, CAP_NONE);
        }
        yield_now();
    }
}

user_entry!(init_main);
