// user/test-peer/src/main.rs
#![no_std]
#![no_main]

//! Test-only third-process peer used exclusively under `--features p0-tests` to verify
//! grandchild capability revocation after intermediate capabilities are dropped.

use userlib::{CAP_NONE, compositor, ipc_call, ipc_recv, ipc_reply, mem_map, rights, user_entry};

const SLOT_SELF: u32 = 0;
const SLOT_COMP_EP: u32 = 1;
const SLOT_SURF: u32 = 2;
const SLOT_CTRL_EP: u32 = 3;

const TEST_VA_1: u64 = 0x0000_0000_5800_0000;
const TEST_VA_2: u64 = 0x0000_0000_5900_0000;

const CMD_CHECK_BEFORE_REVOKE: u64 = 1;
const CMD_CHECK_AFTER_REVOKE: u64 = 2;

fn test_peer_main(_arg0: u64) -> i64 {
    loop {
        let Ok(msg) = ipc_recv(SLOT_CTRL_EP, CAP_NONE) else {
            return -1;
        };
        match msg.label {
            CMD_CHECK_BEFORE_REVOKE => {
                let map_rc = mem_map(SLOT_SELF, SLOT_SURF, TEST_VA_1, rights::READ | rights::WRITE);
                if map_rc != 0 {
                    let _ = ipc_reply(1, map_rc as u64, 0, 0, CAP_NONE);
                    continue;
                }
                unsafe {
                    (TEST_VA_1 as *mut u32).write(0x00CA_FEBA);
                }
                let ep_res = ipc_call(
                    SLOT_COMP_EP,
                    compositor::LABEL_CLIENT_COMMIT,
                    0,
                    compositor::pack_u32_pair(1, 1),
                    0,
                    CAP_NONE,
                    CAP_NONE,
                );
                match ep_res {
                    Ok(r) if r.label == 0 => {
                        let _ = ipc_reply(0, 1, 0, 0, CAP_NONE);
                    }
                    Ok(r) => {
                        let _ = ipc_reply(1, 0, r.label, 0, CAP_NONE);
                    }
                    Err(e) => {
                        let _ = ipc_reply(1, 0, e as u64, 0, CAP_NONE);
                    }
                }
            }
            CMD_CHECK_AFTER_REVOKE => {
                let ep_rc = match ipc_call(
                    SLOT_COMP_EP,
                    compositor::LABEL_CLIENT_COMMIT,
                    0,
                    compositor::pack_u32_pair(1, 1),
                    0,
                    CAP_NONE,
                    CAP_NONE,
                ) {
                    Ok(_) => 0i64,
                    Err(e) => e,
                };
                let map_rc = mem_map(SLOT_SELF, SLOT_SURF, TEST_VA_2, rights::READ);
                let ep_revoked = u64::from(ep_rc < 0);
                let map_revoked = u64::from(map_rc < 0);
                let packed_rcs = (ep_rc as i32 as u32 as u64) | ((map_rc as i32 as u32 as u64) << 32);
                let _ = ipc_reply(0, ep_revoked, map_revoked, packed_rcs, CAP_NONE);
                return 0;
            }
            _ => {
                let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
            }
        }
    }
}

user_entry!(test_peer_main);
