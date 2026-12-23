// user/portal/src/main.rs
#![no_std]
#![no_main]

//! File-picker portal service with private per-client shared-memory buffers bound to
//! unique badged client endpoints (P0-1 fix; admin-only approval capability comes in P0-3).

use core::cell::UnsafeCell;
use core::ptr;

use userlib::{
    CAP_NONE, cap_derive, cap_drop, ipc_recv, ipc_reply, mem_create, mem_map, portal, rights,
    uprintln, user_entry,
};

struct BufCell(UnsafeCell<[u8; portal::MAX_DATA_LEN]>);
unsafe impl Sync for BufCell {}

static STAGED_DATA: BufCell = BufCell(UnsafeCell::new([0; portal::MAX_DATA_LEN]));

#[derive(Copy, Clone)]
struct PortalClient {
    active: bool,
    badge: u64,
    shm_cap_slot: u32,
    va: u64,
}

impl PortalClient {
    const fn empty(idx: usize) -> Self {
        Self {
            active: false,
            badge: (idx + 1) as u64,
            shm_cap_slot: portal::SLOT_CLIENT_SHM_BASE + idx as u32,
            va: portal::CLIENT_SHM_BASE + (idx as u64) * portal::CLIENT_SHM_STRIDE,
        }
    }
}

fn portal_main(_arg0: u64) -> i64 {
    let mut clients = [const { PortalClient::empty(0) }; portal::MAX_CLIENTS];
    for (i, c) in clients.iter_mut().enumerate() {
        *c = PortalClient::empty(i);
    }

    let mut has_pending = false;
    let mut approved = false;
    let mut name_buf = [0u8; portal::MAX_NAME_LEN];
    let mut name_len = 0usize;
    let mut data_len = 0usize;
    let staged = unsafe { &mut *STAGED_DATA.0.get() };

    uprintln!("[portal] File-picker portal online [private per-client SHM]");

    loop {
        let Ok(msg) = ipc_recv(portal::SLOT_EP, CAP_NONE) else {
            return -1;
        };

        if msg.label == portal::LABEL_REGISTER_CLIENT && msg.badge == 0 {
            let Some(c) = clients.iter_mut().find(|c| !c.active) else {
                let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
                continue;
            };
            if mem_create(portal::SHM_PAGES, c.shm_cap_slot) != 0 {
                let _ = ipc_reply(2, 0, 0, 0, CAP_NONE);
                continue;
            }
            if mem_map(portal::SLOT_SELF, c.shm_cap_slot, c.va, rights::READ | rights::WRITE) != 0 {
                let _ = cap_drop(c.shm_cap_slot);
                let _ = ipc_reply(3, 0, 0, 0, CAP_NONE);
                continue;
            }
            unsafe {
                ptr::write_bytes(c.va as *mut u8, 0, portal::SHM_PAGES as usize * 4096);
            }
            c.active = true;
            let _ = cap_drop(portal::SLOT_DERIVE_TMP);
            let rc = cap_derive(
                portal::SLOT_CLIENT_EP,
                rights::SEND | rights::DERIVE | rights::GRANT,
                c.badge,
                portal::SLOT_DERIVE_TMP,
            );
            if rc == 0 {
                let _ = ipc_reply(0, c.badge, 0, 0, portal::SLOT_DERIVE_TMP);
            } else {
                let _ = ipc_reply(4, 0, 0, 0, CAP_NONE);
            }
            continue;
        }

        match msg.label {
            portal::LABEL_GET_SHM => {
                if msg.badge == 0 {
                    let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let Some(c) = clients.iter().find(|c| c.active && c.badge == msg.badge) else {
                    let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
                    continue;
                };
                let _ = ipc_reply(0, portal::SHM_PAGES * 4096, 0, 0, c.shm_cap_slot);
            }
            portal::LABEL_EXPORT => {
                let Some(c) = clients.iter().find(|c| c.active && c.badge == msg.badge) else {
                    let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
                    continue;
                };
                let nl = (msg.w0 as usize).min(portal::MAX_NAME_LEN);
                let dl = (msg.w1 as usize).min(portal::MAX_DATA_LEN);
                unsafe {
                    ptr::copy_nonoverlapping(
                        (c.va as *const u8).add(portal::NAME_OFF),
                        name_buf.as_mut_ptr(),
                        nl,
                    );
                    ptr::copy_nonoverlapping(
                        (c.va as *const u8).add(portal::DATA_OFF),
                        staged.as_mut_ptr(),
                        dl,
                    );
                }
                name_len = nl;
                data_len = dl;
                has_pending = true;
                approved = false;
                let nstr = core::str::from_utf8(&name_buf[..name_len]).unwrap_or("?");
                uprintln!("[portal] Export queued from client {}: '{nstr}' ({data_len} B)", msg.badge);
                let _ = ipc_reply(0, 0, 0, 0, CAP_NONE);
            }
            portal::LABEL_APPROVE => {
                if has_pending {
                    approved = true;
                    uprintln!("[portal] Approved transfer of {data_len} B");
                    let _ = ipc_reply(0, 1, 0, 0, CAP_NONE);
                } else {
                    let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
                }
            }
            portal::LABEL_IMPORT => {
                let Some(c) = clients.iter().find(|c| c.active && c.badge == msg.badge) else {
                    let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
                    continue;
                };
                if !has_pending || !approved {
                    let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let max_dl = (msg.w0 as usize).min(data_len);
                unsafe {
                    ptr::copy_nonoverlapping(
                        name_buf.as_ptr(),
                        (c.va as *mut u8).add(portal::NAME_OFF),
                        name_len,
                    );
                    ptr::copy_nonoverlapping(
                        staged.as_ptr(),
                        (c.va as *mut u8).add(portal::DATA_OFF),
                        max_dl,
                    );
                }
                has_pending = false;
                approved = false;
                let _ = ipc_reply(0, name_len as u64, max_dl as u64, 0, CAP_NONE);
            }
            portal::LABEL_STATUS => {
                let _ = ipc_reply(0, u64::from(has_pending), u64::from(approved), data_len as u64, CAP_NONE);
            }
            _ => {
                let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
            }
        }
    }
}

user_entry!(portal_main);
