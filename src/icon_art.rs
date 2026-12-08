#![allow(dead_code)]

/// Pure-Rust 4x4 supersampled icon renderer for Strata-UI:
/// Deep geological charcoal-emerald squircle tile + Strata's signature 3-bar stratigraphy mark
/// (crisp silver outer layers + luminous emerald-mint `#34D399` center seam).
pub fn render_rgba(size: u32) -> Vec<u8> {
    let s = size as usize;
    let mut out = vec![0u8; s * s * 4];
    let inv = 1.0 / (size as f32);

    // 3 rounded horizontal bars in 0..48 design coordinates (from Strata's strata-mark-dark.svg)
    // Centered cleanly with padding inside the squircle tile
    const PAD_SCALE: f32 = 0.84;
    const OFFSET: f32 = 24.0 * (1.0 - PAD_SCALE);

    for py in 0..s {
        for px in 0..s {
            let mut acc_r = 0.0_f32;
            let mut acc_g = 0.0_f32;
            let mut acc_b = 0.0_f32;
            let mut acc_a = 0.0_f32;

            for sy in 0..4 {
                for sx in 0..4 {
                    let u = ((px as f32) + (sx as f32 + 0.5) * 0.25) * inv;
                    let v = ((py as f32) + (sy as f32 + 0.5) * 0.25) * inv;

                    let dx = u - 0.5;
                    let dy = v - 0.5;
                    let tile_d = sd_rounded_box(dx, dy, 0.47, 0.47, 0.115);
                    if tile_d > 0.0 {
                        continue;
                    }

                    // Deep slate-emerald base with subtle horizontal emerald seam glow
                    let seam_dist = ((dx * 0.85).powi(2) + (dy * 1.65).powi(2)).sqrt();
                    let glow = (1.0 - (seam_dist / 0.50).min(1.0)).powi(2) * 0.30;
                    let mut r = 13.0 + (1.0 - v) * 7.0 + glow * 26.0;
                    let mut g = 18.0 + (1.0 - v) * 9.0 + glow * 195.0;
                    let mut b = 20.0 + (1.0 - v) * 10.0 + glow * 138.0;

                    // Subtle emerald-tinted rim inside tile border
                    if tile_d > -0.024 {
                        r = r * 0.40 + 36.0 * 0.60;
                        g = g * 0.40 + 116.0 * 0.60;
                        b = b * 0.40 + 90.0 * 0.60;
                    }

                    // Map to 0..48 design coordinates
                    let gx = (u * 48.0 - OFFSET) / PAD_SCALE;
                    let gy = (v * 48.0 - OFFSET) / PAD_SCALE;

                    // Top bar: x=11..37 (cx=24, hw=13), y=9..16 (cy=12.5, hh=3.5), r=3.5
                    let d_top = sd_rounded_box(gx - 24.0, gy - 12.5, 13.0, 3.5, 3.5);
                    // Middle bar: x=5..43 (cx=24, hw=19), y=20.5..27.5 (cy=24.0, hh=3.5), r=3.5
                    let d_mid = sd_rounded_box(gx - 24.0, gy - 24.0, 19.0, 3.5, 3.5);
                    // Bottom bar: x=11..37 (cx=24, hw=13), y=32..39 (cy=35.5, hh=3.5), r=3.5
                    let d_bot = sd_rounded_box(gx - 24.0, gy - 35.5, 13.0, 3.5, 3.5);

                    if d_mid <= 0.0 {
                        // Luminous emerald-mint horizontal gradient (#6EE7B7 -> #34D399 -> #10B981)
                        let t = ((gx - 5.0) / 38.0).clamp(0.0, 1.0);
                        let (mr, mg, mb) = if t < 0.45 {
                            let f = t / 0.45;
                            (lerp(110.0, 52.0, f), lerp(231.0, 211.0, f), lerp(183.0, 153.0, f))
                        } else {
                            let f = (t - 0.45) / 0.55;
                            (lerp(52.0, 16.0, f), lerp(211.0, 185.0, f), lerp(153.0, 129.0, f))
                        };
                        r = mr;
                        g = mg;
                        b = mb;
                    } else if d_top <= 0.0 || d_bot <= 0.0 {
                        let t = ((gy - 9.0) / 30.0).clamp(0.0, 1.0);
                        r = lerp(244.0, 218.0, t);
                        g = lerp(247.0, 224.0, t);
                        b = lerp(249.0, 230.0, t);
                    }

                    acc_r += r;
                    acc_g += g;
                    acc_b += b;
                    acc_a += 255.0;
                }
            }

            let idx = (py * s + px) * 4;
            if acc_a > 0.0 {
                let n = acc_a / 255.0;
                out[idx] = (acc_r / n).round().clamp(0.0, 255.0) as u8;
                out[idx + 1] = (acc_g / n).round().clamp(0.0, 255.0) as u8;
                out[idx + 2] = (acc_b / n).round().clamp(0.0, 255.0) as u8;
                out[idx + 3] = (acc_a / 16.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Encodes a multi-resolution Windows `.ico` file containing 32-bit BGRA DIB entries.
pub fn encode_ico(sizes: &[u32]) -> Vec<u8> {
    let mut frames: Vec<(u32, Vec<u8>)> = Vec::with_capacity(sizes.len());
    for &sz in sizes {
        let rgba = render_rgba(sz);
        frames.push((sz, build_dib_frame(sz, &rgba)));
    }

    let count = frames.len() as u16;
    let mut buf = Vec::new();
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());

    let mut offset = 6u32 + (frames.len() as u32) * 16u32;
    for (sz, data) in &frames {
        let dim = if *sz >= 256 { 0u8 } else { *sz as u8 };
        buf.push(dim);
        buf.push(dim);
        buf.push(0);
        buf.push(0);
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&32u16.to_le_bytes());
        buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
        buf.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }

    for (_, data) in frames {
        buf.extend_from_slice(&data);
    }
    buf
}

fn build_dib_frame(size: u32, rgba: &[u8]) -> Vec<u8> {
    let s = size as usize;
    let and_row_bytes = (s + 31) / 32 * 4;
    let xor_len = s * s * 4;
    let and_len = and_row_bytes * s;
    let mut out = Vec::with_capacity(40 + xor_len + and_len);

    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&((xor_len + and_len) as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    for y in (0..s).rev() {
        for x in 0..s {
            let idx = (y * s + x) * 4;
            out.push(rgba[idx + 2]);
            out.push(rgba[idx + 1]);
            out.push(rgba[idx]);
            out.push(rgba[idx + 3]);
        }
    }

    let mut row = vec![0u8; and_row_bytes];
    for y in (0..s).rev() {
        row.fill(0);
        for x in 0..s {
            let a = rgba[(y * s + x) * 4 + 3];
            if a == 0 {
                row[x / 8] |= 0x80 >> (x % 8);
            }
        }
        out.extend_from_slice(&row);
    }
    out
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - (bx - r);
    let qy = py.abs() - (by - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}
