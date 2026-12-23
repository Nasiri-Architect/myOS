// apps/text-editor/src/lib.rs
#![no_std]

//! Sample WASM app (6x6 / fullscreen): Persian/English editor saving to its own cowfs
//! volume and exporting a single document via the user-mediated file-picker portal.

use core::cell::UnsafeCell;

use app_sdk::{
    ERR_OK, EV_KEY_DOWN, EV_RESIZE, commit, draw_text, export_via_portal, fill_rect, height, log,
    vol_read, vol_write, width,
};

#[cfg(target_arch = "wasm32")]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}

const DEFAULT_NOTE: &[u8] = "سلام MyOS! ویرایشگر فارسی و English".as_bytes();
const BUF_CAP: usize = 4096;

struct EditorState {
    buf: [u8; BUF_CAP],
    len: usize,
    dirty: bool,
}

struct StateCell(UnsafeCell<EditorState>);
// SAFETY: WebAssembly execution in `wasm-host` is strictly single-threaded.
unsafe impl Sync for StateCell {}

static STATE: StateCell = StateCell(UnsafeCell::new(EditorState {
    buf: [0; BUF_CAP],
    len: 0,
    dirty: true,
}));

#[unsafe(no_mangle)]
pub extern "C" fn app_init() {
    // SAFETY: Single-threaded WASM guest access to `STATE`.
    let st = unsafe { &mut *STATE.0.get() };
    let existing = vol_read("note.txt", &mut st.buf);
    if existing >= 0 {
        st.len = (existing as usize).min(BUF_CAP);
        let _ = log("[wasm:editor] Loaded saved note.txt from own volume");
    } else {
        let n = DEFAULT_NOTE.len().min(BUF_CAP);
        st.buf[..n].copy_from_slice(&DEFAULT_NOTE[..n]);
        st.len = n;
        if vol_write("note.txt", &st.buf[..n]) == ERR_OK {
            let _ = log("[wasm:editor] Initialized and saved note.txt");
        }
        if export_via_portal("note.txt", &st.buf[..n]) == ERR_OK {
            let _ = log("[wasm:editor] Submitted note.txt to file-picker portal");
        }
    }
    st.dirty = true;
    app_frame();
}

#[unsafe(no_mangle)]
pub extern "C" fn app_event(kind: i32, _w0: i32, w1: i32, _w2: i32) {
    // SAFETY: Single-threaded WASM guest access to `STATE`.
    let st = unsafe { &mut *STATE.0.get() };
    if kind == EV_RESIZE {
        st.dirty = true;
    } else if kind == EV_KEY_DOWN {
        if let Some(ch) = char::from_u32(w1 as u32) {
            if ch == '\x08' {
                if st.len > 0 {
                    st.len -= 1;
                    while st.len > 0 && (st.buf[st.len] & 0xC0) == 0x80 {
                        st.len -= 1;
                    }
                    let _ = vol_write("note.txt", &st.buf[..st.len]);
                    st.dirty = true;
                }
            } else if ch == '\t' {
                const TAB_SPACES: &[u8] = b"    ";
                if st.len + TAB_SPACES.len() <= st.buf.len() {
                    let end = st.len + TAB_SPACES.len();
                    st.buf[st.len..end].copy_from_slice(TAB_SPACES);
                    st.len = end;
                    let _ = vol_write("note.txt", &st.buf[..st.len]);
                    st.dirty = true;
                }
            } else if ch != '\0' {
                let mut tmp = [0u8; 4];
                let enc = ch.encode_utf8(&mut tmp).as_bytes();
                if st.len + enc.len() <= st.buf.len() {
                    let end = st.len + enc.len();
                    st.buf[st.len..end].copy_from_slice(enc);
                    st.len = end;
                    let _ = vol_write("note.txt", &st.buf[..st.len]);
                    st.dirty = true;
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn app_frame() {
    // SAFETY: Single-threaded WASM guest access to `STATE`.
    let st = unsafe { &mut *STATE.0.get() };
    if !st.dirty {
        return;
    }
    st.dirty = false;
    let w = width();
    let h = height();
    if w <= 0 || h <= 0 {
        return;
    }
    let _ = fill_rect(0, 0, w, h, 0x0F172A);
    let _ = fill_rect(0, 0, w, 34.min(h), 0x0284C7);
    let _ = draw_text(12, 5, w - 24, 18, 0xF8FAFC, true, "ویرایشگر متن WASM - Text Editor");

    let text = core::str::from_utf8(&st.buf[..st.len]).unwrap_or("");
    let _ = fill_rect(12, 52, (w - 24).max(1), (h - 70).max(1), 0x1E293B);
    let _ = draw_text(20, 64, (w - 40).max(1), 20, 0xFDE047, true, text);
    let _ = commit(0, 0, w, h);
}
