// user/display/src/main.rs
#![no_std]
#![no_main]

//! User-space display server owning the GOP framebuffer MMIO capability.
//! Uses double buffering, dirty-rectangle blits, and 128-bit SSE2 SIMD.

mod simd;

use myos_abi::{FramebufferInfo, PixelFormat};
use userlib::{
    CAP_NONE, display, ipc_recv, ipc_reply, mem_map, rdtsc, rights, uprintln, user_entry,
};

fn display_main(_arg0: u64) -> i64 {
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
    let fmt_u64 = match fb.pixel_format {
        PixelFormat::Rgb => 0u64,
        PixelFormat::Bgr => 1u64,
        _ => 1u64,
    };
    let avx2_os_safe = simd::detect_avx2_os_safe();

    uprintln!(
        "[display] Online: {}x{} stride={} fmt={} SIMD=SSE2 (avx2_os_safe={avx2_os_safe})",
        w,
        h,
        stride,
        fb.pixel_format.as_str()
    );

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
                let _ = ipc_reply(0, w as u64, h as u64, packed, CAP_NONE);
            }
            display::LABEL_PRESENT_RECT | display::LABEL_PRESENT_FULL => {
                let (rx, ry, rw, rh) = if msg.label == display::LABEL_PRESENT_FULL {
                    (0usize, 0usize, w, h)
                } else {
                    let x = (msg.w0 & 0xFFFF_FFFF) as usize;
                    let y = (msg.w0 >> 32) as usize;
                    let rw = (msg.w1 & 0xFFFF_FFFF) as usize;
                    let rh = (msg.w1 >> 32) as usize;
                    let cx = x.min(w);
                    let cy = y.min(h);
                    (cx, cy, rw.min(w - cx), rh.min(h - cy))
                };

                let t0 = rdtsc();
                if rw > 0 && rh > 0 {
                    // SAFETY: Clamped `(rx, ry, rw, rh)` fits strictly inside `w x h`.
                    unsafe {
                        simd::blit_rect_sse2(vram, stride, back, stride, rx, ry, rw, rh);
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
                        "[display] frame={frames_presented} dirty={rw}x{rh}@({rx},{ry}) blit_cycles={dt} avg_cycles={avg_cycles} est_blit_fps~{est_fps} (SSE2)"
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
