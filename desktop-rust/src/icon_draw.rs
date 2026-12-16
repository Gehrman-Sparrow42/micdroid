// Procedural app icon: white microphone on a coloured disc.
//
// This file is shared with build.rs via `include!`, so it must stay free of
// crate imports.

/// Brand colour (same blue as the Android launcher icon).
#[allow(dead_code)]
pub const ICON_BLUE: [u8; 3] = [0x1F, 0x6F, 0xEB];

fn seg_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    let (cx, cy) = (ax + t * dx, ay + t * dy);
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

/// Signed distance to the microphone glyph in normalised 0..1 coordinates.
fn mic_sdf(px: f32, py: f32) -> f32 {
    let stroke = 0.04;
    // capsule head
    let head = seg_dist(px, py, 0.5, 0.27, 0.5, 0.45) - 0.115;
    // U-shaped holder: lower half of a ring, round caps at the top ends
    let (cx, cy, r) = (0.5, 0.45, 0.2);
    let arc = if py >= cy {
        (((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r).abs() - stroke
    } else {
        let d1 = ((px - (cx - r)).powi(2) + (py - cy).powi(2)).sqrt();
        let d2 = ((px - (cx + r)).powi(2) + (py - cy).powi(2)).sqrt();
        d1.min(d2) - stroke
    };
    let stem = seg_dist(px, py, 0.5, 0.65, 0.5, 0.77) - stroke;
    let base = seg_dist(px, py, 0.37, 0.77, 0.63, 0.77) - stroke;
    head.min(arc).min(stem).min(base)
}

/// Render the icon as straight-alpha RGBA8, `size` x `size`, 4x4 supersampled.
#[allow(dead_code)]
pub fn render_icon(size: u32, bg: [u8; 3]) -> Vec<u8> {
    const SS: u32 = 4;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    let s = size as f32;
    for y in 0..size {
        for x in 0..size {
            let (mut disc, mut glyph) = (0u32, 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let px = (x as f32 + (sx as f32 + 0.5) / SS as f32) / s;
                    let py = (y as f32 + (sy as f32 + 0.5) / SS as f32) / s;
                    let in_disc = (px - 0.5).powi(2) + (py - 0.5).powi(2) <= 0.48 * 0.48;
                    if in_disc {
                        disc += 1;
                        if mic_sdf(px, py) <= 0.0 {
                            glyph += 1;
                        }
                    }
                }
            }
            let n = (SS * SS) as f32;
            let a = disc as f32 / n;
            // colour = glyph fraction white over the disc colour
            let g = if disc > 0 { glyph as f32 / disc as f32 } else { 0.0 };
            for c in bg {
                out.push((c as f32 * (1.0 - g) + 255.0 * g).round() as u8);
            }
            out.push((a * 255.0).round() as u8);
        }
    }
    out
}
