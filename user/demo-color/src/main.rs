// user/demo-color/src/main.rs
#![no_std]
#![no_main]

//! Colored native demo client adapting cleanly to arbitrary `(W, H)` resize events
//! without any knowledge of the compositor grid.

use userlib::{CAP_NONE, compositor, ipc_call, mem_map, rights, uprintln, user_entry, yield_now};

const SLOT_SELF: u32 = 0;
const SLOT_COMP_EP: u32 = 1;
const SLOT_SURF: u32 = 2;

fn paint(surf: *mut u32, w: u32, h: u32, base: u32, stripe: u32) {
    let bar_h = 28.min(h);
    for y in 0..h {
        let off = (y as usize) * (w as usize);
        let c = if y < bar_h {
            stripe
        } else if (y / 24) % 2 == 0 {
            base
        } else {
            base.wrapping_add(0x00080808)
        };
        for x in 0..w {
            unsafe { surf.add(off + x as usize).write(c) };
        }
    }
}

fn demo_color_main(color_bgr: u64) -> i64 {
    let base = (color_bgr & 0xFFFF_FFFF) as u32;
    let stripe = ((color_bgr >> 32) & 0xFFFF_FFFF) as u32;

    let first = ipc_call(SLOT_COMP_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, SLOT_SURF)
        .expect("demo-color initial poll");
    assert!(first.cap_transferred, "missing surface cap");
    assert_eq!(
        mem_map(SLOT_SELF, SLOT_SURF, compositor::CLIENT_SURFACE_VA, rights::READ | rights::WRITE),
        0
    );

    let surf = compositor::CLIENT_SURFACE_VA as *mut u32;
    let mut w = first.w0 as u32;
    let mut h = first.w1 as u32;
    paint(surf, w, h, base, stripe);
    let _ = ipc_call(SLOT_COMP_EP, compositor::LABEL_CLIENT_COMMIT, 0, compositor::pack_u32_pair(w, h), 0, CAP_NONE, CAP_NONE);
    uprintln!("[demo-color] Started surface={}x{} color={base:#x}", w, h);

    loop {
        if let Ok(ev) = ipc_call(SLOT_COMP_EP, compositor::LABEL_CLIENT_POLL, 0, 0, 0, CAP_NONE, CAP_NONE) {
            if ev.label == compositor::EV_RESIZE {
                w = ev.w0 as u32;
                h = ev.w1 as u32;
                paint(surf, w, h, base, stripe);
                let _ = ipc_call(SLOT_COMP_EP, compositor::LABEL_CLIENT_COMMIT, 0, compositor::pack_u32_pair(w, h), 0, CAP_NONE, CAP_NONE);
                uprintln!("[demo-color] Resized surface -> {}x{}", w, h);
            }
        }
        yield_now();
    }
}

user_entry!(demo_color_main);
