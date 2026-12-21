// user/rogue/src/main.rs
#![no_std]
#![no_main]

use userlib::{
    CAP_NONE, cap_derive, cap_revoke, demo, ipc_call, ipc_send, mem_map, proc_spawn, rights,
    uprintln, user_entry,
};

fn rogue_main(_arg0: u64) -> i64 {
    let mut rejected = 0u32;

    // 1. Call on ungranted endpoint slot.
    let r1 = ipc_call(demo::SVC_SLOT_EP, demo::LABEL_ECHO, 0, 0, 0, CAP_NONE, CAP_NONE);
    assert!(r1.is_err());
    rejected += 1;

    // 2. Forged out-of-range capability index.
    let r2 = ipc_send(999, demo::LABEL_ECHO, 0, 0, 0, CAP_NONE);
    assert!(r2 < 0);
    rejected += 1;

    // 3. Map READ-only capability lacking MAP right.
    let r3 = mem_map(demo::SVC_SLOT_SELF, 1, 0x0000_0000_5000_0000, rights::READ);
    assert!(r3 < 0);
    rejected += 1;

    // 4. Attempt to escalate READ -> READ | WRITE via derive (also lacks DERIVE).
    let r4 = cap_derive(1, rights::READ | rights::WRITE, 0, 5);
    assert!(r4 < 0);
    rejected += 1;

    // 5. Attempt to spawn process without MANAGE right.
    let r5 = proc_spawn(demo::SVC_SLOT_SELF, 1, 8, 6, 0);
    assert!(r5.is_err());
    rejected += 1;

    // 6. Attempt to revoke capability without REVOKE right.
    let r6 = cap_revoke(1);
    assert!(r6 < 0);
    rejected += 1;

    uprintln!("[rogue] ALL {rejected} unauthorized capability checks rejected cleanly!");
    0
}

user_entry!(rogue_main);
