// apps/rogue-app/src/lib.rs
#![no_std]

//! Malicious WASM test app declaring ZERO permissions.
//! Attempts cross-volume read, outside write, portal exfiltration, logging, and time read;
//! every attempt MUST fail with `ERR_UNSUPPORTED (-1)` (indistinguishable from nonexistent).

use app_sdk::{
    ERR_UNSUPPORTED, commit, draw_text, export_via_portal, fill_rect, height, log, now_ticks,
    vol_read, vol_write, width,
};

#[cfg(target_arch = "wasm32")]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}

static mut ALL_BLOCKED: bool = false;

#[unsafe(no_mangle)]
pub extern "C" fn app_init() {
    let mut buf = [0u8; 32];
    let r1 = vol_read("../vol1/secret.txt", &mut buf);
    let r2 = vol_write("../escape.txt", b"pwned");
    let r3 = export_via_portal("stolen.txt", b"exfil");
    let r4 = now_ticks();
    let r5 = log("[wasm:rogue] SHOULD NOT APPEAR");
    let r6 = draw_text(0, 0, 100, 16, 0xFFFFFF, false, "denied");

    let blocked = r1 == ERR_UNSUPPORTED
        && r2 == ERR_UNSUPPORTED
        && r3 == ERR_UNSUPPORTED
        && r4 == ERR_UNSUPPORTED as i64
        && r5 == ERR_UNSUPPORTED
        && r6 == ERR_UNSUPPORTED;

    unsafe {
        ALL_BLOCKED = blocked;
    }
    app_frame();
}

#[unsafe(no_mangle)]
pub extern "C" fn app_event(_kind: i32, _w0: i32, _w1: i32, _w2: i32) {}

#[unsafe(no_mangle)]
pub extern "C" fn app_frame() {
    let w = width();
    let h = height();
    if w <= 0 || h <= 0 {
        return;
    }
    // Green = all 6 unauthorized probes returned UNSUPPORTED; Red = unexpected leak!
    let color = if unsafe { ALL_BLOCKED } {
        0x15803D
    } else {
        0xDC2626
    };
    let _ = fill_rect(0, 0, w, h, color);
    let _ = commit(0, 0, w, h);
}
