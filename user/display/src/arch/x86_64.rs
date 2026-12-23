// user/display/src/arch/x86_64.rs
//! x86_64 display blit backend: 128-bit SSE2 `movdqu` and OS-safe AVX2 detection.
//!
//! Uses direct inline assembly so the soft-float `x86_64-unknown-none` target never
//! triggers `x86_softfloat_sse`. Because the kernel currently saves only the 512-byte
//! FXSAVE area (XMM0..XMM15), AVX2 remains gated until kernel XSAVE support lands.

use core::arch::asm;
use core::arch::x86_64::{__cpuid, __cpuid_count, _xgetbv};

pub const fn simd_name() -> &'static str {
    "SSE2"
}

pub fn detect_wide_simd_os_safe() -> bool {
    let leaf1 = __cpuid(1);
    let osxsave = (leaf1.ecx & (1 << 27)) != 0;
    if !osxsave {
        return false;
    }
    // SAFETY: `OSXSAVE` confirmed above, so `XGETBV(0)` cannot `#UD`.
    let xcr0 = unsafe { _xgetbv(0) };
    if (xcr0 & 0x6) != 0x6 {
        return false;
    }
    let leaf7 = __cpuid_count(7, 0);
    (leaf7.ebx & (1 << 5)) != 0
}

/// Copies a dirty rectangle from RAM `src` (`src_stride` pixels) to VRAM `dst` (`dst_stride`)
/// using 128-bit SSE2 `movdqu` (4 pixels / 16 bytes per iteration).
///
/// # Safety
/// Caller ensures `x + w <= src_stride`, `x + w <= dst_stride`, and both buffers
/// are mapped and valid for `y + h` rows of `u32` pixels.
#[allow(clippy::too_many_arguments)]
pub unsafe fn blit_rect(
    dst: *mut u32,
    dst_stride: usize,
    src: *const u32,
    src_stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
) {
    let simd_pixels = w & !3;
    let simd_bytes = simd_pixels * 4;
    for row in 0..h {
        let off_dst = (y + row) * dst_stride + x;
        let off_src = (y + row) * src_stride + x;
        if simd_bytes > 0 {
            // SAFETY: Caller guarantees bounds; `xmm0` is saved/restored cleanly on stack,
            // and kernel enables CR0/CR4 SSE2 + per-thread FXSAVE64/FXRSTOR64.
            unsafe {
                asm!(
                    "sub rsp, 16",
                    "movdqu [rsp], xmm0",
                    "xor rcx, rcx",
                    "2:",
                    "movdqu xmm0, [rsi + rcx]",
                    "movdqu [rdi + rcx], xmm0",
                    "add rcx, 16",
                    "cmp rcx, rdx",
                    "jb 2b",
                    "movdqu xmm0, [rsp]",
                    "add rsp, 16",
                    in("rdi") dst.add(off_dst),
                    in("rsi") src.add(off_src),
                    in("rdx") simd_bytes,
                    out("rcx") _,
                );
            }
        }
        for col in simd_pixels..w {
            // SAFETY: Tail pixels `col < w` stay within caller bounds.
            unsafe {
                core::ptr::write_volatile(dst.add(off_dst + col), *src.add(off_src + col));
            }
        }
    }
}
