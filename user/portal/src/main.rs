// user/portal/src/main.rs
#![no_std]
#![no_main]

//! User-mediated file-picker portal service allowing one-shot single-file transfer
//! between isolated app volumes only after explicit user approval from `os-panel`.

use core::cell::UnsafeCell;
use core::ptr;

use userlib::{CAP_NONE, ipc_recv, ipc_reply, mem_map, portal, rights, uprintln, user_entry};

struct BufCell(UnsafeCell<[u8; portal::MAX_DATA_LEN]>);
unsafe impl Sync for BufCell {}

static STAGED_DATA: BufCell = BufCell(UnsafeCell::new([0; portal::MAX_DATA_LEN]));

fn portal_main(_arg0: u64) -> i64 {
    assert_eq!(
        mem_map(portal::SLOT_SELF, portal::SLOT_SHM, portal::SHM_VA, rights::READ | rights::WRITE),
        0
    );

    let mut has_pending = false;
    let mut approved = false;
    let mut name_buf = [0u8; portal::MAX_NAME_LEN];
    let mut name_len = 0usize;
    let mut data_len = 0usize;
    let staged = unsafe { &mut *STAGED_DATA.0.get() };

    uprintln!("[portal] File-picker portal online (user-mediated single-file transfer)");

    loop {
        let Ok(msg) = ipc_recv(portal::SLOT_EP, CAP_NONE) else {
            return -1;
        };
        match msg.label {
            portal::LABEL_EXPORT => {
                let nl = (msg.w0 as usize).min(portal::MAX_NAME_LEN);
                let dl = (msg.w1 as usize).min(portal::MAX_DATA_LEN);
                unsafe {
                    ptr::copy_nonoverlapping(
                        (portal::SHM_VA as *const u8).add(portal::NAME_OFF),
                        name_buf.as_mut_ptr(),
                        nl,
                    );
                    ptr::copy_nonoverlapping(
                        (portal::SHM_VA as *const u8).add(portal::DATA_OFF),
                        staged.as_mut_ptr(),
                        dl,
                    );
                }
                name_len = nl;
                data_len = dl;
                has_pending = true;
                approved = false;
                let nstr = core::str::from_utf8(&name_buf[..name_len]).unwrap_or("?");
                uprintln!("[portal] Export request queued: '{nstr}' ({data_len} B, awaiting user approval)");
                let _ = ipc_reply(0, 0, 0, 0, CAP_NONE);
            }
            portal::LABEL_APPROVE => {
                if has_pending {
                    approved = true;
                    uprintln!("[portal] User approved transfer of {data_len} B");
                    let _ = ipc_reply(0, 1, 0, 0, CAP_NONE);
                } else {
                    let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
                }
            }
            portal::LABEL_IMPORT => {
                if !has_pending || !approved {
                    let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let max_dl = (msg.w0 as usize).min(data_len);
                unsafe {
                    ptr::copy_nonoverlapping(
                        name_buf.as_ptr(),
                        (portal::SHM_VA as *mut u8).add(portal::NAME_OFF),
                        name_len,
                    );
                    ptr::copy_nonoverlapping(
                        staged.as_ptr(),
                        (portal::SHM_VA as *mut u8).add(portal::DATA_OFF),
                        max_dl,
                    );
                }
                // One-shot transfer clears staged buffer immediately.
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
