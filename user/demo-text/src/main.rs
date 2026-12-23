// user/demo-text/src/main.rs
#![no_std]
#![no_main]

//! Self-contained bilingual Persian/English demo client bundling Vazirmatn (OFL-1.1),
//! rendering mixed BiDi text + ZWNJ shaping and handling live keyboard typing.

extern crate alloc;

use alloc::string::String;

use text_engine::{RgbColor, TextEngine};
use userlib::{
    CAP_NONE, UserHeap, compositor, input, ipc_call, mem_create, mem_map, rights, uprintln,
    user_entry, yield_now,
};

#[global_allocator]
static HEAP: UserHeap = UserHeap::uninit();

static VAZIRMATN_TTF: &[u8] = include_bytes!("../../../assets/fonts/Vazirmatn-Regular.ttf");

const SLOT_SELF: u32 = 0;
const SLOT_COMP_EP: u32 = 1;
const SLOT_SURF: u32 = 2;
const SLOT_HEAP: u32 = 3;

const HEAP_VA: u64 = 0x0000_0000_7000_0000;
const HEAP_PAGES: u64 = 1536; // 6 MiB dynamically allocated (0 bytes inside ELF image).

fn fill_rect(buf: &mut [u32], sw: u32, sh: u32, x: u32, y: u32, w: u32, h: u32, c: u32) {
    let x1 = (x + w).min(sw);
    let y1 = (y + h).min(sh);
    for py in y.min(sh)..y1 {
        let off = (py as usize) * (sw as usize);
        for px in x.min(sw)..x1 {
            buf[off + px as usize] = c;
        }
    }
}

fn render_ui(
    engine: &mut TextEngine<'_>,
    surf: &mut [u32],
    w: u32,
    h: u32,
    input_text: &str,
    layout: u64,
    is_bgr: bool,
) {
    let bg = if is_bgr { 0x001E293B } else { 0x003B291E };
    let header = if is_bgr { 0x000284C7 } else { 0x00C78402 };
    let box_bg = if is_bgr { 0x000F172A } else { 0x002A170F };
    let border = if is_bgr { 0x0038BDF8 } else { 0x00F8BD38 };

    fill_rect(surf, w, h, 0, 0, w, h, bg);
    fill_rect(surf, w, h, 0, 0, w, 34.min(h), header);

    let pad = 16u32;
    let usable_w = w.saturating_sub(pad * 2);

    engine.draw_text(
        surf,
        w,
        h,
        pad,
        4,
        usable_w,
        20.0,
        26.0,
        RgbColor::new(248, 250, 252),
        "سلام! به MyOS 0.4.0 خوش آمدید",
        Some(true),
        is_bgr,
    );

    let body = concat!(
        "متن ترکیبی: Rust ریزکرنل و قابلیت‌های امنیتی\n",
        "آزمایش نیم‌فاصله‌ی فارسی: می‌روم، خانه‌های زیبا\n",
        "English LTR + Persian RTL numbers: ۱۲۳۴۵ / 12345\n",
        "Ctrl+Space: تغییر زبان | Ctrl+G: 16x9/4x3 | F11: Fullscreen"
    );
    engine.draw_text(
        surf,
        w,
        h,
        pad,
        52,
        usable_w,
        19.0,
        30.0,
        RgbColor::new(226, 232, 240),
        body,
        Some(true),
        is_bgr,
    );

    let input_y = 200u32.min(h.saturating_sub(70));
    let input_h = 54u32.min(h.saturating_sub(input_y + 10));
    if input_h > 20 && usable_w > 20 {
        fill_rect(surf, w, h, pad, input_y, usable_w, input_h, box_bg);
        fill_rect(surf, w, h, pad, input_y, usable_w, 2, border);
        fill_rect(surf, w, h, pad, input_y + input_h - 2, usable_w, 2, border);
        fill_rect(surf, w, h, pad, input_y, 2, input_h, border);
        fill_rect(surf, w, h, pad + usable_w - 2, input_y, 2, input_h, border);

        let prompt = if input_text.is_empty() {
            "اینجا تایپ کنید... (Type here)"
        } else {
            input_text
        };
        let fg = if input_text.is_empty() {
            RgbColor::new(148, 163, 184)
        } else {
            RgbColor::new(250, 204, 21)
        };
        engine.draw_text(
            surf,
            w,
            h,
            pad + 10,
            input_y + 10,
            usable_w.saturating_sub(20),
            20.0,
            26.0,
            fg,
            prompt,
            Some(true),
            is_bgr,
        );
    }

    let badge = if layout == input::LAYOUT_FA {
        "چیدمان فعلی: فارسی (ISIRI 9147)"
    } else {
        "Active layout: US QWERTY"
    };
    if h > 290 {
        engine.draw_text(
            surf,
            w,
            h,
            pad,
            274,
            usable_w,
            16.0,
            24.0,
            RgbColor::new(56, 189, 248),
            badge,
            None,
            is_bgr,
        );
    }
}

fn demo_text_main(is_bgr_arg: u64) -> i64 {
    let is_bgr = is_bgr_arg != 0;

    // Allocate and map a real coalescing free-list heap before calling `fontdue`/`rustybuzz`.
    assert_eq!(mem_create(HEAP_PAGES, SLOT_HEAP), 0, "demo-text heap mem_create failed");
    assert_eq!(
        mem_map(SLOT_SELF, SLOT_HEAP, HEAP_VA, rights::READ | rights::WRITE),
        0,
        "demo-text heap mem_map failed"
    );
    // SAFETY: `[HEAP_VA, HEAP_VA + HEAP_PAGES * 4096)` is freshly mapped writable memory.
    unsafe {
        HEAP.init(HEAP_VA as usize, (HEAP_PAGES * 4096) as usize);
    }

    let mut engine = match TextEngine::from_font_bytes(VAZIRMATN_TTF) {
        Ok(e) => e,
        Err(err) => {
            uprintln!("[demo-text] Font init ERROR: {err}");
            return -1;
        }
    };

    let first = ipc_call(SLOT_COMP_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, SLOT_SURF)
        .expect("demo-text initial poll");
    assert!(first.cap_transferred);
    assert_eq!(
        mem_map(SLOT_SELF, SLOT_SURF, compositor::CLIENT_SURFACE_VA, rights::READ | rights::WRITE),
        0
    );

    let mut w = first.w0 as u32;
    let mut h = first.w1 as u32;
    let mut typed = String::new();
    let mut cur_layout = input::LAYOUT_US;

    // SAFETY: Surface mapped RW for `w * h` u32 pixels.
    let surf_slice = |w: u32, h: u32| unsafe {
        core::slice::from_raw_parts_mut(
            compositor::CLIENT_SURFACE_VA as *mut u32,
            (w as usize) * (h as usize),
        )
    };

    render_ui(&mut engine, surf_slice(w, h), w, h, &typed, cur_layout, is_bgr);
    let _ = ipc_call(
        SLOT_COMP_EP,
        compositor::LABEL_CLIENT_COMMIT,
        0,
        compositor::pack_u32_pair(w, h),
        0,
        CAP_NONE,
        CAP_NONE,
    );
    uprintln!(
        "[demo-text] Rendered bilingual Persian/English surface {}x{} (cached_glyphs={})",
        w,
        h,
        engine.cached_glyph_count()
    );

    loop {
        if let Ok(ev) = ipc_call(SLOT_COMP_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, CAP_NONE) {
            let mut redraw = false;
            match ev.label {
                compositor::EV_RESIZE => {
                    w = ev.w0 as u32;
                    h = ev.w1 as u32;
                    uprintln!("[demo-text] Resized surface -> {}x{}", w, h);
                    redraw = true;
                }
                compositor::EV_KEY_DOWN => {
                    cur_layout = ev.w2;
                    if let Some(ch) = char::from_u32(ev.w1 as u32) {
                        if ch == '\x08' {
                            typed.pop();
                        } else if ch != '\0' && ch != '\n' && typed.len() < 120 {
                            typed.push(ch);
                        }
                        redraw = true;
                    }
                }
                _ => {}
            }
            if redraw {
                render_ui(&mut engine, surf_slice(w, h), w, h, &typed, cur_layout, is_bgr);
                let _ = ipc_call(
                    SLOT_COMP_EP,
                    compositor::LABEL_CLIENT_COMMIT,
                    0,
                    compositor::pack_u32_pair(w, h),
                    0,
                    CAP_NONE,
                    CAP_NONE,
                );
            }
        }
        yield_now();
    }
}

user_entry!(demo_text_main);
