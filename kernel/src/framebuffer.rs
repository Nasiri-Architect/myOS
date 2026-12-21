// kernel/src/framebuffer.rs
//! Minimal linear framebuffer renderer supporting 32-bpp RGB and BGR GOP formats.

use core::fmt;
use core::ptr;

use myos_abi::{FramebufferInfo, PixelFormat};

use crate::font;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

pub struct Framebuffer {
    base: *mut u8,
    size: usize,
    width: u32,
    height: u32,
    stride: u32,
    format: PixelFormat,
}

impl Framebuffer {
    pub fn from_info(info: &FramebufferInfo) -> Option<Self> {
        if info.virt_base == 0 || info.width == 0 || info.height == 0 {
            return None;
        }
        if info.stride < info.width {
            return None;
        }
        if !matches!(info.pixel_format, PixelFormat::Rgb | PixelFormat::Bgr) {
            return None;
        }
        let min_bytes = (info.stride as u64)
            .checked_mul(info.height as u64)?
            .checked_mul(4)?;
        if info.size < min_bytes {
            return None;
        }
        let size = usize::try_from(info.size).ok()?;
        Some(Self {
            base: info.virt_base as *mut u8,
            size,
            width: info.width,
            height: info.height,
            stride: info.stride,
            format: info.pixel_format,
        })
    }

    #[inline]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub const fn stride(&self) -> u32 {
        self.stride
    }

    #[inline]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    #[inline]
    fn encode_pixel(&self, color: Color) -> u32 {
        match self.format {
            // GOP PixelRedGreenBlueReserved8BitPerColor: R in byte 0, G in byte 1, B in byte 2.
            PixelFormat::Rgb => {
                u32::from(color.r) | (u32::from(color.g) << 8) | (u32::from(color.b) << 16)
            }
            // GOP PixelBlueGreenRedReserved8BitPerColor: B in byte 0, G in byte 1, R in byte 2.
            PixelFormat::Bgr => {
                u32::from(color.b) | (u32::from(color.g) << 8) | (u32::from(color.r) << 16)
            }
            _ => 0,
        }
    }

    #[inline]
    fn write_pixel_raw(&mut self, x: u32, y: u32, encoded: u32) {
        if x >= self.width || y >= self.height {
            return;
        }
        let pixel_index = (y as usize) * (self.stride as usize) + (x as usize);
        let byte_offset = pixel_index * 4;
        if byte_offset + 4 > self.size {
            return;
        }
        // SAFETY: `byte_offset + 4 <= self.size`, `self.base` points to the mapped
        // linear framebuffer, and `write_volatile` prevents the compiler from eliding
        // memory-mapped VRAM writes.
        unsafe {
            ptr::write_volatile(self.base.add(byte_offset) as *mut u32, encoded);
        }
    }

    pub fn clear(&mut self, color: Color) {
        let encoded = self.encode_pixel(color);
        for y in 0..self.height {
            let row_start = (y as usize) * (self.stride as usize) * 4;
            for x in 0..self.width {
                let byte_offset = row_start + (x as usize) * 4;
                if byte_offset + 4 > self.size {
                    return;
                }
                // SAFETY: Bounds verified above; framebuffer is mapped RW write-through.
                unsafe {
                    ptr::write_volatile(self.base.add(byte_offset) as *mut u32, encoded);
                }
            }
        }
    }

    pub fn fill_rect(&mut self, x: u32, y: u32, w: u32, h: u32, color: Color) {
        let encoded = self.encode_pixel(color);
        let x_end = x.saturating_add(w).min(self.width);
        let y_end = y.saturating_add(h).min(self.height);
        for py in y..y_end {
            for px in x..x_end {
                self.write_pixel_raw(px, py, encoded);
            }
        }
    }

    pub fn draw_glyph(&mut self, x: u32, y: u32, ch: char, fg: Color, bg: Color, scale: u32) {
        let scale = scale.max(1);
        let fg_raw = self.encode_pixel(fg);
        let bg_raw = self.encode_pixel(bg);
        let rows = font::glyph(ch);

        for (row_idx, &bits) in rows.iter().enumerate() {
            for col_idx in 0..8u32 {
                let mask = 0x80u8 >> col_idx;
                let pixel_color = if (bits & mask) != 0 { fg_raw } else { bg_raw };
                let px_base = x.saturating_add(col_idx * scale);
                let py_base = y.saturating_add((row_idx as u32) * scale);
                for dy in 0..scale {
                    for dx in 0..scale {
                        self.write_pixel_raw(
                            px_base.saturating_add(dx),
                            py_base.saturating_add(dy),
                            pixel_color,
                        );
                    }
                }
            }
        }
    }

    pub fn draw_str(&mut self, x: u32, y: u32, text: &str, fg: Color, bg: Color, scale: u32) {
        let scale = scale.max(1);
        let advance = font::GLYPH_WIDTH * scale;
        let mut cursor_x = x;
        for ch in text.chars() {
            if cursor_x.saturating_add(advance) > self.width {
                break;
            }
            self.draw_glyph(cursor_x, y, ch, fg, bg, scale);
            cursor_x = cursor_x.saturating_add(advance);
        }
    }
}

pub struct ScreenConsole<'a> {
    fb: &'a mut Framebuffer,
    margin_x: u32,
    cursor_x: u32,
    cursor_y: u32,
    fg: Color,
    bg: Color,
    scale: u32,
}

impl<'a> ScreenConsole<'a> {
    pub fn new(
        fb: &'a mut Framebuffer,
        x: u32,
        y: u32,
        fg: Color,
        bg: Color,
        scale: u32,
    ) -> Self {
        Self {
            fb,
            margin_x: x,
            cursor_x: x,
            cursor_y: y,
            fg,
            bg,
            scale: scale.max(1),
        }
    }

    pub fn fb_width(&self) -> u32 {
        self.fb.width()
    }

    pub fn fb_height(&self) -> u32 {
        self.fb.height()
    }

    pub fn fb_stride(&self) -> u32 {
        self.fb.stride()
    }

    pub fn fb_format(&self) -> PixelFormat {
        self.fb.format()
    }

    fn newline(&mut self) {
        self.cursor_x = self.margin_x;
        let line_h = font::GLYPH_HEIGHT * self.scale + self.scale.max(2) * 2;
        self.cursor_y = self.cursor_y.saturating_add(line_h);
    }

    fn put_char(&mut self, ch: char) {
        if ch == '\r' {
            return;
        }
        if ch == '\n' {
            self.newline();
            return;
        }
        let advance = font::GLYPH_WIDTH * self.scale;
        let height = font::GLYPH_HEIGHT * self.scale;
        if self.cursor_x.saturating_add(advance) > self.fb.width() {
            self.newline();
        }
        if self.cursor_y.saturating_add(height) > self.fb.height() {
            return;
        }
        self.fb
            .draw_glyph(self.cursor_x, self.cursor_y, ch, self.fg, self.bg, self.scale);
        self.cursor_x = self.cursor_x.saturating_add(advance);
    }
}

impl fmt::Write for ScreenConsole<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for ch in s.chars() {
            self.put_char(ch);
        }
        Ok(())
    }
}
