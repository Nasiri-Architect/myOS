// user/server/src/main.rs
#![no_std]
#![no_main]

use userlib::{CAP_NONE, demo, ipc_recv, ipc_reply, mem_map, rights, uprintln, user_entry};

fn server_main(_arg0: u64) -> i64 {
    uprintln!("[server] Echo service waiting on endpoint slot {}", demo::SVC_SLOT_EP);

    loop {
        let msg = match ipc_recv(demo::SVC_SLOT_EP, demo::SVC_SLOT_RECV_TMP) {
            Ok(m) => m,
            Err(e) => {
                uprintln!("[server] ipc_recv error={e}");
                return e;
            }
        };

        match msg.label {
            demo::LABEL_ECHO => {
                let len = (msg.w1 as usize).min(64);
                // SAFETY: `init` mapped the shared-memory page RW at `SHM_VIRT_ADDR`.
                let shm = unsafe {
                    core::slice::from_raw_parts(demo::SHM_VIRT_ADDR as *const u8, len)
                };
                let mut sum = 0u64;
                for &b in shm {
                    sum = sum.wrapping_add(u64::from(b));
                }
                uprintln!(
                    "[server] Echo request from badge={:#x}: w0={:#x}, shm_len={len}, checksum={sum}",
                    msg.badge,
                    msg.w0
                );
                let _ = ipc_reply(demo::LABEL_ECHO_REPLY, msg.w0 ^ 0xFFFF, len as u64, sum, CAP_NONE);
            }
            demo::LABEL_BENCH => {
                let _ = ipc_reply(demo::LABEL_BENCH, msg.w0.wrapping_add(1), 0, 0, CAP_NONE);
            }
            demo::LABEL_XFER_MEM => {
                let mut magic = 0u64;
                if msg.cap_transferred {
                    let rc = mem_map(
                        demo::SVC_SLOT_SELF,
                        demo::SVC_SLOT_RECV_TMP,
                        demo::XFER_VIRT_ADDR,
                        rights::READ,
                    );
                    if rc == 0 {
                        // SAFETY: Kernel mapped the transferred memory page read-only here.
                        magic = unsafe { core::ptr::read_volatile(demo::XFER_VIRT_ADDR as *const u64) };
                        uprintln!("[server] Mapped IPC-transferred capability: magic={magic:#x}");
                    } else {
                        uprintln!("[server] Failed mapping transferred cap rc={rc}");
                    }
                }
                let _ = ipc_reply(demo::LABEL_XFER_MEM, magic, 0, 0, CAP_NONE);
            }
            demo::LABEL_SHUTDOWN => {
                let _ = ipc_reply(demo::LABEL_SHUTDOWN, 0, 0, 0, CAP_NONE);
                uprintln!("[server] Shutting down cleanly.");
                return 0;
            }
            _ => {
                let _ = ipc_reply(0, 0, 0, 0, CAP_NONE);
            }
        }
    }
}

user_entry!(server_main);
