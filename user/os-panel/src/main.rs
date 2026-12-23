// user/os-panel/src/main.rs
#![no_std]
#![no_main]

//! Lightweight built-in OS Management Panel (the only default UI on an empty desktop).
//! Displays language/layout, resolution, grid, installed apps, permissions, and portal status.

extern crate alloc;

use text_engine::{RgbColor, TextEngine};
use userlib::{
    CAP_NONE, UserHeap, compositor, input, ipc_call, mem_create, mem_map, pkgmgr, portal, rights,
    uprintln, user_entry, yield_now,
};

#[global_allocator]
static HEAP: UserHeap = UserHeap::uninit();

static VAZIRMATN_TTF: &[u8] = include_bytes!("../../../assets/fonts/Vazirmatn-Regular.ttf");

const SLOT_SELF: u32 = 0;
const SLOT_COMP_EP: u32 = 1;
const SLOT_SURF: u32 = 2;
const SLOT_HEAP: u32 = 3;
const SLOT_PKGMGR_EP: u32 = 4;
const SLOT_PORTAL_EP: u32 = 5;

const HEAP_VA: u64 = 0x0000_0000_7000_0000;
const HEAP_PAGES: u64 = 1536; // 6 MiB dynamic free-list heap.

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

fn render_panel(
    engine: &mut TextEngine<'_>,
    surf: &mut [u32],
    w: u32,
    h: u32,
    lang_fa: bool,
    installed_mask: u64,
    alloc_blks: u64,
    portal_pending: bool,
) {
    fill_rect(surf, w, h, 0, 0, w, h, 0x000F172A);
    fill_rect(surf, w, h, 0, 0, w, 34.min(h), 0x001D4ED8);
    let pad = 14u32;
    let uw = w.saturating_sub(pad * 2);

    let title = if lang_fa {
        "مدیریت سیستم‌عامل MyOS v0.5.0"
    } else {
        "MyOS Management Panel v0.5.0"
    };
    engine.draw_text(surf, w, h, pad, 5, uw, 18.0, 24.0, RgbColor::new(248, 250, 252), title, Some(lang_fa), true);

    let m_ok = if (installed_mask & 1) != 0 { "[ON]" } else { "[--]" };
    let e_ok = if (installed_mask & 2) != 0 { "[ON]" } else { "[--]" };
    let r_ok = if (installed_mask & 4) != 0 { "[ON]" } else { "[--]" };

    let line1 = if lang_fa { "زبان: فارسی (Ctrl+Space / L)" } else { "Language: EN (Ctrl+Space / L)" };
    let line2 = if lang_fa { "شبکه: Ctrl+G تغییر 16x9 / 4x3" } else { "Grid: Ctrl+G toggle 16x9 / 4x3" };
    engine.draw_text(surf, w, h, pad, 46, uw, 15.0, 24.0, RgbColor::new(148, 163, 184), line1, Some(lang_fa), true);
    engine.draw_text(surf, w, h, pad, 72, uw, 15.0, 24.0, RgbColor::new(148, 163, 184), line2, Some(lang_fa), true);

    let hdr = if lang_fa { "برنامه‌های محلی (.pkg امضاشده Ed25519):" } else { "Local Signed Packages (.pkg Ed25519):" };
    engine.draw_text(surf, w, h, pad, 108, uw, 15.0, 24.0, RgbColor::new(56, 189, 248), hdr, Some(lang_fa), true);

    let mut row_y = 138;
    for (status, name) in [
        (m_ok, "1: music-mock (2x3)"),
        (e_ok, "2: text-editor (6x6)"),
        (r_ok, "3: rogue-app (0 perms)"),
    ] {
        engine.draw_text(surf, w, h, pad, row_y, 50, 15.0, 22.0, RgbColor::new(74, 222, 128), status, Some(false), true);
        engine.draw_text(surf, w, h, pad + 52, row_y, uw.saturating_sub(52), 15.0, 22.0, RgbColor::new(226, 232, 240), name, Some(false), true);
        row_y += 26;
    }

    let p_str = if portal_pending {
        "Portal: pending transfer (press P to approve)"
    } else {
        "Portal: idle (no pending file)"
    };
    engine.draw_text(surf, w, h, pad, row_y + 16, uw, 14.0, 22.0, RgbColor::new(250, 204, 21), p_str, Some(false), true);

    let mut nbuf = [0u8; 40];
    let prefix = b"cowfs used blocks: ";
    nbuf[..prefix.len()].copy_from_slice(prefix);
    let mut n = alloc_blks;
    let mut digits = [0u8; 16];
    let mut dlen = 0usize;
    if n == 0 {
        digits[0] = b'0';
        dlen = 1;
    } else {
        while n > 0 && dlen < 16 {
            digits[dlen] = b'0' + (n % 10) as u8;
            n /= 10;
            dlen += 1;
        }
    }
    for i in 0..dlen {
        nbuf[prefix.len() + i] = digits[dlen - 1 - i];
    }
    let stats_str = core::str::from_utf8(&nbuf[..prefix.len() + dlen]).unwrap_or("");
    engine.draw_text(surf, w, h, pad, row_y + 44, uw, 14.0, 20.0, RgbColor::new(148, 163, 184), stats_str, Some(false), true);
}

fn os_panel_main(_arg0: u64) -> i64 {
    assert_eq!(mem_create(HEAP_PAGES, SLOT_HEAP), 0);
    assert_eq!(mem_map(SLOT_SELF, SLOT_HEAP, HEAP_VA, rights::READ | rights::WRITE), 0);
    unsafe {
        HEAP.init(HEAP_VA as usize, (HEAP_PAGES * 4096) as usize);
    }

    let mut engine = TextEngine::from_font_bytes(VAZIRMATN_TTF).expect("panel font init");
    let first = ipc_call(SLOT_COMP_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, SLOT_SURF)
        .expect("panel initial poll");
    assert!(first.cap_transferred);
    assert_eq!(
        mem_map(SLOT_SELF, SLOT_SURF, compositor::CLIENT_SURFACE_VA, rights::READ | rights::WRITE),
        0
    );

    let mut w = first.w0 as u32;
    let mut h = first.w1 as u32;
    let mut lang_fa = true;

    let surf_slice = |w: u32, h: u32| unsafe {
        core::slice::from_raw_parts_mut(compositor::CLIENT_SURFACE_VA as *mut u32, (w as usize) * (h as usize))
    };

    let mut last_mask = u64::MAX;
    let mut last_blks = u64::MAX;
    let mut last_portal = false;
    let mut ticks = 0u64;

    loop {
        let mut redraw = false;
        if let Ok(ev) = ipc_call(SLOT_COMP_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, CAP_NONE) {
            match ev.label {
                compositor::EV_RESIZE => {
                    w = ev.w0 as u32;
                    h = ev.w1 as u32;
                    redraw = true;
                }
                compositor::EV_KEY_DOWN => {
                    let ch = char::from_u32(ev.w1 as u32).unwrap_or('\0');
                    if ch == 'l' || ch == 'L' || ch == 'م' {
                        lang_fa = !lang_fa;
                        redraw = true;
                    } else if ch == 'p' || ch == 'P' || ch == 'ح' {
                        let _ = ipc_call(SLOT_PORTAL_EP, portal::LABEL_APPROVE, 0, 0, 0, CAP_NONE, CAP_NONE);
                        redraw = true;
                    }
                    let _ = input::LAYOUT_FA;
                }
                _ => {}
            }
        }

        if ticks == 0 || ticks.is_multiple_of(30) {
            let (mask, blks) = match ipc_call(SLOT_PKGMGR_EP, pkgmgr::LABEL_LIST_COUNT, 0, 0, 0, CAP_NONE, CAP_NONE) {
                Ok(r) => (r.w0, r.w1),
                Err(_) => (0, 0),
            };
            let pend = match ipc_call(SLOT_PORTAL_EP, portal::LABEL_STATUS, 0, 0, 0, CAP_NONE, CAP_NONE) {
                Ok(r) => r.w0 != 0 && r.w1 == 0,
                Err(_) => false,
            };
            if mask != last_mask || blks != last_blks || pend != last_portal {
                last_mask = mask;
                last_blks = blks;
                last_portal = pend;
                redraw = true;
            }
        }

        if redraw {
            render_panel(&mut engine, surf_slice(w, h), w, h, lang_fa, last_mask, last_blks, last_portal);
            let _ = ipc_call(SLOT_COMP_EP, compositor::LABEL_CLIENT_COMMIT, 0, compositor::pack_u32_pair(w, h), 0, CAP_NONE, CAP_NONE);
            if ticks == 0 {
                uprintln!("[os-panel] Rendered OS Management panel {}x{} (lang=FA)", w, h);
            }
        }
        ticks += 1;
        yield_now();
    }
}

user_entry!(os_panel_main);
