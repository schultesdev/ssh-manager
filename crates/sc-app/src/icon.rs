//! The application icon, drawn in code (window, tray and packages).

/// Edge length used for the window and tray icon.
pub const SIZE: u32 = 64;

/// RGBA pixels (row-major, not premultiplied) of the icon at `size`×`size`:
/// a rounded blue square with a white prompt `>_`.
pub fn rgba(size: u32) -> Vec<u8> {
    const SAMPLES: u32 = 4;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (mut body, mut glyph) = (0u32, 0u32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let at = |p: u32, s: u32| {
                        (p as f32 + (s as f32 + 0.5) / SAMPLES as f32) / size as f32
                    };
                    let (u, v) = (at(x, sx), at(y, sy));
                    if in_body(u, v) {
                        body += 1;
                        glyph += u32::from(in_glyph(u, v));
                    }
                }
            }
            let total = SAMPLES * SAMPLES;
            let mix = |back: u32, front: u32| {
                ((back * (body - glyph) + front * glyph) / body.max(1)) as u8
            };
            let shade = y * 40 / size.max(1);
            out.extend([
                mix(64, 255),
                mix(140 - shade, 255),
                mix(255 - shade, 255),
                (body * 255 / total) as u8,
            ]);
        }
    }
    out
}

fn in_body(u: f32, v: f32) -> bool {
    const MARGIN: f32 = 0.04;
    const RADIUS: f32 = 0.2;
    let d = |p: f32| ((p - 0.5).abs() - (0.5 - MARGIN - RADIUS)).max(0.0);
    d(u).hypot(d(v)) <= RADIUS
}

fn in_glyph(u: f32, v: f32) -> bool {
    const WIDTH: f32 = 0.055;
    let near = |ax: f32, ay: f32, bx: f32, by: f32| {
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((u - ax) * dx + (v - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        (u - ax - t * dx).hypot(v - ay - t * dy) <= WIDTH
    };
    near(0.24, 0.30, 0.46, 0.50) || near(0.46, 0.50, 0.24, 0.70) || near(0.54, 0.70, 0.76, 0.70)
}

#[cfg(test)]
mod tests {
    #[test]
    fn icon_has_transparent_corners_and_an_opaque_center() {
        let size = super::SIZE as usize;
        let pixels = super::rgba(super::SIZE);
        assert_eq!(pixels.len(), size * size * 4);
        assert_eq!(pixels[3], 0);
        assert_eq!(pixels[(size / 2 * size + size / 2) * 4 + 3], 255);
    }
}
