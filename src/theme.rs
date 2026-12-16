//! Colours from a Material You scheme.json (`{"colours": {"primary": "bbc8d4", ...}}`, as Caelestia writes it).

use serde::Deserialize;
use std::{collections::HashMap, fs, path::Path};

/// Straight (non-premultiplied) RGBA.
pub type Rgba = [u8; 4];

pub struct Palette {
    pub surface_container: Rgba,
    pub outline_variant: Rgba,
    pub on_surface: Rgba,
    pub on_surface_variant: Rgba,
    pub primary: Rgba,
    pub outline: Rgba,
    pub success: Rgba,
    pub tertiary: Rgba,
    pub error: Rgba,
}

#[derive(Deserialize)]
struct Scheme {
    colours: HashMap<String, String>,
}

fn hex(s: &str) -> Option<Rgba> {
    let s = s.trim_start_matches('#');
    let v = u32::from_str_radix(s.get(..6)?, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8, 255])
}

impl Palette {
    pub fn load(path: Option<&Path>) -> Self {
        let colours = path
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Scheme>(&b).ok())
            .map(|s| s.colours)
            .unwrap_or_default();
        let c = |name: &str, fallback: &str| {
            colours
                .get(name)
                .and_then(|v| hex(v))
                .or_else(|| hex(fallback))
                .unwrap()
        };
        Self {
            surface_container: c("surfaceContainer", "1b1b1f"),
            outline_variant: c("outlineVariant", "44474e"),
            on_surface: c("onSurface", "e4e2e2"),
            on_surface_variant: c("onSurfaceVariant", "c4c7cb"),
            primary: c("primary", "bbc8d4"),
            outline: c("outline", "8e9195"),
            success: c("success", "a6d189"),
            tertiary: c("tertiary", "d1c2d3"),
            error: c("error", "ffb4ab"),
        }
    }
}
