//! Single-line text: memory-mapped font, swash outline rasterisation, blended straight into a BGRA buffer.
//! Glyphs are rendered unhinted at fractional positions and line heights are rounded up as a whole, as Qt Quick does,
//! so text sizes and spacing match the Qt original.

use crate::theme::Rgba;
use memmap2::Mmap;
use std::{collections::HashMap, fs::File, path::Path};
use swash::{
    FontRef,
    scale::{Render, ScaleContext, Source, image::Image},
    zeno::{Format, Vector},
};

pub struct Font {
    font: FontRef<'static>,
}

impl Font {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        // SAFETY: font files in the Nix store are immutable. The map lives for the rest of this short-lived process.
        let map = unsafe { Mmap::map(&file) }.map_err(|e| format!("{}: {e}", path.display()))?;
        let data: &'static [u8] = Box::leak(Box::new(map));
        let font = FontRef::from_index(data, 0)
            .ok_or_else(|| format!("{}: not a font", path.display()))?;
        Ok(Self { font })
    }

    /// (ascent, line height) in pixels; the height is rounded up as a whole, as Qt Quick's Text does.
    pub fn line(&self, px: f32) -> (f32, f32) {
        let m = self.font.metrics(&[]).scale(px);
        (m.ascent, (m.ascent + m.descent + m.leading).ceil())
    }

    /// Advance width of `text`, rounded up (Qt's implicitWidth).
    pub fn width(&self, text: &str, px: f32) -> f32 {
        let charmap = self.font.charmap();
        let gm = self.font.glyph_metrics(&[]).scale(px);
        text.chars()
            .map(|c| gm.advance_width(charmap.map(c)))
            .sum::<f32>()
            .ceil()
    }
}

/// Rasterised glyph cache, keyed by font, size and subpixel offset (1/64 px).
#[derive(Default)]
pub struct Rasteriser {
    ctx: ScaleContext,
    cache: HashMap<(usize, u32, u16, i32, i32), Option<Image>>,
}

/// A BGRA8 premultiplied pixel buffer (wl_shm ARGB8888 in memory order).
pub struct Canvas<'a> {
    pub data: &'a mut [u8],
    pub width: u32,
    pub height: u32,
}

impl Rasteriser {
    /// Draws `text` with its left edge at `x` and baseline at `baseline` (pixels).
    pub fn draw(
        &mut self,
        canvas: &mut Canvas,
        font: &Font,
        px: f32,
        x: f32,
        baseline: f32,
        text: &str,
        colour: Rgba,
    ) {
        let Self { ctx, cache } = self;
        let key_font = font as *const Font as usize;
        let charmap = font.font.charmap();
        let gm = font.font.glyph_metrics(&[]).scale(px);
        let mut scaler = None;
        let (by, fy) = (baseline.floor(), baseline - baseline.floor());
        let mut pen = x;

        for ch in text.chars() {
            let gid = charmap.map(ch);
            let (bx, fx) = (pen.floor(), pen - pen.floor());
            let key = (
                key_font,
                px.to_bits(),
                gid,
                (fx * 64.0) as i32,
                (fy * 64.0) as i32,
            );
            if !cache.contains_key(&key) {
                if scaler.is_none() {
                    scaler = Some(ctx.builder(font.font).size(px).hint(false).build());
                }
                // Outline space is y-up, so a downward subpixel shift is a negative y offset
                let image = Render::new(&[Source::Outline])
                    .format(Format::Alpha)
                    .offset(Vector::new(fx, -fy))
                    .render(scaler.as_mut().unwrap(), gid);
                cache.insert(key, image);
            }
            let image = &cache[&key];
            if let Some(img) = image {
                blend(
                    canvas,
                    img,
                    bx as i32 + img.placement.left,
                    by as i32 - img.placement.top,
                    colour,
                );
            }
            pen += gm.advance_width(gid);
        }
    }
}

/// Source-over blend of a coverage mask in `colour` at (x, y).
fn blend(canvas: &mut Canvas, img: &Image, x: i32, y: i32, [r, g, b, a]: Rgba) {
    let (w, h) = (img.placement.width as i32, img.placement.height as i32);
    let stride = canvas.width as usize * 4;
    for row in 0.max(-y)..h.min(canvas.height as i32 - y) {
        let src = &img.data[(row * w) as usize..][..w as usize];
        let dst_row = &mut canvas.data[(y + row) as usize * stride..][..stride];
        for col in 0.max(-x)..w.min(canvas.width as i32 - x) {
            let cov = src[col as usize] as u32;
            if cov == 0 {
                continue;
            }
            let sa = a as u32 * cov / 255;
            let inv = 255 - sa;
            let px = &mut dst_row[(x + col) as usize * 4..][..4];
            px[0] = ((b as u32 * sa + px[0] as u32 * inv) / 255) as u8;
            px[1] = ((g as u32 * sa + px[1] as u32 * inv) / 255) as u8;
            px[2] = ((r as u32 * sa + px[2] as u32 * inv) / 255) as u8;
            px[3] = (sa + px[3] as u32 * inv / 255) as u8;
        }
    }
}
