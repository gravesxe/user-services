//! The card: layout in logical pixels, then rendering at any scale into a BGRA buffer.
//! Dimensions follow the original Qt Quick design: a ColumnLayout (spacing 6) centred in a card padded 28 × 24,
//! radius 24 with a 1 px inner border; a 4-column grid (spacing 14 × 7) of dot, name, state and keybind hint.
//! Each grid row is also a full-width button; its hover highlight is a separate surface, so hovering never repaints.

use crate::{
    config::Config,
    services::{Row, State},
    text::{Canvas, Font, Rasteriser},
    theme::{Palette, Rgba},
};
use tiny_skia::{FillRule, Paint, PathBuilder, PixmapMut, Stroke, Transform};

pub struct Fonts {
    pub regular: Font,
    pub semibold: Font,
}

enum Item {
    Text {
        semibold: bool,
        px: f32,
        x: f32,
        y: f32,
        text: String,
        colour: Rgba,
    },
    /// A ring instead of a disc while the row's action is running.
    Dot {
        x: f32,
        y: f32,
        colour: Rgba,
        ring: bool,
    },
}

/// Hit area of the rows: each spans the card's width (inset by [`BUTTON_INSET`]) and half the row spacing above and
/// below, so adjacent buttons meet.
pub struct Buttons {
    pub x: f32,
    pub width: f32,
    pub height: f32,
    /// Top of each row's button, in row order.
    pub tops: Vec<f32>,
}

impl Buttons {
    /// The row under card-local `(x, y)`.
    pub fn hit(&self, x: f64, y: f64) -> Option<usize> {
        let (x, y) = (x as f32, y as f32);
        if x < self.x || x >= self.x + self.width {
            return None;
        }
        self.tops
            .iter()
            .position(|&top| y >= top && y < top + self.height)
    }
}

pub struct Card {
    pub width: u32,
    pub height: u32,
    pub buttons: Buttons,
    items: Vec<Item>,
    fill: Rgba,
    border: Rgba,
}

const PAD_X: f32 = 28.0;
const PAD_Y: f32 = 24.0;
const SPACING: f32 = 6.0;
const COL_SPACING: f32 = 14.0;
const ROW_SPACING: f32 = 7.0;
const HINT_MARGIN: f32 = 10.0;
const DOT: f32 = 9.0;
const RADIUS: f32 = 24.0;
/// Button edge to card edge.
pub const BUTTON_INSET: f32 = 12.0;
pub const BUTTON_RADIUS: f32 = 10.0;

impl Card {
    /// `busy(i)`: row `i`'s action is still running.
    pub fn layout(
        cfg: &Config,
        rows: &[Row],
        p: &Palette,
        fonts: &Fonts,
        busy: impl Fn(usize) -> bool,
    ) -> Self {
        let size = |semibold: bool, px: f32, text: &str| {
            let font = if semibold {
                &fonts.semibold
            } else {
                &fonts.regular
            };
            (font.width(text, px), font.line(px).1)
        };
        let count = |s: State| rows.iter().filter(|r| r.state == s).count();
        let failed = count(State::Failed);
        let mut subtitle = format!(
            "{} running · {} stopped",
            count(State::Running),
            count(State::Stopped) + failed
        );
        if failed > 0 {
            subtitle += &format!(" ({failed} failed)");
        }
        let state_colour = |s: State| match s {
            State::Running => p.success,
            State::Ran => p.tertiary,
            State::Stopped => p.outline,
            State::Failed => p.error,
        };

        let (title_w, title_h) = size(true, 22.0, &cfg.title);
        let (sub_w, sub_h) = size(false, 13.0, &subtitle);
        let (footer_w, footer_h) = size(false, 11.0, &cfg.footer);

        // Grid: each column as wide as its widest cell, each row as tall as its tallest, cells centred vertically
        let row_h = DOT
            .max(size(false, 14.0, "").1)
            .max(size(false, 12.0, "").1)
            .max(size(false, 13.0, "").1);
        let max_w = |f: &dyn Fn(&Row) -> f32| rows.iter().map(f).fold(0.0, f32::max);
        let name_w = max_w(&|r| size(false, 14.0, &r.name).0);
        let state_w = max_w(&|r| size(false, 12.0, r.state.label()).0);
        let hint_w = max_w(&|r| size(false, 13.0, &r.hint).0) + HINT_MARGIN;
        let col = [
            0.0,
            DOT + COL_SPACING,
            DOT + COL_SPACING + name_w + COL_SPACING,
        ];
        let hint_x = col[2] + state_w + COL_SPACING + HINT_MARGIN;
        let grid_w = col[2] + state_w + COL_SPACING + hint_w;
        let grid_h = if rows.is_empty() {
            0.0
        } else {
            rows.len() as f32 * (row_h + ROW_SPACING) - ROW_SPACING
        };

        let col_w = title_w.max(sub_w).max(grid_w).max(footer_w);
        let col_h = title_h + SPACING + sub_h + 10.0 + SPACING + grid_h + SPACING + 12.0 + footer_h;

        let mut items = Vec::with_capacity(rows.len() * 4 + 3);
        let mut tops = Vec::with_capacity(rows.len());
        let mut y = PAD_Y;
        let text = |semibold, px, x, y, text: &str, colour| Item::Text {
            semibold,
            px,
            x: PAD_X + x,
            y,
            text: text.to_owned(),
            colour,
        };
        items.push(text(true, 22.0, 0.0, y, &cfg.title, p.on_surface));
        y += title_h + SPACING;
        items.push(text(
            false,
            13.0,
            0.0,
            y,
            &subtitle,
            if failed > 0 {
                p.error
            } else {
                p.on_surface_variant
            },
        ));
        y += sub_h + 10.0 + SPACING;

        for (i, r) in rows.iter().enumerate() {
            let centre = |h: f32| y + (row_h - h) / 2.0;
            let colour = state_colour(r.state);
            tops.push(y - ROW_SPACING / 2.0);
            items.push(Item::Dot {
                x: PAD_X + col[0],
                y: centre(DOT),
                colour,
                ring: busy(i),
            });
            let name_colour = if r.state == State::Stopped {
                p.on_surface_variant
            } else {
                p.on_surface
            };
            items.push(text(
                false,
                14.0,
                col[1],
                centre(size(false, 14.0, "").1),
                &r.name,
                name_colour,
            ));
            items.push(text(
                false,
                12.0,
                col[2],
                centre(size(false, 12.0, "").1),
                r.state.label(),
                colour,
            ));
            if !r.hint.is_empty() {
                items.push(text(
                    false,
                    13.0,
                    hint_x,
                    centre(size(false, 13.0, "").1),
                    &r.hint,
                    p.primary,
                ));
            }
            y += row_h + ROW_SPACING;
        }
        if !rows.is_empty() {
            y -= ROW_SPACING;
        }
        y += SPACING + 12.0;
        items.push(text(
            false,
            11.0,
            (col_w - footer_w) / 2.0,
            y,
            &cfg.footer,
            p.outline,
        ));

        let width = (col_w + 2.0 * PAD_X) as u32;
        Self {
            width,
            height: (col_h + 2.0 * PAD_Y) as u32,
            buttons: Buttons {
                x: BUTTON_INSET,
                width: width as f32 - 2.0 * BUTTON_INSET,
                height: row_h + ROW_SPACING,
                tops,
            },
            items,
            fill: p.surface_container,
            border: p.outline_variant,
        }
    }

    /// Buffer size in pixels at `scale`.
    pub fn buffer_size(&self, scale: f64) -> (u32, u32) {
        (
            (self.width as f64 * scale).ceil() as u32,
            (self.height as f64 * scale).ceil() as u32,
        )
    }

    /// Renders into `data` (BGRA8 premultiplied, zeroed, `buffer_size(scale)`).
    pub fn render(&self, data: &mut [u8], scale: f64, fonts: &Fonts) {
        let (bw, bh) = self.buffer_size(scale);
        let s = scale as f32;
        let t = Transform::from_scale(s, s);
        {
            let mut pixmap = PixmapMut::from_bytes(data, bw, bh).expect("card buffer size");
            let (w, h) = (self.width as f32, self.height as f32);
            fill(
                &mut pixmap,
                rounded_rect(0.0, 0.0, w, h, RADIUS),
                self.border,
                t,
            );
            fill(
                &mut pixmap,
                rounded_rect(1.0, 1.0, w - 2.0, h - 2.0, RADIUS - 1.0),
                self.fill,
                t,
            );
            for item in &self.items {
                if let Item::Dot { x, y, colour, ring } = *item {
                    let r = DOT / 2.0;
                    if ring {
                        const W: f32 = 1.5;
                        if let Some(path) = PathBuilder::from_circle(x + r, y + r, r - W / 2.0) {
                            stroke(&mut pixmap, path, colour, W, t);
                        }
                    } else if let Some(path) = PathBuilder::from_circle(x + r, y + r, r) {
                        fill(&mut pixmap, path, colour, t);
                    }
                }
            }
        }
        let mut canvas = Canvas {
            data,
            width: bw,
            height: bh,
        };
        let mut raster = Rasteriser::default();
        for item in &self.items {
            if let Item::Text {
                semibold,
                px,
                x,
                y,
                ref text,
                colour,
            } = *item
            {
                let font = if semibold {
                    &fonts.semibold
                } else {
                    &fonts.regular
                };
                let ascent = font.line(px).0;
                raster.draw(
                    &mut canvas,
                    font,
                    px * s,
                    x * s,
                    (y + ascent) * s,
                    text,
                    colour,
                );
            }
        }
    }
}

/// A `w` × `h` rounded rectangle in `colour` (the button highlight), rendered into `data` at `scale`.
pub fn render_highlight(data: &mut [u8], w: f32, h: f32, scale: f64, colour: Rgba) {
    let (bw, bh) = highlight_size(w, h, scale);
    let s = scale as f32;
    let mut pixmap = PixmapMut::from_bytes(data, bw, bh).expect("highlight buffer size");
    fill(
        &mut pixmap,
        rounded_rect(0.0, 0.0, w, h, BUTTON_RADIUS),
        colour,
        Transform::from_scale(s, s),
    );
}

pub fn highlight_size(w: f32, h: f32, scale: f64) -> (u32, u32) {
    (
        (w as f64 * scale).ceil() as u32,
        (h as f64 * scale).ceil() as u32,
    )
}

/// tiny-skia works in RGBA; swapping red and blue makes its output BGRA, which is what wl_shm ARGB8888 expects.
fn paint([r, g, b, a]: Rgba) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(b, g, r, a);
    paint.anti_alias = true;
    paint
}

fn fill(pixmap: &mut PixmapMut, path: tiny_skia::Path, colour: Rgba, t: Transform) {
    pixmap.fill_path(&path, &paint(colour), FillRule::Winding, t, None);
}

fn stroke(pixmap: &mut PixmapMut, path: tiny_skia::Path, colour: Rgba, width: f32, t: Transform) {
    let stroke = Stroke {
        width,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint(colour), &stroke, t, None);
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> tiny_skia::Path {
    const K: f32 = 0.552_284_8; // cubic Bézier circle approximation
    let (x1, y1) = (x + w, y + h);
    let c = r * K;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x1 - r, y);
    pb.cubic_to(x1 - r + c, y, x1, y + r - c, x1, y + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - r + c, x1 - r + c, y1, x1 - r, y1);
    pb.line_to(x + r, y1);
    pb.cubic_to(x + r - c, y1, x, y1 - r + c, x, y1 - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - c, x + r - c, y, x + r, y);
    pb.close();
    pb.finish().expect("non-empty path")
}
