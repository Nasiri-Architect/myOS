// apps/music-mock/src/lib.rs
#![no_std]

//! Sample WASM app (2x3): music player UI mock requesting STORAGE, TEXT, and TIME.
//! When STORAGE is denied by the user, `vol_write`/`vol_read` return `ERR_UNSUPPORTED`
//! and the app behaves identically to running on a platform without storage.

use app_sdk::{ERR_OK, commit, draw_text, fill_rect, height, log, now_ticks, vol_read, vol_write, width};

#[cfg(target_arch = "wasm32")]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}

static mut STORAGE_AVAILABLE: bool = false;
static mut TICK_PHASE: i32 = 0;

#[unsafe(no_mangle)]
pub extern "C" fn app_init() {
    let mut buf = [0u8; 32];
    let rc = vol_write("playlist.txt", b"Track01-MyOS");
    unsafe {
        if rc == ERR_OK {
            let got = vol_read("playlist.txt", &mut buf);
            STORAGE_AVAILABLE = got > 0;
            let _ = log("[wasm:music] Playlist saved to own volume");
        } else {
            STORAGE_AVAILABLE = false;
            let _ = log("[wasm:music] Storage feature unavailable (behaving gracefully)");
        }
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

    let _ = fill_rect(0, 0, w, h, 0x1E1B4B);
    let _ = fill_rect(0, 0, w, 30.min(h), 0x4338CA);
    let _ = draw_text(10, 4, w - 20, 16, 0xF8FAFC, false, "Music Mock");

    let has_storage = unsafe { STORAGE_AVAILABLE };
    let status = if has_storage {
        "Playlist: Saved"
    } else {
        "Basic Mode"
    };
    let _ = draw_text(10, 44, w - 20, 15, 0xC7D2FE, false, status);

    let t = now_ticks();
    let phase = if t >= 0 {
        ((t / 20_000_000) as i32) % 100
    } else {
        unsafe {
            TICK_PHASE = (TICK_PHASE + 2) % 100;
            TICK_PHASE
        }
    };
    let bar_w = (w - 20).max(1);
    let bar_y = (h - 46).max(76);
    let _ = fill_rect(10, bar_y, bar_w, 12, 0x312E81);
    let _ = fill_rect(10, bar_y, (bar_w * phase) / 100, 12, 0x38BDF8);
    let _ = commit(0, 0, w, h);
}
