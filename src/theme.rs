#![allow(dead_code)]
use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, Vec2};

/// Strata palette tokens derived directly from `app/host/src/styles/kit/tokens.css`.
#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color32,
    pub surface: Color32,
    pub surface_2: Color32,
    pub sidebar: Color32,
    pub code_bg: Color32,
    pub line: Color32,
    pub line_soft: Color32,
    pub ink: Color32,
    pub ink_soft: Color32,
    pub ink_muted: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub accent_tint: Color32,
    pub info: Color32,
    pub warn: Color32,
    pub danger: Color32,
}

pub const DARK: Palette = Palette {
    dark: true,
    bg: Color32::from_rgb(0x0E, 0x11, 0x13),
    surface: Color32::from_rgb(0x16, 0x1A, 0x1D),
    surface_2: Color32::from_rgb(0x1D, 0x22, 0x26),
    sidebar: Color32::from_rgb(0x11, 0x15, 0x18),
    code_bg: Color32::from_rgb(0x0A, 0x0C, 0x0E),
    line: Color32::from_rgb(0x2A, 0x30, 0x36),
    line_soft: Color32::from_rgb(0x22, 0x27, 0x2C),
    ink: Color32::from_rgb(0xEE, 0xF1, 0xF3),
    ink_soft: Color32::from_rgb(0xC7, 0xCD, 0xD3),
    ink_muted: Color32::from_rgb(0x8E, 0x97, 0x9F),
    accent: Color32::from_rgb(0x34, 0xD3, 0x99),
    accent_text: Color32::from_rgb(0x4A, 0xDE, 0x80),
    accent_tint: Color32::from_rgba_premultiplied(0x06, 0x1A, 0x13, 0x38),
    info: Color32::from_rgb(0x3A, 0xA9, 0xFF),
    warn: Color32::from_rgb(0xF5, 0xB5, 0x3D),
    danger: Color32::from_rgb(0xFF, 0x5A, 0x6E),
};

pub const LIGHT: Palette = Palette {
    dark: false,
    bg: Color32::from_rgb(0xF6, 0xF8, 0xFA),
    surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    surface_2: Color32::from_rgb(0xF0, 0xF3, 0xF6),
    sidebar: Color32::from_rgb(0xEC, 0xF0, 0xF4),
    code_bg: Color32::from_rgb(0x1B, 0x1F, 0x23),
    line: Color32::from_rgb(0xD5, 0xDE, 0xE7),
    line_soft: Color32::from_rgb(0xE6, 0xEB, 0xF0),
    ink: Color32::from_rgb(0x1E, 0x23, 0x28),
    ink_soft: Color32::from_rgb(0x3B, 0x43, 0x4C),
    ink_muted: Color32::from_rgb(0x64, 0x6E, 0x78),
    accent: Color32::from_rgb(0x10, 0xB9, 0x81),
    accent_text: Color32::from_rgb(0x0C, 0x8A, 0x60),
    accent_tint: Color32::from_rgb(0xEC, 0xFD, 0xF5),
    info: Color32::from_rgb(0x0F, 0x97, 0xFF),
    warn: Color32::from_rgb(0xD9, 0x8E, 0x04),
    danger: Color32::from_rgb(0xE0, 0x28, 0x3F),
};

pub fn palette(dark: bool) -> Palette {
    if dark { DARK } else { LIGHT }
}

pub fn apply_strata_theme(ctx: &egui::Context, dark: bool) {
    let pal = palette(dark);
    let mut visuals = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    visuals.dark_mode = dark;
    visuals.panel_fill = pal.bg;
    visuals.window_fill = pal.surface;
    visuals.extreme_bg_color = if dark { pal.code_bg } else { pal.surface };
    visuals.faint_bg_color = pal.surface_2;
    visuals.code_bg_color = pal.code_bg;
    visuals.override_text_color = Some(pal.ink);

    visuals.widgets.noninteractive.bg_fill = pal.surface;
    visuals.widgets.noninteractive.weak_bg_fill = pal.surface;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, pal.line_soft);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, pal.ink_soft);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = pal.surface;
    visuals.widgets.inactive.weak_bg_fill = pal.surface_2;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, pal.line);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, pal.ink);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = pal.surface_2;
    visuals.widgets.hovered.weak_bg_fill = pal.surface_2;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, pal.accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, pal.ink);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = pal.surface_2;
    visuals.widgets.active.weak_bg_fill = pal.surface_2;
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, pal.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, pal.ink);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(pal.accent.r(), pal.accent.g(), pal.accent.b(), 52);
    visuals.selection.stroke = Stroke::new(1.0_f32, pal.accent);
    visuals.window_stroke = Stroke::new(1.0_f32, pal.line);
    visuals.window_corner_radius = CornerRadius::same(10);

    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(12.0, 5.5);
    style.spacing.scroll.bar_width = 7.0;
    ctx.set_style(style);
}

/// Draws Strata's iconic 3-bar geological layer mark (exact geometry from `strata-lockup-dark.svg`).
pub fn draw_strata_mark(ui: &mut egui::Ui, size: f32, pal: Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let p = ui.painter();
    let s = size / 48.0;
    let ox = rect.left();
    let oy = rect.top();
    let r = CornerRadius::same((3.5 * s).round().max(2.0) as u8);

    let bars: &[(f32, f32, f32, f32, Color32)] = &[
        (11.0, 9.0, 26.0, 7.0, pal.ink),
        (5.0, 20.5, 38.0, 7.0, pal.accent),
        (11.0, 32.0, 26.0, 7.0, pal.ink),
    ];
    for &(x, y, w, h, col) in bars {
        let br = Rect::from_min_size(Pos2::new(ox + x * s, oy + y * s), Vec2::new(w * s, h * s));
        p.rect_filled(br, r, col);
    }
}

/// Pill-style primary/outline button matching Strata's modern rounded UI kit.
pub fn pill_button(ui: &mut egui::Ui, text: &str, color: Color32, filled: bool, pal: Palette) -> egui::Response {
    if filled {
        let txt_col = if pal.dark { Color32::from_rgb(0x05, 0x20, 0x17) } else { Color32::WHITE };
        let btn = egui::Button::new(egui::RichText::new(text).color(txt_col).strong())
            .fill(color)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(16));
        ui.add(btn)
    } else {
        let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 140);
        let btn = egui::Button::new(egui::RichText::new(text).color(color).strong())
            .fill(pal.surface)
            .stroke(Stroke::new(1.0_f32, border))
            .corner_radius(CornerRadius::same(16));
        ui.add(btn)
    }
}

/// Rounded status pill badge.
pub fn status_pill(ui: &mut egui::Ui, label: &str, color: Color32) {
    let bg = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 32);
    let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 110);
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.add(egui::Label::new(egui::RichText::new(label).monospace().size(11.5).strong().color(color)).truncate());
        });
}

/// Smooth progress bar with rounded capsule edges.
pub fn draw_capsule_bar(ui: &mut egui::Ui, frac: f32, color: Color32, pal: Palette, height: f32) {
    let w = ui.available_width().max(50.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, height), egui::Sense::hover());
    let p = ui.painter();
    let rad = CornerRadius::same((height * 0.5).round().max(2.0) as u8);
    p.rect_filled(rect, rad, pal.surface_2);
    let f = frac.clamp(0.0, 1.0);
    if f > 0.0 {
        let fill = Rect::from_min_size(rect.min, Vec2::new((rect.width() * f).max(height), rect.height()));
        p.rect_filled(fill, rad, color);
    }
}

pub fn nice_ceil(v: f32) -> f32 {
    const STEPS: &[f32] = &[
        10.0, 20.0, 50.0, 100.0, 150.0, 200.0, 300.0, 500.0, 800.0, 1000.0, 1500.0, 2000.0, 3000.0,
        5000.0, 8000.0, 12000.0,
    ];
    let target = v * 1.15;
    STEPS
        .iter()
        .copied()
        .find(|&s| s >= target)
        .unwrap_or_else(|| (target / 5000.0).ceil() * 5000.0)
}

/// Emerald/sky sparkline chart for Decode / Prefill history.
pub fn draw_sparkline(
    ui: &mut egui::Ui,
    samples: &[Option<f32>],
    height: f32,
    stroke_color: Color32,
    pal: Palette,
    floor_max: f32,
) {
    let avail_w = ui.available_width().max(80.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, height), egui::Sense::hover());
    let p = ui.painter();

    let chart_rect = Rect::from_min_max(rect.min, Pos2::new((rect.right() - 34.0).max(rect.left() + 40.0), rect.bottom()));
    p.line_segment(
        [Pos2::new(chart_rect.left(), chart_rect.bottom() - 1.0), Pos2::new(chart_rect.right(), chart_rect.bottom() - 1.0)],
        Stroke::new(1.0_f32, pal.line),
    );

    let data_max = samples.iter().flatten().copied().fold(0.0f32, f32::max);
    let max_val = nice_ceil(data_max.max(floor_max).max(40.0));
    let tick_label = if max_val >= 1000.0 {
        format!("{:.1}k", max_val / 1000.0).replace(".0k", "k")
    } else {
        format!("{}", max_val.round() as i64)
    };
    p.text(
        Pos2::new(rect.right() - 2.0, rect.top()),
        egui::Align2::RIGHT_TOP,
        tick_label,
        FontId::monospace(10.5),
        pal.ink_muted,
    );

    if samples.len() < 2 {
        return;
    }
    let n = (samples.len() - 1) as f32;
    let map_pt = |i: usize, v: f32| -> Pos2 {
        let x = chart_rect.left() + (i as f32 / n) * chart_rect.width();
        let frac = (v / max_val).clamp(0.0, 1.0);
        let y = chart_rect.bottom() - 2.0 - frac * (chart_rect.height() - 5.0);
        Pos2::new(x, y)
    };

    let fill_col = Color32::from_rgba_unmultiplied(stroke_color.r(), stroke_color.g(), stroke_color.b(), 34);
    let mut seg: Vec<Pos2> = Vec::new();
    let flush = |seg: &mut Vec<Pos2>| {
        if seg.len() >= 2 {
            for w in seg.windows(2) {
                let quad = vec![
                    w[0],
                    w[1],
                    Pos2::new(w[1].x, chart_rect.bottom() - 1.0),
                    Pos2::new(w[0].x, chart_rect.bottom() - 1.0),
                ];
                p.add(egui::Shape::convex_polygon(quad, fill_col, Stroke::NONE));
            }
            p.add(egui::Shape::line(seg.clone(), Stroke::new(1.8_f32, stroke_color)));
        } else if seg.len() == 1 {
            p.circle_filled(seg[0], 2.2, stroke_color);
        }
        seg.clear();
    };
    for (i, s) in samples.iter().enumerate() {
        if let Some(v) = s {
            seg.push(map_pt(i, *v));
        } else {
            flush(&mut seg);
        }
    }
    flush(&mut seg);
}

/// Emerald geological heat ramp (0.0 = cold slate, 0.5 = emerald #10B981, 0.8 = mint #34D399, 1.0 = luminous cyan-white).
fn strata_heat_color(heat: f32, pal: Palette) -> Color32 {
    let h = heat.clamp(0.0, 1.0);
    if h <= 0.01 {
        return pal.surface_2;
    }
    const STOPS: &[(f32, [u8; 3])] = &[
        (0.00, [29, 34, 38]),
        (0.35, [13, 82, 63]),
        (0.65, [16, 185, 129]),
        (0.86, [52, 211, 153]),
        (1.00, [186, 255, 228]),
    ];
    for w in STOPS.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if h <= t1 {
            let f = if (t1 - t0).abs() < 1e-6 { 0.0 } else { (h - t0) / (t1 - t0) };
            let lerp = |a: u8, b: u8| -> u8 { ((a as f32) + ((b as f32) - (a as f32)) * f).round() as u8 };
            return Color32::from_rgb(lerp(c0[0], c1[0]), lerp(c0[1], c1[1]), lerp(c0[2], c1[2]));
        }
    }
    pal.accent
}

/// Draws Strata's signature **Layered Stratigraphy Expert Heat Bands** (layers stacked horizontally,
/// showing learned rank heat across experts from `/api/expert-heat`, or geological idle strata bands).
pub fn draw_strata_heat_bands(
    ui: &mut egui::Ui,
    layers: usize,
    experts: usize,
    ranked: usize,
    ranks: &[i32],
    vram_frac: Option<f32>,
    height: f32,
    pal: Palette,
) {
    let avail_w = ui.available_width().max(220.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, height), egui::Sense::hover());
    let p = ui.painter();

    p.rect_filled(rect, CornerRadius::same(8), pal.surface);
    p.rect_stroke(rect, CornerRadius::same(8), Stroke::new(1.0_f32, pal.line_soft), egui::StrokeKind::Inside);

    let inner = rect.shrink2(Vec2::new(8.0, 8.0));
    if layers > 0 && experts > 0 && ranks.len() >= layers * experts && ranked > 0 {
        let cols = experts.min(64);
        let rows = layers.min(48);
        let row_h = (inner.height() / rows as f32).max(2.0);
        let col_w = (inner.width() / cols as f32).max(2.0);
        let denom = ranked.max(1) as f32;

        for r in 0..rows {
            let layer_idx = (r * layers) / rows;
            let y0 = inner.top() + (r as f32) * row_h;
            let y1 = (y0 + row_h - 1.0).max(y0 + 1.0);
            for c in 0..cols {
                let e_start = (c * experts) / cols;
                let e_end = (((c + 1) * experts) / cols).max(e_start + 1).min(experts);
                let mut best_heat = 0.0f32;
                for e in e_start..e_end {
                    let rk = ranks[layer_idx * experts + e];
                    if rk >= 0 {
                        let h = 1.0 - (rk as f32 / denom);
                        if h > best_heat {
                            best_heat = h;
                        }
                    }
                }
                let x0 = inner.left() + (c as f32) * col_w;
                let x1 = (x0 + col_w - 0.7).max(x0 + 1.0);
                let cell = Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1));
                p.rect_filled(cell, CornerRadius::ZERO, strata_heat_color(best_heat, pal));
            }
        }
    } else {
        let bands = 12usize;
        let gap = 3.0f32;
        let band_h = ((inner.height() - gap * (bands as f32 - 1.0)) / bands as f32).max(3.0);
        let active_frac = vram_frac.unwrap_or(0.0).clamp(0.0, 1.0);
        for b in 0..bands {
            let y = inner.top() + (b as f32) * (band_h + gap);
            let full = Rect::from_min_size(Pos2::new(inner.left(), y), Vec2::new(inner.width(), band_h));
            p.rect_filled(full, CornerRadius::same(3), pal.surface_2);
            if active_frac > 0.0 {
                let wave = 0.90 + 0.10 * ((b as f32 * 0.85).sin());
                let fill_w = (inner.width() * active_frac * wave).clamp(4.0, inner.width());
                let fill = Rect::from_min_size(Pos2::new(inner.left(), y), Vec2::new(fill_w, band_h));
                let col = if b % 3 == 1 {
                    pal.accent
                } else {
                    Color32::from_rgba_unmultiplied(pal.accent.r(), pal.accent.g(), pal.accent.b(), 155)
                };
                p.rect_filled(fill, CornerRadius::same(3), col);
            }
        }
    }
}
