//! Procedural tray icons. We generate three 32×32 RGBA buffers at startup so
//! the binary has no PNG/ICO decoding path at runtime for tray artwork (the
//! Windows exe resource icon in `build.rs` is separate — that one is a real
//! .ico file on disk).

use anyhow::Result;
use tray_icon::Icon;

const SIZE: u32 = 32;

#[derive(Clone, Copy)]
struct Rgba(pub u8, pub u8, pub u8, pub u8);

const TRANSPARENT: Rgba = Rgba(0, 0, 0, 0);
const GRAY: Rgba = Rgba(160, 160, 160, 255);
const BLUE: Rgba = Rgba(64, 143, 247, 255);
const RED: Rgba = Rgba(218, 65, 65, 255);
const WHITE: Rgba = Rgba(255, 255, 255, 255);

pub fn idle_icon() -> Result<Icon> {
    let pixels = render(|x, y| {
        let d = distance_from_center(x, y);
        if (11.5..13.5).contains(&d) {
            GRAY
        } else {
            TRANSPARENT
        }
    });
    Icon::from_rgba(pixels, SIZE, SIZE).map_err(Into::into)
}

pub fn running_icon() -> Result<Icon> {
    let pixels = render(|x, y| {
        let d = distance_from_center(x, y);
        if d <= 12.5 {
            BLUE
        } else {
            TRANSPARENT
        }
    });
    Icon::from_rgba(pixels, SIZE, SIZE).map_err(Into::into)
}

pub fn error_icon() -> Result<Icon> {
    let pixels = render(|x, y| {
        let d = distance_from_center(x, y);
        if d > 13.5 {
            return TRANSPARENT;
        }
        // White X over red fill.
        let fx = x as f32;
        let fy = y as f32;
        let diag_a = (fx - fy).abs();
        let diag_b = (fx + fy - (SIZE as f32 - 1.0)).abs();
        if diag_a < 1.5 || diag_b < 1.5 {
            WHITE
        } else {
            RED
        }
    });
    Icon::from_rgba(pixels, SIZE, SIZE).map_err(Into::into)
}

fn render(pixel: impl Fn(u32, u32) -> Rgba) -> Vec<u8> {
    let mut out = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let c = pixel(x, y);
            out.push(c.0);
            out.push(c.1);
            out.push(c.2);
            out.push(c.3);
        }
    }
    out
}

fn distance_from_center(x: u32, y: u32) -> f32 {
    let cx = (SIZE as f32 - 1.0) / 2.0;
    let cy = (SIZE as f32 - 1.0) / 2.0;
    let dx = x as f32 - cx;
    let dy = y as f32 - cy;
    (dx * dx + dy * dy).sqrt()
}
