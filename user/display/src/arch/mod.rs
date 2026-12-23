// user/display/src/arch/mod.rs
//! Architecture HAL seam for SIMD rectangle blits inside the `display` service.

#[cfg(target_arch = "x86_64")]
pub mod x86_64;
#[cfg(target_arch = "x86_64")]
pub use self::x86_64 as target;

#[cfg(not(target_arch = "x86_64"))]
pub mod portable {
    pub const fn simd_name() -> &'static str {
        "scalar"
    }

    pub const fn detect_wide_simd_os_safe() -> bool {
        false
    }

    /// Portable scalar dirty-rectangle blit fallback.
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
        for row in 0..h {
            let off_dst = (y + row) * dst_stride + x;
            let off_src = (y + row) * src_stride + x;
            for col in 0..w {
                unsafe {
                    core::ptr::write_volatile(dst.add(off_dst + col), *src.add(off_src + col));
                }
            }
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
pub use self::portable as target;
