// user/init/src/main.rs
#![no_std]
#![no_main]

//! Root user-space bootstrap service launching Phase 2 regression demos and the
//! Phase 3 storage stack (`pci-bus` -> `virtio-blk` -> `cowfs` -> `fs-test`).

use userlib::{
    CAP_NONE, blk, cap_derive, cap_drop, cap_grant, cap_revoke, demo, ep_create, fs, ipc_call,
    mem_create, mem_map, pci, proc_spawn, rights, thread_create, uprintln, user_entry, yield_now,
};

const EP_ECHO: u32 = 11;
const SHM_ECHO: u32 = 12;
const XFER_ECHO: u32 = 13;
const EP_PCI: u32 = 14;
const EP_BLK: u32 = 15;
const SHM_BLK: u32 = 16;
const EP_FS: u32 = 17;
const SHM_FS: u32 = 18;

const PROC_SERVER: u32 = 20;
const PROC_CLIENT: u32 = 21;
const PROC_ROGUE: u32 = 22;
const PROC_CRASHER: u32 = 23;
const PROC_PCI: u32 = 24;
const PROC_BLK: u32 = 25;
const PROC_COWFS: u32 = 26;
const PROC_FSTEST: u32 = 27;

const REVOKE_PARENT: u32 = 30;
const REVOKE_CHILD: u32 = 31;
const TMP_DEV_MMIO: u32 = 32;
const TMP_DEV_IRQ: u32 = 33;

fn run_phase2_demos() {
    assert_eq!(ep_create(EP_ECHO), 0);
    assert_eq!(mem_create(1, SHM_ECHO), 0);
    assert_eq!(mem_create(1, XFER_ECHO), 0);

    assert_eq!(
        cap_derive(SHM_ECHO, rights::READ | rights::MAP | rights::DERIVE | rights::REVOKE, 0, REVOKE_PARENT),
        0
    );
    assert_eq!(cap_derive(REVOKE_PARENT, rights::READ | rights::MAP, 0, REVOKE_CHILD), 0);
    assert_eq!(cap_revoke(REVOKE_PARENT), 0);
    let post = mem_map(demo::INIT_SLOT_SELF, REVOKE_CHILD, 0x0000_0000_4200_0000, rights::READ);
    assert!(post < 0);
    uprintln!("[init] Capability derive + cascading revoke OK (rc={post})");

    let (srv_e, srv_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE, 16, PROC_SERVER, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_SERVER, EP_ECHO, demo::SVC_SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_SERVER, SHM_ECHO, demo::SVC_SLOT_SHM, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    assert_eq!(mem_map(PROC_SERVER, SHM_ECHO, demo::SHM_VIRT_ADDR, rights::READ | rights::WRITE), 0);

    let (cli_e, cli_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 1, 16, PROC_CLIENT, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_CLIENT, EP_ECHO, demo::SVC_SLOT_EP, rights::SEND, 0xC11E), 0);
    assert_eq!(cap_grant(PROC_CLIENT, SHM_ECHO, demo::SVC_SLOT_SHM, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    assert_eq!(cap_grant(PROC_CLIENT, XFER_ECHO, demo::SVC_SLOT_XFER, rights::READ | rights::WRITE | rights::MAP | rights::GRANT, 0), 0);
    assert_eq!(mem_map(PROC_CLIENT, SHM_ECHO, demo::SHM_VIRT_ADDR, rights::READ | rights::WRITE), 0);
    assert_eq!(mem_map(PROC_CLIENT, XFER_ECHO, demo::XFER_VIRT_ADDR, rights::READ | rights::WRITE), 0);

    let (rog_e, rog_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 2, 0, PROC_ROGUE, 0).unwrap();
    assert_eq!(cap_grant(PROC_ROGUE, SHM_ECHO, 1, rights::READ, 0), 0);

    let (cr_e, cr_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 3, 0, PROC_CRASHER, 0).unwrap();

    let _ = thread_create(PROC_SERVER, srv_e, srv_s, 0, 0).unwrap();
    let _ = thread_create(PROC_CLIENT, cli_e, cli_s, 0, 1).unwrap();
    let _ = thread_create(PROC_ROGUE, rog_e, rog_s, 0, 1).unwrap();
    let _ = thread_create(PROC_CRASHER, cr_e, cr_s, 0, 1).unwrap();
}

fn run_phase3_storage(ecam_buses: u64) {
    if ecam_buses == 0 {
        uprintln!("[init] WARN: no ACPI MCFG ECAM available; skipping Phase 3 storage");
        return;
    }

    assert_eq!(ep_create(EP_PCI), 0);
    assert_eq!(ep_create(EP_BLK), 0);
    assert_eq!(mem_create(blk::SHM_PAGES, SHM_BLK), 0);
    assert_eq!(ep_create(EP_FS), 0);
    assert_eq!(mem_create(fs::SHM_PAGES, SHM_FS), 0);

    // 1. Start pci-bus and transfer exclusive PCI root + ECAM capabilities to it.
    let (pci_e, pci_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 4, 16, PROC_PCI, rights::READ).unwrap();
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

    // Query virtio-blk MMIO + offsets and MSI-X IRQ capability from pci-bus.
    let bar_info = ipc_call(EP_PCI, pci::LABEL_FIND_VIRTIO_BLK, 0, 0, 0, CAP_NONE, TMP_DEV_MMIO)
        .expect("pci find virtio-blk");
    assert!(bar_info.cap_transferred, "pci-bus did not transfer BAR MMIO cap");
    let irq_info = ipc_call(EP_PCI, pci::LABEL_GET_BLK_IRQ, 0, 0, 0, CAP_NONE, TMP_DEV_IRQ)
        .expect("pci get irq");
    assert!(irq_info.cap_transferred, "pci-bus did not transfer IRQ cap");

    // 2. Start virtio-blk driver holding ONLY its own device MMIO, IRQ, and SHM.
    let (blk_e, blk_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 5, 64, PROC_BLK, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_BLK, EP_BLK, blk::SLOT_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_BLK, TMP_DEV_MMIO, blk::SLOT_MMIO, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    assert_eq!(cap_grant(PROC_BLK, TMP_DEV_IRQ, blk::SLOT_IRQ, rights::IRQ_WAIT | rights::IRQ_ACK, 0), 0);
    assert_eq!(cap_grant(PROC_BLK, SHM_BLK, blk::SLOT_SHM, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    let _ = cap_drop(TMP_DEV_MMIO);
    let _ = cap_drop(TMP_DEV_IRQ);
    let _ = thread_create(PROC_BLK, blk_e, blk_s, 0, 0).unwrap();

    // Send virtio PCI capability offsets to virtio-blk.
    let _ = ipc_call(EP_BLK, 0, bar_info.w0, bar_info.w1, bar_info.w2, CAP_NONE, CAP_NONE)
        .expect("virtio-blk handshake");

    // 3. Start cowfs service holding blk endpoint + both SHMs (NO raw PCI/MMIO/IRQ access!).
    let (fs_e, fs_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 6, 32, PROC_COWFS, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_COWFS, EP_FS, fs::SLOT_ADMIN_EP, rights::RECV, 0), 0);
    assert_eq!(cap_grant(PROC_COWFS, EP_FS, fs::SLOT_VOL_EP, rights::SEND | rights::DERIVE | rights::GRANT, 0), 0);
    assert_eq!(cap_grant(PROC_COWFS, EP_BLK, fs::SLOT_BLK_EP, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_COWFS, SHM_BLK, fs::SLOT_BLK_SHM, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    assert_eq!(cap_grant(PROC_COWFS, SHM_FS, fs::SLOT_FS_SHM, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    let _ = thread_create(PROC_COWFS, fs_e, fs_s, 0, 0).unwrap();

    // 4. Start fs-test client (admin cap for test orchestration + FS SHM).
    let (t_e, t_s) = proc_spawn(demo::INIT_SLOT_SELF, demo::INIT_SLOT_MOD_BASE + 7, 16, PROC_FSTEST, rights::READ).unwrap();
    assert_eq!(cap_grant(PROC_FSTEST, EP_FS, 1, rights::SEND, 0), 0);
    assert_eq!(cap_grant(PROC_FSTEST, SHM_FS, 2, rights::READ | rights::WRITE | rights::MAP, 0), 0);
    let _ = thread_create(PROC_FSTEST, t_e, t_s, 0, 1).unwrap();
}

fn init_main(ecam_buses: u64) -> i64 {
    uprintln!("[init] Started in Ring 3 (ecam_buses={ecam_buses})");
    run_phase2_demos();
    run_phase3_storage(ecam_buses);

    for round in 0..10 {
        for _ in 0..2_000_000 {
            core::hint::spin_loop();
        }
        if round == 4 {
            uprintln!("[init] Heartbeat alive across timer interrupts");
        }
        yield_now();
    }
    0
}

user_entry!(init_main);
