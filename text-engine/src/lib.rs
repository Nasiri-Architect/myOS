// text-engine/src/lib.rs
#![no_std]

//! Client-embeddable Persian/English text shaping, BiDi layout (UAX #9), and glyph cache.
//!
//! Accepts raw font bytes supplied by the client so apps remain fully self-contained.
//! Shaping uses `harfrust` (pure-Rust HarfBuzz port, `#![forbid(unsafe_code)]`) with
//! the `wasm` shaper feature disabled so untrusted package fonts are parsed safely.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::marker::PhantomData;

use fontdue::{Font as RasterFont, FontSettings, Metrics};
use harfrust::font::{Blob, Source};
use harfrust::{Buffer, Direction, Font as ShapeFont, ShapeOptions, ShaperFont, shape};
use unicode_bidi::{BidiInfo, Level};

const MAX_CACHE_ENTRIES: usize = 512;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl RgbColor {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

struct CachedGlyph {
    metrics: Metrics,
    bitmap: Vec<u8>,
}

pub struct TextEngine<'a> {
    hb_font: ShapeFont,
    fd_font: RasterFont,
    units_per_em: f32,
    cache: BTreeMap<(u16, u16), CachedGlyph>,
    _marker: PhantomData<&'a [u8]>,
}

#[derive(Copy, Clone, Debug)]
pub struct PositionedGlyph {
    pub glyph_id: u16,
    pub x_advance: f32,
    pub x_offset: f32,
    pub y_offset: f32,
}

impl<'a> TextEngine<'a> {
    pub fn from_font_bytes(font_bytes: &'static [u8]) -> Result<Self, &'static str> {
        let hb_font = ShapeFont::new(Source::Blob(Blob::Static(font_bytes)), 0)
            .ok_or("Invalid OpenType font face")?;
        let units_per_em = hb_font.units_per_em() as f32;
        if units_per_em <= 0.0 {
            return Err("Font reports invalid units_per_em");
        }
        let fd_font = RasterFont::from_bytes(font_bytes, FontSettings::default())
            .map_err(|_| "fontdue failed parsing font")?;

        Ok(Self {
            hb_font,
            fd_font,
            units_per_em,
            cache: BTreeMap::new(),
            _marker: PhantomData,
        })
    }

    pub fn cached_glyph_count(&self) -> usize {
        self.cache.len()
    }

    fn rasterize_cached(&mut self, glyph_id: u16, px_size: f32) -> &CachedGlyph {
        let key = (glyph_id, (px_size * 4.0) as u16);
        if !self.cache.contains_key(&key) {
            if self.cache.len() >= MAX_CACHE_ENTRIES {
                self.cache.clear();
            }
            let (metrics, bitmap) = self.fd_font.rasterize_indexed(glyph_id, px_size);
            self.cache.insert(key, CachedGlyph { metrics, bitmap });
        }
        self.cache.get(&key).unwrap()
    }

    fn shape_run(&self, text: &str, is_rtl: bool, scale: f32) -> Vec<PositionedGlyph> {
        let mut buf = Buffer::new();
        buf.push_str(text);
        buf.set_direction(if is_rtl {
            Direction::RightToLeft
        } else {
            Direction::LeftToRight
        });
        buf.guess_segment_properties();

        let shaper_font = ShaperFont::new(&self.hb_font);
        if shape(&shaper_font, &mut buf, ShapeOptions::new()).is_err()
            || !buf.allocation_successful()
        {
            return Vec::new();
        }

        let infos = buf.glyph_infos();
        let positions = buf.glyph_positions();
        let mut out = Vec::with_capacity(infos.len());
        for (info, pos) in infos.iter().zip(positions.iter()) {
            out.push(PositionedGlyph {
                glyph_id: info.glyph_id as u16,
                x_advance: (pos.x_advance as f32) * scale,
                x_offset: (pos.x_offset as f32) * scale,
                y_offset: (pos.y_offset as f32) * scale,
            });
        }
        out
    }

    pub fn layout_line(&self, line: &str, px_size: f32) -> (bool, Vec<(PositionedGlyph, f32)>, f32) {
        if line.is_empty() {
            return (false, Vec::new(), 0.0);
        }
        let scale = px_size / self.units_per_em;
        let bidi = BidiInfo::new(line, None);
        let Some(para) = bidi.paragraphs.first() else {
            return (false, Vec::new(), 0.0);
        };
        let is_rtl_base = para.level.is_rtl();
        let (levels, runs): (Vec<Level>, Vec<_>) = bidi.visual_runs(para, para.range.clone());

        let mut cursor_x = 0.0f32;
        let mut placed = Vec::new();
        for run in runs {
            let run_rtl = levels[run.start].is_rtl();
            let slice = &line[run];
            let glyphs = self.shape_run(slice, run_rtl, scale);
            for g in glyphs {
                placed.push((g, cursor_x));
                cursor_x += g.x_advance;
            }
        }
        (is_rtl_base, placed, cursor_x)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        surface: &mut [u32],
        surf_w: u32,
        surf_h: u32,
        box_x: u32,
        box_y: u32,
        box_w: u32,
        px_size: f32,
        line_height: f32,
        color: RgbColor,
        text: &str,
        force_rtl: Option<bool>,
        is_bgr: bool,
    ) {
        let ascent = px_size * 0.82;
        let mut baseline_y = (box_y as f32) + ascent;

        for line in text.split('\n') {
            if baseline_y - ascent >= surf_h as f32 {
                break;
            }
            let (detected_rtl, glyphs, line_width) = self.layout_line(line, px_size);
            let rtl = force_rtl.unwrap_or(detected_rtl);
            let start_x = if rtl {
                ((box_x + box_w) as f32) - line_width
            } else {
                box_x as f32
            };

            for (g, rel_x) in glyphs {
                let gx = start_x + rel_x + g.x_offset;
                let gy = baseline_y - g.y_offset;
                let cached = self.rasterize_cached(g.glyph_id, px_size);
                let m = cached.metrics;
                if m.width == 0 || m.height == 0 {
                    continue;
                }
                let origin_x = (gx as i32) + m.xmin;
                let origin_y = (gy as i32) - (m.height as i32) - m.ymin;

                for row in 0..m.height {
                    let dy = origin_y + (row as i32);
                    if dy < 0 || (dy as u32) >= surf_h {
                        continue;
                    }
                    let row_off = (dy as usize) * (surf_w as usize);
                    for col in 0..m.width {
                        let dx = origin_x + (col as i32);
                        if dx < 0 || (dx as u32) >= surf_w {
                            continue;
                        }
                        let alpha = cached.bitmap[row * m.width + col] as u32;
                        if alpha == 0 {
                            continue;
                        }
                        let dst_idx = row_off + (dx as usize);
                        let dst = surface[dst_idx];
                        let (dr, dg, db) = if is_bgr {
                            ((dst >> 16) & 0xFF, (dst >> 8) & 0xFF, dst & 0xFF)
                        } else {
                            (dst & 0xFF, (dst >> 8) & 0xFF, (dst >> 16) & 0xFF)
                        };
                        let inv = 255 - alpha;
                        let r = (u32::from(color.r) * alpha + dr * inv) / 255;
                        let g_c = (u32::from(color.g) * alpha + dg * inv) / 255;
                        let b = (u32::from(color.b) * alpha + db * inv) / 255;
                        surface[dst_idx] = if is_bgr {
                            (r << 16) | (g_c << 8) | b
                        } else {
                            (b << 16) | (g_c << 8) | r
                        };
                    }
                }
            }

            baseline_y += line_height;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_FONT: &[u8] = include_bytes!("../../assets/fonts/Vazirmatn-Regular.ttf");

    #[test]
    fn bidi_reorders_mixed_persian_and_english() {
        let line = "سلام Rust و 123";
        let bidi = BidiInfo::new(line, None);
        let para = &bidi.paragraphs[0];
        assert!(para.level.is_rtl());
        let (_levels, runs) = bidi.visual_runs(para, para.range.clone());
        assert!(runs.len() >= 2);
    }

    #[test]
    fn harfrust_shapes_persian_zwnj_and_english() {
        let engine = TextEngine::from_font_bytes(TEST_FONT).expect("load Vazirmatn");
        let (rtl, glyphs, width) = engine.layout_line("می‌روم MyOS", 18.0);
        assert!(rtl);
        assert!(!glyphs.is_empty());
        assert!(width > 0.0);
    }

    #[test]
    fn harfrust_rejects_malformed_font_bytes() {
        assert!(TextEngine::from_font_bytes(b"").is_err());
        assert!(TextEngine::from_font_bytes(b"not-a-font").is_err());
        assert!(TextEngine::from_font_bytes(b"\x00\x01\x00\x00").is_err());
    }
}
