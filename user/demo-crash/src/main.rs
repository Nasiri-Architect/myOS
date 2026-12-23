// user/demo-crash/src/main.rs
#![no_std]
#![no_main]

//! Graphical crash-isolation client: draws a red panel, waits briefly, then faults
//! intentionally to verify the compositor reclaims its grid slot and keeps running.

use userlib::{CAP_NONE, compositor, ipc_call, mem_map, rights, uprintln, user_entry, yield_now};

const SLOT_SELF: u32 = 0;
const SLOT_COMP_EP: u32 = 1;
const SLOT_SURF: u32 = 2;

fn demo_crash_main(_arg0: u64) -> i64 {
    let first = ipc_call(SLOT_COMP_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, SLOT_SURF)
        .expect("demo-crash initial poll");
    assert!(first.cap_transferred);
    assert_eq!(
        mem_map(SLOT_SELF, SLOT_SURF, compositor::CLIENT_SURFACE_VA, rights::READ | rights::WRITE),
        0
    );
    let w = first.w0 as u32;
    let h = first.w1 as u32;
    let surf = compositor::CLIENT_SURFACE_VA as *mut u32;
    for y in 0..h {
        let off = (y as usize) * (w as usize);
        for x in 0..w {
            unsafe { surf.add(off + x as usize).write(0x00DC2626) };
        }
    }
    let _ = ipc_call(SLOT_COMP_EP, compositor::LABEL_CLIENT_COMMIT, 0, compositor::pack_u32_pair(w, h), 0, CAP_NONE, CAP_NONE);
    uprintln!("[demo-crash] Painted red panel {}x{}; crashing deliberately soon...", w, h);

    for _ in 0..20 {
        for _ in 0..1_500_000 {
            core::hint::spin_loop();
        }
        yield_now();
    }
    uprintln!("[demo-crash] Triggering intentional null dereference!");
    let val = unsafe { core::ptr::read_volatile(core::ptr::null::<u64>()) };
    uprintln!("[demo-crash] ERROR: survived null deref {val}");
    -1
}

user_entry!(demo_crash_main);
