// app-sdk/src/lib.rs
#![no_std]

//! Guest SDK for MyOS WebAssembly apps (`target = wasm32-unknown-unknown`, `no_std`).
//!
//! Ungranted capabilities are indistinguishable from nonexistent host functions:
//! the runtime returns `ERR_UNSUPPORTED (-1)` for both.

pub const ERR_OK: i32 = 0;
pub const ERR_UNSUPPORTED: i32 = -1;
pub const ERR_NOT_FOUND: i32 = -2;
pub const ERR_QUOTA: i32 = -3;
pub const ERR_INVALID: i32 = -4;

pub const EV_NONE: i32 = 0;
pub const EV_RESIZE: i32 = 1;
pub const EV_KEY_DOWN: i32 = 2;
pub const EV_MOUSE_BTN: i32 = 3;
pub const EV_FOCUS: i32 = 4;

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "myos")]
unsafe extern "C" {
    fn surface_width() -> i32;
    fn surface_height() -> i32;
    fn surface_fill_rect(x: i32, y: i32, w: i32, h: i32, rgb: i32) -> i32;
    fn surface_commit(x: i32, y: i32, w: i32, h: i32) -> i32;
    fn poll_event(out_ptr: i32) -> i32; // writes [kind, w0_lo, w1_lo, w2_lo] as 4x i32
    fn text_draw(x: i32, y: i32, w: i32, px: i32, rgb: i32, rtl: i32, ptr: i32, len: i32) -> i32;
    fn fs_write(name_ptr: i32, name_len: i32, data_ptr: i32, data_len: i32) -> i32;
    fn fs_read(name_ptr: i32, name_len: i32, out_ptr: i32, out_max: i32) -> i32;
    fn portal_export(name_ptr: i32, name_len: i32, data_ptr: i32, data_len: i32) -> i32;
    fn portal_import(name_ptr: i32, name_max: i32, data_ptr: i32, data_max: i32) -> i32;
    fn time_ticks() -> i64;
    fn log_write(ptr: i32, len: i32) -> i32;
}

#[derive(Copy, Clone, Debug, Default)]
pub struct AppEvent {
    pub kind: i32,
    pub w0: i32,
    pub w1: i32,
    pub w2: i32,
}

#[cfg(target_arch = "wasm32")]
pub fn width() -> i32 {
    unsafe { surface_width() }
}

#[cfg(target_arch = "wasm32")]
pub fn height() -> i32 {
    unsafe { surface_height() }
}

#[cfg(target_arch = "wasm32")]
pub fn fill_rect(x: i32, y: i32, w: i32, h: i32, rgb: u32) -> i32 {
    unsafe { surface_fill_rect(x, y, w, h, rgb as i32) }
}

#[cfg(target_arch = "wasm32")]
pub fn commit(x: i32, y: i32, w: i32, h: i32) -> i32 {
    unsafe { surface_commit(x, y, w, h) }
}

#[cfg(target_arch = "wasm32")]
pub fn poll() -> AppEvent {
    let mut raw = [0i32; 4];
    let rc = unsafe { poll_event(raw.as_mut_ptr() as i32) };
    if rc < 0 {
        return AppEvent::default();
    }
    AppEvent {
        kind: raw[0],
        w0: raw[1],
        w1: raw[2],
        w2: raw[3],
    }
}

#[cfg(target_arch = "wasm32")]
pub fn draw_text(x: i32, y: i32, w: i32, px: i32, rgb: u32, rtl: bool, s: &str) -> i32 {
    unsafe {
        text_draw(
            x,
            y,
            w,
            px,
            rgb as i32,
            i32::from(rtl),
            s.as_ptr() as i32,
            s.len() as i32,
        )
    }
}

#[cfg(target_arch = "wasm32")]
pub fn vol_write(name: &str, data: &[u8]) -> i32 {
    unsafe {
        fs_write(
            name.as_ptr() as i32,
            name.len() as i32,
            data.as_ptr() as i32,
            data.len() as i32,
        )
    }
}

#[cfg(target_arch = "wasm32")]
pub fn vol_read(name: &str, out: &mut [u8]) -> i32 {
    unsafe {
        fs_read(
            name.as_ptr() as i32,
            name.len() as i32,
            out.as_mut_ptr() as i32,
            out.len() as i32,
        )
    }
}

#[cfg(target_arch = "wasm32")]
pub fn export_via_portal(name: &str, data: &[u8]) -> i32 {
    unsafe {
        portal_export(
            name.as_ptr() as i32,
            name.len() as i32,
            data.as_ptr() as i32,
            data.len() as i32,
        )
    }
}

#[cfg(target_arch = "wasm32")]
pub fn import_via_portal(name_buf: &mut [u8], data_buf: &mut [u8]) -> i32 {
    unsafe {
        portal_import(
            name_buf.as_mut_ptr() as i32,
            name_buf.len() as i32,
            data_buf.as_mut_ptr() as i32,
            data_buf.len() as i32,
        )
    }
}

#[cfg(target_arch = "wasm32")]
pub fn now_ticks() -> i64 {
    unsafe { time_ticks() }
}

#[cfg(target_arch = "wasm32")]
pub fn log(s: &str) -> i32 {
    unsafe { log_write(s.as_ptr() as i32, s.len() as i32) }
}
