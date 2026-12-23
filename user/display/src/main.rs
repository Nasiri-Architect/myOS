// user/display/src/main.rs
#![no_std]
#![no_main]

//! User-space display server owning the GOP framebuffer MMIO capability.
//! Uses double buffering, dirty-rectangle blits behind the `arch/` HAL seam,
//! and handles resolutions above 1920x1080 cleanly without asserting.

mod arch;

use myos_abi::{FramebufferInfo, PixelFormat};
use userlib::{
    CAP_NONE, display, ipc_recv, ipc_reply, mem_map, rdtsc, rights, uprintln, user_entry,
};

fn display_main(backbuf_pages: u64) -> i64 {
    assert_eq!(
        mem_map(display::SLOT_SELF, display::SLOT_FB_INFO, display::FB_INFO_VA, rights::READ),
        0
    );
    assert_eq!(
        mem_map(
            display::SLOT_SELF,
            display::SLOT_FB_MMIO,
            display::FB_MMIO_VA,
            rights::READ | rights::WRITE | rights::MAP_WRITE_THROUGH
        ),
        0
    );
    assert_eq!(
        mem_map(
            display::SLOT_SELF,
            display::SLOT_BACKBUF,
            display::BACKBUF_VA,
            rights::READ | rights::WRITE
        ),
        0
    );

    // SAFETY: Kernel initialized `FramebufferInfo` at offset 0 of `FB_INFO_VA`.
    let fb = unsafe { *(display::FB_INFO_VA as *const FramebufferInfo) };
    let w = fb.width as usize;
    let h = fb.height as usize;
    let stride = fb.stride as usize;

    // Clamp active viewport so ultra-high resolutions or low-RAM fallbacks never fault/assert.
    let max_pixels = backbuf_pages.saturating_mul(1024) as usize;
    let eff_w = w.min(stride);
    let max_rows = if stride > 0 { max_pixels / stride } else { 0 };
    let eff_h = if backbuf_pages == 0 { h } else { h.min(max_rows) };

    let fmt_u64 = match fb.pixel_format {
        PixelFormat::Rgb => 0u64,
        PixelFormat::Bgr => 1u64,
        _ => 1u64,
    };
    let simd_label = arch::target::simd_name();
    let avx2_os_safe = arch::target::detect_wide_simd_os_safe();

    uprintln!(
        "[display] Online: {}x{} (active {}x{}) stride={} fmt={} backbuf={}p SIMD={simd_label} (avx2_os_safe={avx2_os_safe})",
        w,
        h,
        eff_w,
        eff_h,
        stride,
        fb.pixel_format.as_str(),
        backbuf_pages
    );
    if eff_w < w || eff_h < h {
        uprintln!(
            "[display] Clamped active viewport {}x{} -> {}x{} to fit backbuffer",
            w, h, eff_w, eff_h
        );
    }

    let vram = display::FB_MMIO_VA as *mut u32;
    let back = display::BACKBUF_VA as *const u32;
    let mut frames_presented = 0u64;
    let mut total_blit_cycles = 0u64;

    loop {
        let Ok(msg) = ipc_recv(display::SLOT_EP, CAP_NONE) else {
            return -1;
        };
        match msg.label {
            display::LABEL_INFO => {
                let packed = (stride as u64) | (fmt_u64 << 32);
                let _ = ipc_reply(0, eff_w as u64, eff_h as u64, packed, CAP_NONE);
            }
            display::LABEL_PRESENT_RECT | display::LABEL_PRESENT_FULL => {
                let (rx, ry, rw, rh) = if msg.label == display::LABEL_PRESENT_FULL {
                    (0usize, 0usize, eff_w, eff_h)
                } else {
                    let x = (msg.w0 & 0xFFFF_FFFF) as usize;
                    let y = (msg.w0 >> 32) as usize;
                    let rw = (msg.w1 & 0xFFFF_FFFF) as usize;
                    let rh = (msg.w1 >> 32) as usize;
                    let cx = x.min(eff_w);
                    let cy = y.min(eff_h);
                    (cx, cy, rw.min(eff_w - cx), rh.min(eff_h - cy))
                };

                let t0 = rdtsc();
                if rw > 0 && rh > 0 {
                    // SAFETY: Clamped `(rx, ry, rw, rh)` fits strictly inside `eff_w x eff_h`
                    // and `eff_h * stride <= backbuf_pages * 1024`.
                    unsafe {
                        arch::target::blit_rect(vram, stride, back, stride, rx, ry, rw, rh);
                    }
                }
                let dt = rdtsc().saturating_sub(t0);
                frames_presented += 1;
                total_blit_cycles = total_blit_cycles.saturating_add(dt);

                if frames_presented <= 3 || frames_presented.is_multiple_of(30) {
                    let avg_cycles = total_blit_cycles / frames_presented;
                    let est_fps = if avg_cycles > 0 {
                        (3_600_000_000u64 / avg_cycles).min(9999)
                    } else {
                        0
                    };
                    uprintln!(
                        "[display] frame={frames_presented} dirty={rw}x{rh}@({rx},{ry}) blit_cycles={dt} avg_cycles={avg_cycles} est_blit_fps~{est_fps} ({simd_label})"
                    );
                }
                let _ = ipc_reply(0, dt, frames_presented, 0, CAP_NONE);
            }
            _ => {
                let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
            }
        }
    }
}

user_entry!(display_main);
