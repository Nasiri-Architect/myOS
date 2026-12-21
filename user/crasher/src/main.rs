// user/crasher/src/main.rs
#![no_std]
#![no_main]

use userlib::{uprintln, user_entry, yield_now};

fn crasher_main(_arg0: u64) -> i64 {
    // Yield briefly so server/client exchange IPC before the deliberate fault.
    for _ in 0..3 {
        yield_now();
    }
    uprintln!("[crasher] Deliberately dereferencing null pointer (0x0)...");
    // SAFETY: Intentional negative test verifying Ring-3 #PF isolation.
    let val = unsafe { core::ptr::read_volatile(core::ptr::null::<u64>()) };
    uprintln!("[crasher] ERROR: fault did not occur! val={val}");
    -1
}

user_entry!(crasher_main);
